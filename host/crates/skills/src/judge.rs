//! A look at every rule, memory and guide line a chat is about to save, before it is saved.
//!
//! What a chat saves is read word for word by every later chat, so a single incident written up as
//! a law, a copy of something already there or a fact that will be wrong next month costs all of
//! them. The worker's rule hook sees each tool call first ([`crate::triggers`]); a call that saves
//! an entry ([`entry_of`]) comes here, whichever tool it goes through:
//!
//! 1. [`findings`]: plain checks that need no model (a version, a date, "for now", a tool that does
//!    not exist, a title close to a saved one);
//! 2. the [`Reader`]: a short-lived helper that reads the entry beside what is already saved and
//!    what the person said, with the findings as hints.
//!
//! An entry that does not pass is held **once**: the call is refused with the reason, the better
//! text and what to do. The same save sent again goes through whatever the judge thinks, and so
//! does the one the answer asked for: the better text, the other entry changed, the other place. With no
//! answer from the reader the findings alone decide, so nothing waits on a model. What a person
//! writes in Settings never comes here.

use crate::launch::{self, ChatKnowledge};
use crate::layers::Layer;
use crate::memories::{HubMemory, MemoryHub, MemoryHubHandle};
use helm_ipc::Services;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the whole of a reading may take, a wait for an update of Claude Code included; the
/// worker is told to wait a little longer ([`WORKER_WAIT`]).
pub const READER_BUDGET: Duration = Duration::from_secs(20);
/// The part of it the model has; the rest is the helper's own start.
const MODEL_BUDGET: Duration = Duration::from_secs(17);
/// How long the worker holds the call for the answer.
pub const WORKER_WAIT: Duration = Duration::from_secs(30);
/// A save sent again within this time is the same save.
const HOLD_FOR: Duration = Duration::from_secs(30 * 60);
/// A change to a guide smaller than this is a typo or a number, not a line being added.
const MIN_LINE_CHARS: usize = 40;
/// A text longer than this names some version or date with good reason, so the plain checks for
/// those leave it alone.
const PLAIN_CHECK_CHARS: usize = 4_000;
/// How much of a guide the reader sees beside the new lines.
const GUIDE_CONTEXT: usize = 12_000;

/// The helper that reads an entry, and what the person said in the chat. The app connects both.
pub trait Reader: Send + Sync {
    /// Whether this chat's words may be read by a model at Claude. Those of a chat on a local model
    /// never are, so for such a chat the plain checks alone decide.
    fn may_read(&self, chat_id: &str) -> bool;
    fn ask(&self, job: &Value) -> Result<Value, String>;
    /// The person's own last messages in the chat, oldest first.
    fn said(&self, chat_id: &str) -> Vec<String>;
}

/// The connected [`Reader`], in [`Services`].
pub struct ReaderHandle(pub Arc<dyn Reader>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Rule,
    Memory,
    Guide,
    Skill,
    Agent,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Kind::Rule => "rule",
            Kind::Memory => "memory",
            Kind::Guide => "guide line",
            Kind::Skill => "skill",
            Kind::Agent => "agent",
        }
    }
}

/// One entry on its way to being saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    /// Whose it is, and when a chat sees it.
    pub audience: String,
    pub when: String,
    pub title: String,
    pub text: String,
    /// The rule it rewrites, the folder a skill comes from, or the file the lines go into.
    pub place: Option<String>,
    /// `text` is some lines of the file in `place`, not the whole entry.
    pub lines: bool,
}

/// The tools an entry is saved with, as rule-trigger tool patterns: the chat's hook always asks
/// about them.
pub const SAVE_TOOLS: &[&str] = &[
    "app_save_rule",
    "app_save_memory",
    "app_add_skill",
    "app_knowledge",
    "app_mcp_call",
    "memory_write",
    "Write",
    "Edit",
    "MultiEdit",
];

fn text_at<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
}

/// The entry a tool call would save, or `None` for every other call.
pub fn entry_of(tool: &str, input: &Value) -> Option<Entry> {
    let last = |name: &str| name.rsplit("__").next().unwrap_or(name).to_owned();
    let (mut name, args) = match last(tool).as_str() {
        "app_mcp_call" => (last(text_at(input, "name")), input.get("arguments")?),
        own => (own.to_owned(), input),
    };
    if name == "app_knowledge" && text_at(args, "action") == "add_skill" {
        name = "app_add_skill".into();
    }
    let owner = || match (text_at(args, "person"), text_at(args, "scope")) {
        ("", "everyone") => "everyone".to_owned(),
        ("", _) => "this chat's person".to_owned(),
        (person, _) => person.to_owned(),
    };
    match name.as_str() {
        "app_save_rule" => {
            let text = text_at(args, "text");
            // Switching a rule on or off saves no new words, so there is nothing to read first.
            if text.is_empty() && args.get("off").is_some_and(Value::is_boolean) {
                return None;
            }
            let when = match args.get("when").filter(|w| w.is_object()) {
                Some(w) => w.to_string(),
                None if args.get("always") == Some(&Value::Bool(true))
                    || text.chars().count() <= launch::INLINE_RULE_CHARS =>
                {
                    "whole in every chat".into()
                }
                None => "one line in every chat, the rest on demand".into(),
            };
            Some(Entry {
                kind: Kind::Rule,
                audience: owner(),
                when,
                title: text_at(args, "title").into(),
                text: text.into(),
                place: args
                    .get("replace")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                lines: false,
            })
        }
        n if n == "app_save_memory"
            || n == "memory_write"
            || (n.starts_with("mcp_") && n.contains("_memory_write_")) =>
        {
            Some(Entry {
                kind: Kind::Memory,
                audience: owner(),
                when: "found by search".into(),
                title: text_at(args, "title").into(),
                text: text_at(args, "body").into(),
                place: None,
                lines: false,
            })
        }
        "app_add_skill" => {
            let path = text_at(args, "path");
            // Checked as the tool does, so a path it would refuse is not opened here either.
            let folder = helm_platform::pathgate::check(path).ok()?;
            Some(Entry {
                kind: Kind::Skill,
                audience: owner(),
                when: "this description in every chat's list, the rest when the skill is used"
                    .into(),
                title: folder.file_name()?.to_string_lossy().into_owned(),
                text: crate::front_description(&folder.join("SKILL.md")),
                place: Some(path.to_owned()),
                lines: false,
            })
        }
        "Write" | "Edit" | "MultiEdit" => added_lines(args),
        _ => None,
    }
    // A change of a rule's marks alone, or a call the tool itself will refuse.
    .filter(|e| !e.text.is_empty())
}

/// What a file holds for later chats, by where it is, with its name: a guide (`CLAUDE.md`,
/// `AGENTS.md`), or a rule, skill, agent or memory in a `.claude` folder or in Helm's own
/// knowledge folder.
fn file_kind(path: &str) -> Option<(Kind, String)> {
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let low: Vec<String> = parts.iter().map(|p| p.to_lowercase()).collect();
    let low: Vec<&str> = low.iter().map(String::as_str).collect();
    let (file, folders) = low.split_last()?;
    if ["claude.md", "claude.local.md", "agents.md"].contains(file) {
        return Some((Kind::Guide, (*parts.last()?).to_owned()));
    }
    let stem = file.strip_suffix(".md")?;
    let helm = folders
        .iter()
        .rposition(|p| *p == "knowledge")
        .and_then(|i| match folders.get(i + 1).copied() {
            Some("everyone") => Some(i + 2),
            Some("people") => Some(i + 3),
            _ => None,
        });
    let own = folders.iter().rposition(|p| *p == ".claude").map(|i| i + 1);
    let inside = folders.get(helm.or(own)?..)?;
    match inside.first().copied()? {
        "agents" => Some((Kind::Agent, stem.to_owned())),
        "skills" if *file == "skill.md" && inside.len() > 1 => {
            Some((Kind::Skill, (*inside.last()?).to_owned()))
        }
        "rules" if helm.is_some() => Some((Kind::Rule, stem.to_owned())),
        "rules" => Some((Kind::Guide, stem.to_owned())),
        // The index of a memory folder only points at the memories.
        _ if helm.is_none() && inside.contains(&"memory") && stem != "memory" => {
            Some((Kind::Memory, stem.to_owned()))
        }
        _ => None,
    }
}

/// The lines a file tool adds to a file that later chats read. A line that only moved is not new.
fn added_lines(args: &Value) -> Option<Entry> {
    let path = text_at(args, "file_path");
    let (kind, title) = file_kind(path)?;
    let mut old = read_guide(path).unwrap_or_default();
    let mut new = text_at(args, "content").to_owned();
    let edits = args.get("edits").and_then(Value::as_array);
    for e in edits.into_iter().flatten().chain([args]) {
        for (key, all) in [("old_string", &mut old), ("new_string", &mut new)] {
            all.push('\n');
            all.push_str(text_at(e, key));
        }
    }
    let had: BTreeSet<&str> = old.lines().map(str::trim).collect();
    let added: Vec<&str> = new
        .lines()
        .map(str::trim_end)
        .filter(|l| !had.contains(l.trim()))
        .collect();
    let text = added.join("\n");
    let when = match kind {
        Kind::Skill => "its description in every chat's list, the rest when the skill is used",
        Kind::Agent => "whole, by every helper started as this agent",
        Kind::Memory => "found by search",
        _ => "whole in every chat there",
    };
    (text.chars().count() >= MIN_LINE_CHARS).then(|| Entry {
        kind,
        audience: "everyone who works in that folder".into(),
        when: when.into(),
        title,
        text,
        place: Some(path.to_owned()),
        lines: true,
    })
}

fn read_guide(path: &str) -> Option<String> {
    let bytes = helm_core::privfs::read_capped(Path::new(path), 256 * 1024).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Words of `text` as a check compares them: letters, digits, `_`, `-` and `.` inside.
fn tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || "_-.".contains(c)))
        .map(|w| w.trim_matches(|c| c == '.' || c == '-'))
        .filter(|w| !w.is_empty())
}

/// Two titles that share most of their longer words.
fn close(a: &str, b: &str) -> bool {
    let words = |t: &str| {
        tokens(t)
            .filter(|w| w.len() > 3)
            .map(str::to_lowercase)
            .collect::<BTreeSet<_>>()
    };
    let (a, b) = (words(a), words(b));
    let shared = a.intersection(&b).count();
    shared >= 2 && shared * 5 >= a.len().min(b.len()) * 3
}

/// What the plain checks object to, each as the end of "it …". `titles` are the saved entries'
/// titles with where they are; `tool_exists` knows Helm's own tools.
pub fn findings(
    e: &Entry,
    titles: &[(String, String)],
    tool_exists: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some((_, place)) = titles.iter().find(|(t, _)| close(t, &e.title)) {
        out.push(format!("is close to {place}, which may only need a change"));
    }
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let mut seen_tool = false;
    let (mut dated, mut version, mut id) = (false, false, false);
    for w in tokens(&e.text) {
        let parts: Vec<&str> = w.trim_start_matches(['v', 'V']).split('.').collect();
        // Four numbers are an address.
        version |= parts.len() == 3 && parts.iter().all(|p| digits(p));
        let day: Vec<&str> = w.split('-').collect();
        dated |= day.len() == 3 && day[0].len() == 4 && day.iter().all(|p| digits(p));
        id |= w.len() >= 8
            && w.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
            && w.chars().any(|c| c.is_ascii_digit())
            && w.chars().any(|c| c.is_ascii_alphabetic());
        // `app_router.dart` is a file, and a guide speaks of its own project's names.
        let may_name_tools = matches!(e.kind, Kind::Rule | Kind::Memory) && !w.contains('.');
        if may_name_tools && w.starts_with("app_") && w.len() > 6 && !seen_tool && !tool_exists(w) {
            seen_tool = true;
            out.push(format!("names {w}, a tool Helm does not have"));
        }
    }
    // A memory may hold such facts; an instruction that does is wrong as soon as they change.
    if matches!(e.kind, Kind::Rule | Kind::Guide) && e.text.chars().count() <= PLAIN_CHECK_CHARS {
        for (hit, what) in [
            (version, "a version number"),
            (dated, "a date"),
            (id, "an id"),
        ] {
            if hit {
                out.push(format!("names {what}, which will be out of date"));
            }
        }
        let text = e.text.to_lowercase();
        if let Some(w) = [
            "for now",
            "at the moment",
            "until further notice",
            "this week",
            "yesterday",
        ]
        .iter()
        .find(|w| text.contains(**w))
        {
            out.push(format!("says \"{w}\", so it is about today's work"));
        }
    }
    out
}

/// A save that was held, kept until the chat sends what follows it: the same save, or the one the
/// answer asked for.
struct Hold {
    id: u64,
    at: Instant,
    chat: String,
    entry: Entry,
    /// The better text it was given.
    offered: String,
    /// The entry it was told to change.
    into: String,
    /// What it was told to save it as.
    moved: Option<Kind>,
}

static HELD: Mutex<Vec<Hold>> = Mutex::new(Vec::new());
static NEXT_HOLD: AtomicU64 = AtomicU64::new(1);

/// The words of two texts, and how many they share.
fn shared_words(a: &str, b: &str) -> (usize, usize, usize) {
    let words = |t: &str| tokens(t).map(str::to_lowercase).collect::<BTreeSet<_>>();
    let (a, b) = (words(a), words(b));
    (a.intersection(&b).count(), a.len(), b.len())
}

/// One text reworded, or sent again: at least two thirds of the longer one's words are shared.
fn alike(a: &str, b: &str) -> bool {
    let (shared, a, b) = shared_words(a, b);
    shared > 0 && shared * 3 >= a.max(b) * 2
}

impl Hold {
    /// Whether `e` is the save this one was held for.
    fn is_followed_by(&self, chat: &str, e: &Entry) -> bool {
        if self.chat != chat {
            return false;
        }
        let same_text = alike(&e.text, &self.entry.text) || alike(&e.text, &self.offered);
        let same_name = e.title.eq_ignore_ascii_case(&self.entry.title);
        if self.moved == Some(e.kind) {
            return same_text || same_name;
        }
        if e.kind != self.entry.kind {
            return false;
        }
        let same_place = e.place.is_some() && e.place == self.entry.place;
        if e.lines {
            // One file takes many lines, so the file alone does not say that this is the same one.
            // Told to change a line that is there, the chat sends that line with a part of its own.
            let (shared, _, own) = shared_words(&e.text, &self.entry.text);
            let changed = same_place && !self.into.is_empty() && shared * 2 >= own;
            return same_text || changed;
        }
        let named = |p: &String| self.into.to_lowercase().contains(&p.to_lowercase());
        same_text || same_name || same_place || e.place.as_ref().is_some_and(named)
    }
}

/// The answer to a hold reached nobody, so the save it was about was not held after all.
pub fn forget(held: &Held) {
    let mut all = HELD.lock().unwrap_or_else(|p| p.into_inner());
    all.retain(|h| h.id != held.id);
}

/// What a chat is told when its save is held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    id: u64,
    /// For the agent: why, the better text, what to call.
    pub reason: String,
    /// For the transcript.
    pub row: String,
}

/// Look at `entry` before `chat_id` saves it. `None` lets the save through.
pub fn review(
    services: &Services,
    profile_dir: &Path,
    chat_id: &str,
    who: &ChatKnowledge,
    entry: &Entry,
) -> Option<Held> {
    {
        let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
        held.retain(|h| h.at.elapsed() < HOLD_FOR);
        if let Some(i) = held.iter().position(|h| h.is_followed_by(chat_id, entry)) {
            held.remove(i);
            return None;
        }
    }
    let (titles, saved) = saved_beside(services, profile_dir, chat_id, who, entry);
    let registry = services.get::<helm_hosttools::HostToolRegistry>();
    let found = findings(entry, &titles, &|t| {
        registry.as_ref().is_none_or(|r| r.get(t).is_some())
    });
    let reader = services.get::<ReaderHandle>();
    let answer = reader.filter(|r| r.0.may_read(chat_id)).map(|r| {
        r.0.ask(&json!({
            "kind": "knowledge",
            "entry": {
                "kind": entry.kind.word(),
                "for": entry.audience,
                "when": entry.when,
                "title": entry.title,
                "text": entry.text,
            },
            "said": r.0.said(chat_id),
            "saved": saved,
            "findings": found,
            "timeoutMs": MODEL_BUDGET.as_millis() as u64,
            "wholeMs": READER_BUDGET.as_millis() as u64,
        }))
    });
    let answer = answer.and_then(|a| a.ok()).unwrap_or_default();
    let held = settle(entry, &found, &answer)?;
    let given = |verdict: &str, key: &str| match text_at(&answer, "verdict") == verdict {
        true => text_at(&answer, key).to_owned(),
        false => String::new(),
    };
    let moved = match given("move", "into").as_str() {
        "memory" => Some(Kind::Memory),
        "rule" => Some(Kind::Rule),
        "guide" => Some(Kind::Guide),
        "skill" => Some(Kind::Skill),
        _ => None,
    };
    let hold = Hold {
        id: held.id,
        at: Instant::now(),
        chat: chat_id.to_owned(),
        entry: entry.clone(),
        offered: given("rewrite", "text"),
        into: given("merge", "into"),
        moved,
    };
    HELD.lock().unwrap_or_else(|p| p.into_inner()).push(hold);
    Some(held)
}

/// What is already saved that the entry is read against: titles with their place, and the text the
/// reader gets.
fn saved_beside(
    services: &Services,
    profile_dir: &Path,
    chat_id: &str,
    who: &ChatKnowledge,
    entry: &Entry,
) -> (Vec<(String, String)>, String) {
    match entry.kind {
        Kind::Rule => {
            let mut titles = Vec::new();
            let mut lines = Vec::new();
            for (_, rules) in launch::rule_groups(profile_dir, who) {
                for r in rules {
                    let place = entry.place.as_deref().unwrap_or_default();
                    if place.replace('\\', "/").ends_with(&r.entry.path) {
                        continue;
                    }
                    lines.push(format!(
                        "- {}: {}. {}",
                        r.entry.path,
                        r.entry.title,
                        r.summary()
                    ));
                    titles.push((r.entry.title.clone(), r.entry.path.clone()));
                }
            }
            (titles, lines.join("\n"))
        }
        Kind::Memory => {
            let hub: Option<Arc<dyn MemoryHub>> = match services.get::<MemoryHubHandle>() {
                Some(h) => Some(h.0.clone()),
                None => services
                    .get::<helm_mcp::McpStore>()
                    .map(|store| Arc::new(HubMemory { store }) as Arc<dyn MemoryHub>),
            };
            let person = helm_mcp::lines::chat_person(services, chat_id).person;
            let near = hub.and_then(|h| {
                h.call(
                    person.as_deref(),
                    "memory_search",
                    json!({"query": entry.title, "limit": 5}),
                )
                .ok()
            });
            let rows: Vec<(String, String)> = near
                .as_ref()
                .and_then(|n| n.get("results"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|r| {
                    let id = r["id"].to_string();
                    (
                        text_at(r, "title").to_owned(),
                        format!("memory {}", id.trim_matches('"')),
                    )
                })
                .collect();
            let text = rows
                .iter()
                .map(|(t, p)| format!("- {p}: {t}"))
                .collect::<Vec<_>>()
                .join("\n");
            (rows, text)
        }
        Kind::Guide => {
            let guide = entry.place.as_deref().and_then(read_guide);
            let text = guide.unwrap_or_default();
            (Vec::new(), text.chars().take(GUIDE_CONTEXT).collect())
        }
        Kind::Skill | Kind::Agent => {
            let own = who.profile.as_ref().map(|p| Layer::Profile(p.id.clone()));
            let mut lines = Vec::new();
            for layer in [Some(Layer::Everyone), own].into_iter().flatten() {
                let root = layer.root(profile_dir);
                let saved: Vec<(String, String)> = match entry.kind {
                    Kind::Skill => crate::list(&root)
                        .into_iter()
                        .map(|s| (s.name, s.description))
                        .collect(),
                    _ => crate::agents::list(&root)
                        .into_iter()
                        .map(|a| (a.name, a.description))
                        .collect(),
                };
                let others = saved.iter().filter(|(name, _)| *name != entry.title);
                lines.extend(others.map(|(name, about)| format!("- {name}: {about}")));
            }
            (Vec::new(), lines.join("\n"))
        }
    }
}

/// The verdict: the reader's when it gave one, else what the plain checks found.
fn settle(entry: &Entry, found: &[String], a: &Value) -> Option<Held> {
    let verdict = text_at(a, "verdict");
    let (why, then) = match verdict {
        "save" => return None,
        "rewrite" | "merge" | "move" | "drop" => {
            let text = text_at(a, "text");
            let into = text_at(a, "into");
            let then = match verdict {
                "rewrite" if !text.is_empty() && entry.kind == Kind::Skill && !entry.lines => {
                    format!("Make this the description in its SKILL.md and add it again:\n\n{text}")
                }
                "rewrite" if !text.is_empty() => {
                    format!("Send it again with this text instead:\n\n{text}")
                }
                // The reader saw a line of that entry at most, so it can say what is missing there
                // and never what the entry should say in full.
                "merge" if !into.is_empty() => {
                    let (read, change) = match entry.kind {
                        Kind::Rule => (
                            format!("app_knowledge, action list, read \"{into}\""),
                            format!("Send the whole of it with app_save_rule and replace \"{into}\"."),
                        ),
                        Kind::Memory => (
                            "memory_read".into(),
                            format!("Send the whole of it with memory_update if that tool is listed. If it is not, save this one and name {into} in it."),
                        ),
                        Kind::Guide => ("Read".into(), "Edit that part of the guide.".to_owned()),
                        Kind::Skill | Kind::Agent => (
                            "app_knowledge, action list, says where it is".into(),
                            "Then leave this one out.".to_owned(),
                        ),
                    };
                    let add = if text.is_empty() {
                        "what this one says that it does not".into()
                    } else {
                        format!("what is missing:\n\n{text}\n")
                    };
                    format!("Change {into} instead. Read all of it first ({read}), keep everything it says and add only {add}\n{change}")
                }
                "move" => match into {
                    "memory" => "Save it with memory_write instead.".into(),
                    "rule" => "Save it with app_save_rule instead.".into(),
                    "guide" => "Put it in the CLAUDE.md of the code it is about instead.".into(),
                    "skill" => "Make it part of a skill instead.".into(),
                    "task" => "Put it on the task board instead.".into(),
                    _ => "Keep it with the work it is about instead.".into(),
                },
                "drop" => "Leave it out.".into(),
                _ => "Reword it and send it again.".to_owned(),
            };
            (text_at(a, "why").to_owned(), then)
        }
        _ if found.is_empty() => return None,
        _ => (
            format!("It {}.", found.join("; it ")),
            "Reword it and send it again.".to_owned(),
        ),
    };
    let what = entry.kind.word();
    let read = match entry.kind {
        Kind::Memory => "Later chats find this memory and rely on it",
        _ => "Later chats follow this word for word",
    };
    Some(Held {
        id: NEXT_HOLD.fetch_add(1, Ordering::Relaxed),
        reason: format!(
            "Not saved yet. {read}, so it is checked first. {why}\n\n{then}\n\nIf it should stand as it is, or the user asked for it in these words, send the same call again: the second time it is saved."
        ),
        row: format!("Checked before saving the {what} \"{}\": {why}", entry.title),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(title: &str, text: &str) -> Value {
        json!({"title": title, "text": text, "scope": "everyone"})
    }

    #[test]
    fn a_save_is_found_whichever_tool_makes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let guide = tmp.path().join("CLAUDE.md");
        std::fs::write(&guide, "# Guide\n\n- Run the tests before you push.\n").unwrap();
        let guide = guide.to_string_lossy().into_owned();
        let line = "- Build the panel from its own folder, never from the root.";
        let own = rule("T", "Do it.");
        let skill = tmp.path().join("tidy-up");
        std::fs::create_dir(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\ndescription: Tidy the desk.\n---\nSteps.\n",
        )
        .unwrap();
        let skill = skill.to_string_lossy().into_owned();
        let long = format!("{line}\n").repeat(200);
        let long = long.trim();
        let new = |path: &str, text: &str| json!({"file_path": format!("C:/work/{path}"), "content": text});
        for (tool, input, want) in [
            (
                "mcp__helm__app_save_rule",
                own.clone(),
                Some((Kind::Rule, "Do it.")),
            ),
            (
                "mcp__helm__app_mcp_call",
                json!({"name": "app_save_rule", "arguments": own}),
                Some((Kind::Rule, "Do it.")),
            ),
            (
                "mcp__helm__app_mcp_call",
                json!({"name": "mcp_notes_memory_write_12ab34cd56ef", "arguments": {"title": "T", "body": "A fact."}}),
                Some((Kind::Memory, "A fact.")),
            ),
            (
                "mcp__notes__memory_write",
                json!({"title": "T", "body": "A fact."}),
                Some((Kind::Memory, "A fact.")),
            ),
            (
                "Edit",
                json!({"file_path": guide, "old_string": "- Run the tests before you push.", "new_string": format!("- Run the tests before you push.\n{line}")}),
                Some((Kind::Guide, line)),
            ),
            (
                "Write",
                json!({"file_path": guide, "content": format!("# Guide\n\n- Run the tests before you push.\n{line}\n")}),
                Some((Kind::Guide, line)),
            ),
            // A guide that is new, however long, and one that is far longer than a line.
            ("Write", new("CLAUDE.md", line), Some((Kind::Guide, line))),
            ("Write", new("CLAUDE.md", long), Some((Kind::Guide, long))),
            // The other places a chat's instructions live.
            (
                "Write",
                new(".claude/agents/tester.md", line),
                Some((Kind::Agent, line)),
            ),
            (
                "Write",
                new(".claude/skills/tidy/SKILL.md", line),
                Some((Kind::Skill, line)),
            ),
            (
                "Write",
                new(".claude/rules/ui/colour.md", line),
                Some((Kind::Guide, line)),
            ),
            (
                "Write",
                new(".claude/projects/x/memory/desk.md", line),
                Some((Kind::Memory, line)),
            ),
            (
                "Write",
                new("knowledge/everyone/rules/desk.md", line),
                Some((Kind::Rule, line)),
            ),
            (
                "Write",
                new("knowledge/people/p1/agents/a.md", line),
                Some((Kind::Agent, line)),
            ),
            (
                "mcp__helm__app_knowledge",
                json!({"action": "add_skill", "path": skill}),
                Some((Kind::Skill, "Tidy the desk.")),
            ),
            (
                "mcp__helm__app_mcp_call",
                json!({"name": "app_add_skill", "arguments": {"path": skill}}),
                Some((Kind::Skill, "Tidy the desk.")),
            ),
            // Not a save: a line that moved, a memory folder's index, a skill's own notes, a list,
            // marks alone, a small fix, another file, another tool.
            (
                "Edit",
                json!({"file_path": guide, "old_string": "# Guide", "new_string": "- Run the tests before you push.\n\n# Guide"}),
                None,
            ),
            (
                "Write",
                new(".claude/projects/x/memory/MEMORY.md", line),
                None,
            ),
            ("Write", new(".claude/skills/tidy/notes.md", line), None),
            ("mcp__helm__app_knowledge", json!({"action": "list"}), None),
            (
                "mcp__helm__app_save_rule",
                json!({"title": "T", "replace": "rules/t.md", "always": true}),
                None,
            ),
            (
                "Edit",
                json!({"file_path": guide, "old_string": "tests", "new_string": "checks"}),
                None,
            ),
            (
                "Write",
                json!({"file_path": "C:/work/notes.md", "content": line}),
                None,
            ),
            (
                "mcp__helm__app_mcp_call",
                json!({"name": "memory_search", "arguments": {"query": "x"}}),
                None,
            ),
        ] {
            let got = entry_of(tool, &input);
            assert_eq!(
                got.as_ref().map(|e| (e.kind, e.text.as_str())),
                want,
                "{tool} {input}"
            );
        }
    }

    #[test]
    fn the_plain_checks_name_what_will_not_last() {
        let saved = [(
            "Push small commits often".to_owned(),
            "rules/push.md".to_owned(),
        )];
        let exists = |t: &str| t == "app_schedule";
        let entry = |kind, title: &str, text: &str| Entry {
            kind,
            audience: "everyone".into(),
            when: "whole in every chat".into(),
            title: title.into(),
            text: text.into(),
            place: None,
            lines: false,
        };
        for (title, text, want) in [
            (
                "Say it once",
                "Say each thing once; use app_schedule for reminders.",
                None,
            ),
            ("Waits", "Wait 1.5 seconds between calls, 24-7.", None),
            (
                "Commits: push small and often",
                "Do it.",
                Some("rules/push.md"),
            ),
            ("T", "Since 2.4.1 this is off.", Some("a version number")),
            ("T", "Decided 2030-01-31.", Some("a date")),
            ("T", "See 1a2b3c4d for why.", Some("an id")),
            ("T", "For now, skip the tests.", Some("for now")),
            (
                "T",
                "Call app_do_everything first.",
                Some("app_do_everything"),
            ),
        ] {
            let got = findings(&entry(Kind::Rule, title, text), &saved, &exists);
            match want {
                None => assert!(got.is_empty(), "{text}: {got:?}"),
                Some(w) => assert!(got.len() == 1 && got[0].contains(w), "{text}: {got:?}"),
            }
        }
        // An address is not a version, a file is not a tool, and a guide names its own things.
        for (kind, text) in [
            (
                Kind::Rule,
                "The page is on 127.0.0.1 and starts in app_router.dart.",
            ),
            (Kind::Guide, "Call app_do_everything first."),
            (Kind::Skill, "Written for 2.4.1."),
        ] {
            let got = findings(&entry(kind, "T", text), &saved, &exists);
            assert!(got.is_empty(), "{text}: {got:?}");
        }
        // A memory is where such facts belong.
        let fact = entry(Kind::Memory, "T", "Checked 2030-01-31 on 2.4.1, for now.");
        assert!(findings(&fact, &[], &exists).is_empty());
    }

    struct Fixed(Mutex<Vec<Value>>, Result<Value, String>);
    impl Reader for Fixed {
        fn may_read(&self, chat_id: &str) -> bool {
            chat_id != "local"
        }
        fn ask(&self, job: &Value) -> Result<Value, String> {
            self.0.lock().unwrap().push(job.clone());
            self.1.clone()
        }
        fn said(&self, _: &str) -> Vec<String> {
            vec!["always say it once".into()]
        }
    }

    #[test]
    fn a_save_is_held_once_with_the_better_text_and_never_without_a_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let who = ChatKnowledge::default();
        let run = |chat: &str, answer: Result<Value, String>, args: &Value| {
            let reader = Arc::new(Fixed(Mutex::default(), answer));
            let mut s = Services::new();
            s.insert(Arc::new(ReaderHandle(reader.clone())));
            let entry = entry_of("app_save_rule", args).unwrap();
            let held = review(&s, tmp.path(), chat, &who, &entry);
            let asked = reader.0.lock().unwrap().clone();
            (held, asked)
        };
        let good = rule("Say it once", "Say each thing once.");
        let bad = rule("One bug", "For now, skip the tests.");
        let verdict = |v: &str, into: &str, text: &str| {
            Ok(json!({"verdict": v, "why": "It is one incident.", "into": into, "text": text}))
        };
        let down = || Err("no answer".to_owned());

        let (held, asked) = run("a", verdict("save", "", ""), &bad);
        assert_eq!(held, None, "the reader outranks the plain checks");
        assert_eq!(asked[0]["entry"]["text"], "For now, skip the tests.");
        assert_eq!(asked[0]["said"][0], "always say it once");
        assert_eq!(asked[0]["findings"].as_array().unwrap().len(), 1);

        for (chat, answer, args, want) in [
            (
                "b",
                verdict("rewrite", "", "Run the tests that cover the change."),
                &good,
                "Run the tests that cover",
            ),
            (
                "c",
                verdict("merge", "rules/tests.md", "Also on a Monday."),
                &good,
                "Read all of it first (app_knowledge, action list, read \"rules/tests.md\"), keep everything it says and add only what is missing:\n\nAlso on a Monday.",
            ),
            ("d", verdict("move", "memory", ""), &good, "memory_write"),
            ("e", verdict("drop", "", ""), &good, "Leave it out."),
            ("f", down(), &bad, "for now"),
        ] {
            let held = run(chat, answer.clone(), args).0.expect(chat);
            assert!(held.reason.contains(want), "{chat}: {}", held.reason);
            // The same save again goes through unread; the one after it is a new save.
            let (again, asked) = run(chat, answer.clone(), args);
            assert_eq!((again, asked.len()), (None, 0), "{chat}");
            assert!(run(chat, answer, args).0.is_some(), "{chat}");
        }
        // What the answer asked for goes through unread too, and nothing else does.
        let guide = tmp.path().join("CLAUDE.md");
        std::fs::write(&guide, "# Guide\n").unwrap();
        let line = |text: &str| {
            let args =
                json!({"file_path": guide.to_string_lossy(), "old_string": "", "new_string": text});
            entry_of("Edit", &args).unwrap()
        };
        let rule_of = |args: Value| entry_of("app_save_rule", &args).unwrap();
        let memory = |title: &str, body: &str| {
            entry_of("memory_write", &json!({"title": title, "body": body})).unwrap()
        };
        let first = rule_of(good.clone());
        let a = line("- Build the panel from its own folder, never from the root.");
        let b = line("- Name every test after the behaviour it checks, in plain words.");
        let better = "Open with the result, then the reason, and stop there.";
        for (case, answer, held, next, passes) in [
            ("same line", verdict("drop", "", ""), &a, a.clone(), true),
            ("another line", verdict("drop", "", ""), &a, b, false),
            (
                "better text, better title",
                verdict("rewrite", "", better),
                &first,
                rule_of(rule("Lead with the result", better)),
                true,
            ),
            (
                "the entry it named",
                verdict("merge", "rules/tests.md", "Also on a Monday."),
                &first,
                rule_of(
                    json!({"title": "Tests", "text": "Old words. Also on a Monday.", "replace": "rules/tests.md"}),
                ),
                true,
            ),
            (
                "a rule it did not name",
                verdict("merge", "rules/tests.md", "Also on a Monday."),
                &first,
                rule_of(
                    json!({"title": "Commits", "text": "Push small ones.", "replace": "rules/push.md"}),
                ),
                false,
            ),
            (
                "the other place",
                verdict("move", "memory", ""),
                &first,
                memory("How to answer", "Say each thing once."),
                true,
            ),
            (
                "a memory about something else",
                verdict("move", "task", ""),
                &first,
                memory("Backup", "The nightly backup goes to the second disk."),
                false,
            ),
        ] {
            let reader = Arc::new(Fixed(Mutex::default(), answer));
            let mut s = Services::new();
            s.insert(Arc::new(ReaderHandle(reader)));
            let look = |e: &Entry| review(&s, tmp.path(), case, &who, e);
            assert!(look(held).is_some(), "{case}");
            assert_eq!(look(&next).is_none(), passes, "{case}");
        }

        // An answer that came too late held nothing: the next save is read again.
        let late = run("late", verdict("drop", "", ""), &good).0.unwrap();
        forget(&late);
        assert_eq!(run("late", verdict("drop", "", ""), &good).1.len(), 1);

        // A chat on a local model: nothing it says is sent on, and the plain checks decide.
        let (held, asked) = run("local", verdict("drop", "", ""), &bad);
        assert!(held.unwrap().reason.contains("for now"));
        assert_eq!(asked.len(), 0);
        let (held, asked) = run("local", verdict("drop", "", ""), &good);
        assert_eq!((held, asked.len()), (None, 0));

        // No answer and nothing found: it is saved.
        assert_eq!(run("g", down(), &good).0, None);
    }
}
