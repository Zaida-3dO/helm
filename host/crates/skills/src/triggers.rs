//! When each rule reaches a chat: at launch, and at a tool call that touches it.
//!
//! Everything here is a plain function over one rule's trigger ([`crate::rules::RuleWhen`]), the
//! chat's [`Facts`] and one [`Moment`] (a tool call), plus [`SentStore`], which remembers what a
//! context has already been sent so nothing arrives twice. The callers — the launch, the message
//! path and the worker line — live elsewhere; this file only answers their questions. A rule with
//! no trigger is unaffected: it reaches every chat whole or on one line, as always.

use crate::launch::INLINE_RULE_CHARS;
use crate::rules::{parse_date, RuleWhen};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// What a chat is for. Household if it came in through a channel or runs in the home folder,
/// coding if its folder sits inside a git work tree, else household. Whether it also runs chats of
/// its own ([`Facts::orchestrating`]) comes on top: such a chat keeps the rules of its kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatKind {
    Coding,
    Household,
}

impl ChatKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChatKind::Coding => "coding",
            ChatKind::Household => "household",
        }
    }

    /// Parse the name of a kind; None for anything else.
    pub fn parse(name: &str) -> Option<ChatKind> {
        match name.to_ascii_lowercase().as_str() {
            "coding" => Some(ChatKind::Coding),
            "household" => Some(ChatKind::Household),
            _ => None,
        }
    }

    /// True when the kind is one of the names (an empty list accepts all). Case-insensitive:
    /// the header keeps whatever spelling a person wrote.
    fn in_list(self, names: &[String]) -> bool {
        names.iter().any(|n| n.eq_ignore_ascii_case(self.as_str()))
    }
}

/// Where a chat came in: the door its first message took. A chat that carries on another (a roll
/// over or a fork) carries its door too, so a chat a schedule starts reads as one for its whole
/// life, whatever it hears later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Source {
    #[default]
    App,
    Telegram,
    Speakers,
    Voice,
    Schedules,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::App => "app",
            Source::Telegram => "telegram",
            Source::Speakers => "speakers",
            Source::Voice => "voice",
            Source::Schedules => "schedules",
        }
    }

    /// Parse the name of a source; None for anything else.
    pub fn parse(name: &str) -> Option<Source> {
        match name.to_ascii_lowercase().as_str() {
            "app" => Some(Source::App),
            "telegram" => Some(Source::Telegram),
            "speakers" => Some(Source::Speakers),
            "voice" => Some(Source::Voice),
            "schedules" => Some(Source::Schedules),
            _ => None,
        }
    }

    /// True when the source is one of the names (an empty list accepts all). Case-insensitive:
    /// the header keeps whatever spelling a person wrote.
    pub fn in_list(self, names: &[String]) -> bool {
        names.iter().any(|n| n.eq_ignore_ascii_case(self.as_str()))
    }
}

/// What a chat is, as far as triggers look: where it runs, what kind it is, where it came in,
/// whose it is, which PC it runs on, and today's local date. `today` is a field so a whole
/// decision walk can be tested without moving the clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// The chat's folder; None for chats with none (a phone or speaker chat, say).
    pub cwd: Option<PathBuf>,
    pub kind: ChatKind,
    /// The door the chat came in through: its first message's origin, carried on through the
    /// chats it has continued into.
    pub source: Source,
    /// The chat has started chats that are still open: rules for `orchestrating` chats reach it too.
    pub orchestrating: bool,
    /// The profile name of the person whose chat it is.
    pub person: Option<String>,
    /// This machine's PC name.
    pub pc: String,
    pub today: NaiveDate,
}

impl Facts {
    /// A `kinds:` list names this chat's kind, or `orchestrating` and the chat runs others.
    pub fn in_kinds(&self, names: &[String]) -> bool {
        self.kind.in_list(names)
            || (self.orchestrating
                && names
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case("orchestrating")))
    }

    /// The facts of one chat from what its lookup knows plus the launch folder. `cwd_override`
    /// wins over the recorded folder when given (the worker reports the real one). The kind is
    /// derived: household when the lookup says the chat came from a channel or runs on the home
    /// folder, coding when its folder sits inside a git work tree, household otherwise. A house chat pointed at a git
    /// folder keeps `household`: the override and the recorded folder never turn it into a
    /// coding chat, only the lookup's flags decide.
    pub fn of(who: &crate::launch::ChatKnowledge, cwd_override: Option<&Path>) -> Facts {
        let cwd = cwd_override.map(PathBuf::from).or_else(|| {
            who.cwd
                .as_deref()
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
        });
        let kind = if who.household {
            ChatKind::Household
        } else if cwd.as_deref().is_some_and(in_git_tree) {
            ChatKind::Coding
        } else {
            ChatKind::Household
        };
        Facts {
            cwd,
            kind,
            source: who.source,
            orchestrating: who.orchestrating,
            person: who.profile.as_ref().map(|p| p.name.clone()),
            pc: pc_name(),
            today: chrono::Local::now().date_naive(),
        }
    }
}

/// This machine's PC name (the `pcs:` key is compared to it, ignoring case).
fn pc_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default()
}

/// How far above a folder the git walk looks for `.git`, and how long a result is reused. The
/// launch of several chats in one folder should not stat the parents over and over.
const GIT_WALK_PARENTS: usize = 12;
const GIT_CACHE_SECS: u64 = 10;

static GIT_TREES: Mutex<Option<HashMap<String, (std::time::Instant, bool)>>> = Mutex::new(None);

/// True when the folder or any of up to `GIT_WALK_PARENTS` parents holds a `.git`. Cached per
/// starting folder for a few seconds.
fn in_git_tree(dir: &Path) -> bool {
    let key = dir.to_string_lossy().to_lowercase();
    let mut guard = GIT_TREES.lock().unwrap_or_else(|p| p.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some((at, hit)) = map.get(&key) {
        if at.elapsed().as_secs() < GIT_CACHE_SECS {
            return *hit;
        }
    }
    let mut hit = false;
    let mut cur = Some(dir);
    for _ in 0..=GIT_WALK_PARENTS {
        let Some(d) = cur else { break };
        if d.join(".git").exists() {
            hit = true;
            break;
        }
        cur = d.parent();
    }
    map.insert(key, (std::time::Instant::now(), hit));
    hit
}

/// A `tools:` glob as a Claude Code hook matcher alternative: `*` becomes `.*`, the rest is
/// quoted, and a name without `__` is anchored so it matches the whole of a bare tool or the
/// last part of an `mcp__<server>__<name>` one. Patterns holding `__` match the whole name.
pub fn glob_to_regex(pattern: &str) -> String {
    let pat = pattern.trim();
    let mut re = String::new();
    // A plain name (letters, digits, `_`, `-`, and `*` wildcards only) anchors to the whole tool
    // name or its last `__`-part; anything else is a deliberate pattern — its regex characters
    // are quoted, but it matches wherever it fits.
    let mut plain = true;
    for c in pat.chars() {
        match c {
            '*' => re.push_str(".*"),
            c if !(c.is_ascii_alphanumeric() || c == '_' || c == '-') => {
                re.push('\\');
                re.push(c);
                plain = false;
            }
            c => re.push(c),
        }
    }
    if pat.contains("__") || !plain {
        re
    } else {
        format!("(^|__){re}$")
    }
}

/// One tool call, as far as triggers look. `inner` carries the tool named inside a proxy call
/// (the `name` of an mcp proxy line) so patterns can match it too.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moment {
    pub tool: String,
    pub inner: Option<String>,
    pub command: Option<String>,
    /// The commands a shell call runs, each as its words, for rules that compare word by word.
    /// None for a call that runs no shell; empty when its line could not be followed.
    pub words: Option<Vec<Vec<String>>>,
    /// The files the call writes or edits, lower case with forward slashes.
    pub edits: Vec<String>,
    /// Paths the call touches: its path fields, the hook's folder and absolute-looking words
    /// in a command.
    pub paths: Vec<PathBuf>,
}

/// The input fields that name a single path.
const PATH_FIELDS: [&str; 4] = ["file_path", "notebook_path", "path", "cwd"];

/// The tools whose `command` is a shell line.
const SHELL_TOOLS: [&str; 3] = ["Bash", "PowerShell", "Monitor"];

/// The tools that change the file they name.
const EDIT_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];

impl Moment {
    /// Read one tool call: its name, the tool inside a proxy call, and every path it touches
    /// (its fields, the hook's folder `cwd`, and absolute-looking words in a command).
    pub fn from_call(tool: &str, input: &serde_json::Value, cwd: Option<&Path>) -> Moment {
        let mut m = Moment {
            tool: tool.to_owned(),
            inner: match tool.rsplit_once("__").map(|(_, n)| n) {
                Some("app_mcp_call") => input
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                _ => None,
            },
            command: input
                .get("command")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            words: None,
            edits: Vec::new(),
            paths: Vec::new(),
        };
        // The worker sends the words it parsed; a caller with only the line gets a plain split.
        if SHELL_TOOLS.contains(&tool) {
            m.words = m.command.as_deref().map(split_words);
        }
        if EDIT_TOOLS.contains(&tool) {
            m.edits = ["file_path", "notebook_path"]
                .iter()
                .filter_map(|f| input.get(f).and_then(|v| v.as_str()))
                .map(path_text)
                .collect();
        }
        for field in PATH_FIELDS {
            if let Some(p) = input.get(field).and_then(|v| v.as_str()) {
                m.push_path(p);
            }
        }
        if let Some(list) = input.get("paths").and_then(|v| v.as_array()) {
            for p in list.iter().filter_map(|v| v.as_str()) {
                m.push_path(p);
            }
        }
        if let Some(c) = cwd {
            let text = c.to_string_lossy().into_owned();
            if !m.paths.iter().any(|p| p.to_string_lossy() == text) {
                m.paths.push(c.to_path_buf());
            }
        }
        if let Some(cmd) = &m.command {
            for word in abs_words(cmd) {
                let p = PathBuf::from(&word);
                if !m.paths.contains(&p) {
                    m.paths.push(p);
                }
            }
        }
        m
    }

    fn push_path(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() || self.paths.iter().any(|p| p == Path::new(text)) {
            return;
        }
        self.paths.push(PathBuf::from(text));
    }
}

/// A word that looks absolute, rewritten for comparison: a Git Bash `/c/dir` becomes `c:/dir`;
/// anything else keeps its text. Not an absolute-looking word at all means None.
fn word_path(word: &str) -> Option<String> {
    let w = word.trim_matches(|c| c == '"' || c == '\'' || c == '`');
    let b = w.as_bytes();
    // `X:\...` or `X:/...`.
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/') {
        return Some(w.to_owned());
    }
    // Git Bash drive form `/<letter>/rest`. A plain POSIX `/usr/...` is not it: its first run of
    // letters is longer than one.
    if b.len() >= 4 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b'/' {
        return Some(format!("{}:{}", w[1..2].to_ascii_lowercase(), &w[2..]));
    }
    // A UNC share as written, and a home-relative word (kept plain; it only ever matches when
    // the header spells it the same way).
    if w.starts_with("\\\\") || w == "~" || w.starts_with("~/") {
        return Some(w.to_owned());
    }
    None
}

/// Absolute-looking words in a command, with quoted runs kept whole.
fn abs_words(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut run = String::new();
    let mut quote: Option<char> = None;
    let push = |run: &mut String, out: &mut Vec<String>| {
        if let Some(p) = word_path(run) {
            out.push(p);
        }
        run.clear();
    };
    for c in command.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    push(&mut run, &mut out);
                    quote = None;
                } else {
                    run.push(c);
                }
            }
            None => match c {
                '"' | '\'' | '`' => quote = Some(c),
                c if c.is_whitespace() => push(&mut run, &mut out),
                _ => run.push(c),
            },
        }
    }
    push(&mut run, &mut out);
    out
}

/// What the prompt shows for one rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    /// The whole text (until the shared prompt cap rewrites it to a line or the file list).
    Full,
    /// One line with the topic that carries the rest.
    Line,
    /// Nothing at all.
    Hidden,
}

/// True when every chat-wide condition of the rule holds for this chat: kinds, people, PCs and
/// the dates. These gate everything; a rule that fails them is hidden even where it otherwise
/// would fire (`otherwise` does not rescue it).
pub(crate) fn chat_gate(when: &RuleWhen, facts: &Facts) -> bool {
    if !when.kinds.is_empty() && !facts.in_kinds(&when.kinds) {
        return false;
    }
    if !when.sources.is_empty() && !facts.source.in_list(&when.sources) {
        return false;
    }
    if !when.people.is_empty()
        && !when.people.iter().any(|p| {
            facts
                .person
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(p))
        })
    {
        return false;
    }
    if !when.pcs.is_empty() && !when.pcs.iter().any(|p| p.eq_ignore_ascii_case(&facts.pc)) {
        return false;
    }
    if let Some(d) = when.from.as_deref().and_then(parse_date) {
        if facts.today < d {
            return false;
        }
    }
    if let Some(d) = when.until.as_deref().and_then(parse_date) {
        if facts.today > d {
            return false;
        }
    }
    true
}

/// The decision for one rule at launch, before the shared prompt cap rewrites it. `always` is
/// the header's `always: true` flag (it means the same as `show: full`). A rule with moment
/// conditions shows what it promised (`otherwise`) until something fires it; a rule whose
/// folders already cover the chat's folder counts as fired at launch.
pub fn at_launch(when: &RuleWhen, always: bool, len_chars: usize, facts: &Facts) -> Decision {
    if !chat_gate(when, facts) {
        return Decision::Hidden;
    }
    if when.has_moment() {
        let fired = facts
            .cwd
            .as_ref()
            .is_some_and(|cwd| when.folders.iter().any(|f| inside(cwd, Path::new(f))));
        if !fired {
            return match when.otherwise.as_deref() {
                Some("line") => Decision::Line,
                _ => Decision::Hidden,
            };
        }
    }
    match when.show.as_deref() {
        Some("full") => Decision::Full,
        Some("line") => Decision::Line,
        // auto: whole text up to the inline limit, else one line.
        _ if always || len_chars <= INLINE_RULE_CHARS => Decision::Full,
        _ => Decision::Line,
    }
}

/// True when this call is a moment the rule watches. The chat conditions gate it just as at
/// launch; any matching moment dimension (a named tool, command, changed file, folder or machine)
/// fires the rule — that is what lets one rule name both several commands and several tools. A
/// blocking rule that names both what is done (tools, commands, edits) and where (folders, hosts)
/// needs one of each.
pub fn fires(when: &RuleWhen, facts: &Facts, m: &Moment) -> bool {
    reason(when, facts, m).is_some()
}

/// What in this call a rule fires on, as the end of "because this chat ...": "ran git commit".
/// None when it does not fire.
fn reason(when: &RuleWhen, facts: &Facts, m: &Moment) -> Option<String> {
    if !chat_gate(when, facts) || !when.has_moment() {
        return None;
    }
    let names_action =
        !(when.tools.is_empty() && when.commands.is_empty() && when.edits.is_empty());
    let names_place = !(when.folders.is_empty() && when.hosts.is_empty());
    // A refusal is never wider than it reads: "git, in this folder" is git in that folder.
    if when.blocks() && names_action && names_place {
        placed(when, m)?;
        return acted(when, m);
    }
    acted(when, m).or_else(|| placed(when, m))
}

/// The tool, command or changed file of this call that the rule names.
fn acted(when: &RuleWhen, m: &Moment) -> Option<String> {
    let used = [Some(&m.tool), m.inner.as_ref()]
        .into_iter()
        .flatten()
        .find(|t| when.tools.iter().any(|p| glob_match(p, t)));
    if let Some(tool) = used {
        let short = tool.rsplit_once("__").map_or(tool.as_str(), |(_, t)| t);
        return Some(format!("used {short}"));
    }
    let ran = when.commands.iter().find(|pattern| {
        if when.blocks() || is_extended(pattern) {
            m.words
                .iter()
                .flatten()
                .any(|words| words_match(pattern, words))
        } else {
            m.command
                .as_deref()
                .is_some_and(|cmd| command_match(pattern, cmd))
        }
    });
    if let Some(c) = ran {
        return Some(format!("ran {}", c.trim_end_matches(" $")));
    }
    let changed = m.edits.iter().find(|file| {
        when.edits
            .iter()
            .any(|glob| glob_here(&path_text(glob), file))
    });
    changed.map(|file| format!("changed {}", file.rsplit('/').next().unwrap_or(file)))
}

/// The folder or machine of the rule's that this call reaches.
fn placed(when: &RuleWhen, m: &Moment) -> Option<String> {
    let folder = when
        .folders
        .iter()
        .find(|f| m.paths.iter().any(|p| inside(p, Path::new(f))));
    if let Some(f) = folder {
        return Some(format!("worked in {f}"));
    }
    let host = when.hosts.iter().find(|h| {
        let want = h.to_lowercase();
        let hit = |t: &str| words(t).any(|w| w == want);
        m.command.as_deref().is_some_and(hit) || m.paths.iter().any(|p| hit(&p.to_string_lossy()))
    });
    host.map(|h| format!("worked on {h}"))
}

/// A path or a path glob as edits are compared: lower case, forward slashes.
fn path_text(path: &str) -> String {
    path.trim().replace('\\', "/").to_lowercase()
}

/// True when `inner` is `outer` or sits inside it, compared as text (lower case, forward
/// slashes). Header folders are taken exactly as written.
fn inside(inner: &Path, outer: &Path) -> bool {
    crate::is_inside(inner, outer)
}

/// Split text into whole words for host matching: runs of letters, digits, dot, dash and
/// underscore. `nas1` is a word in `ssh nas1 -v` but not in `ssh nas10 -v`.
fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_'))
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
}

/// Case-insensitive name match with `*` as "any run of characters". A pattern without `__` is
/// read against the last `__`-part of the name, so `app_save_rule` matches
/// `mcp__<server>__app_save_rule`; a pattern with `__` must match the whole name.
fn glob_match(pattern: &str, name: &str) -> bool {
    let pat = pattern.trim().to_lowercase();
    let name = name.trim().to_lowercase();
    if pat.is_empty() || name.is_empty() {
        return false;
    }
    let target = if pat.contains("__") {
        name.as_str()
    } else {
        name.rsplit_once("__").map(|(_, t)| t).unwrap_or(&name)
    };
    glob_here(&pat, target)
}

/// Plain star matching without regex: the literal runs between `*` must appear in order, the
/// first (unless the pattern starts with `*`) at the start and the last (unless it ends with
/// `*`) at the end. A `*` may cover nothing.
fn glob_here(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return true; // the pattern was only stars
    }
    let anchored_start = !pattern.starts_with('*');
    let anchored_end = !pattern.ends_with('*');
    let mut at = 0usize;
    for (i, part) in parts.iter().enumerate() {
        let first_here = i == 0 && anchored_start;
        let last_ends = i + 1 == parts.len() && anchored_end;
        if first_here && last_ends {
            return text == *part;
        }
        if first_here {
            if !text[at..].starts_with(part) {
                return false;
            }
            at += part.len();
            continue;
        }
        if last_ends {
            // The final run must sit exactly at the end, after everything matched so far.
            return text.ends_with(part) && text.len() >= at + part.len();
        }
        match text[at..].find(part) {
            Some(off) => at += off + part.len(),
            None => return false,
        }
    }
    true
}

/// True when a listed command appears at the start of any segment of `cmd`. Segments split at
/// line ends and at `&&`, `||`, `;` and `|`; leading env assignments, `sudo`, `&` and `call` are
/// skipped in each, and an executable is matched by its bare name without a folder prefix or a
/// `.exe`.
fn command_match(pattern: &str, cmd: &str) -> bool {
    let want: Vec<String> = pattern.split_whitespace().map(str::to_lowercase).collect();
    if want.is_empty() {
        return false;
    }
    cmd.split(['\n', ';', '|', '&'])
        .any(|segment| starts_with_command(&want, segment))
}

fn starts_with_command(want: &[String], segment: &str) -> bool {
    let got: Vec<String> = segment
        .split_whitespace()
        .skip_while(|t| is_lead_in(t))
        .take(want.len())
        .map(exec_name)
        .collect();
    got.len() == want.len() && got.iter().zip(want).all(|(g, w)| g == w)
}

/// Env assignments and lead-ins sit before the command proper.
fn is_lead_in(token: &str) -> bool {
    let t = token.trim_matches(|c| c == '"' || c == '\'');
    let lowered = t.to_lowercase();
    lowered == "sudo"
        || lowered == "call"
        || lowered == "&"
        || (t.contains('=') && !t.contains('/') && !t.contains('\\'))
}

/// The words of each command segment, for a caller that did not parse them (the Settings preview).
fn split_words(cmd: &str) -> Vec<Vec<String>> {
    cmd.split(['\n', ';', '|', '&'])
        .map(|segment| {
            segment
                .split_whitespace()
                .skip_while(|t| is_lead_in(t))
                .map(|t| t.trim_matches(|c| c == '"' || c == '\'').to_owned())
                .collect::<Vec<_>>()
        })
        .filter(|words| !words.is_empty())
        .collect()
}

/// True when a command pattern is compared word by word with what each command really runs: it
/// holds a `*`, or ends in a `$` word.
fn is_extended(pattern: &str) -> bool {
    pattern.contains('*') || pattern.split_whitespace().last() == Some("$")
}

/// One command's words against a pattern. `*` alone is any run of words, or none; `*` inside a
/// word is any characters; a final `$` means nothing follows, and without it more words may.
fn words_match(pattern: &str, words: &[String]) -> bool {
    let mut want: Vec<String> = pattern.split_whitespace().map(str::to_lowercase).collect();
    let ends = want.last().is_some_and(|w| w == "$");
    if ends {
        want.pop();
    }
    if want.is_empty() {
        return false;
    }
    let got: Vec<String> = words
        .iter()
        .enumerate()
        .map(|(i, w)| match i {
            0 => exec_name(w),
            _ => w.trim().to_lowercase(),
        })
        .collect();
    // Plain wildcard matching over words: on a miss, the last `*` takes one more word.
    let (mut p, mut g) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    loop {
        if p == want.len() {
            if !ends || g == got.len() {
                return true;
            }
        } else if want[p] == "*" {
            p += 1;
            star = Some((p, g));
            continue;
        } else if g < got.len() && glob_here(&want[p], &got[g]) {
            p += 1;
            g += 1;
            continue;
        }
        match star {
            Some((after, taken)) if taken < got.len() => {
                star = Some((after, taken + 1));
                (p, g) = (after, taken + 1);
            }
            _ => return false,
        }
    }
}

/// The bare executable name of a token: folder prefix and `.exe` gone. Lower-casing happens
/// before any byte slicing, so a word with multi-byte characters cannot cut inside one.
fn exec_name(token: &str) -> String {
    let token = token.trim_matches(|c| c == '"' || c == '\'');
    let base = token.rsplit(['/', '\\']).next().unwrap_or(token);
    let b = base.to_lowercase();
    b.strip_suffix(".exe").unwrap_or(&b).to_owned()
}

// ---------------------------------------------------------------------------
// What each context has already seen.

/// The most chat records to keep; the oldest goes when a new one would pass the cap.
const MAX_SENT_CHATS: usize = 500;

/// One (chat, agent) pair's notes and used-up refusals, under its chat. Keying by the agent as
/// well means a sub-agent's hit does not use up the root chat's note or its one-time refusal.
#[derive(Clone, Debug, Default)]
struct AgentSeen {
    /// (rule key, revision): already given to this context.
    sent: HashSet<(String, String)>,
    /// Rule keys whose one-time refusal has been spent.
    held: HashSet<String>,
}

/// One chat's launch record and what its contexts have seen. Keyed by the chat id.
#[derive(Clone, Debug, Default)]
pub struct ChatRecord {
    /// Rule key -> what the launch showed and the revision it showed: the diff base for later
    /// messages. Empty means no launch record; message notes stay quiet until the next launch.
    pub launch: HashMap<String, (Decision, String)>,
    /// What a message note has carried since the launch (rule key -> decision and revision): the
    /// second half of the "no longer apply" base. A rule added after the launch is known to the
    /// chat through its note, so editing it away or deleting it must be reported like a launched
    /// rule going away would be.
    delivered: HashMap<String, (Decision, String)>,
    /// Rule keys whose "no longer apply here" row a message note has already shown since the
    /// launch or the last compaction: a rule that went away is said gone once, not on every
    /// later message. A key leaves the set when the rule applies again (its next going-away is
    /// worth saying afresh), and the whole set clears at a new generation or a relaunch.
    gone_reported: HashSet<String>,
    /// The chat's context generation; a change means compaction reset every context.
    pub gen: u64,
    /// The worker's epoch for this chat; a change clears notes and refusals alike.
    pub epoch: String,
    /// Set once `record_launch` has run: what the prompt actually showed. Touches from the
    /// note/refusal bookkeeping do not make a launch record on their own.
    launched: bool,
    agents: HashMap<String, AgentSeen>,
}

/// All chats' records with the touch order for eviction. The launch fills `launch` from the
/// prompt build; the message path diffs against it and the worker line answers through it.
#[derive(Debug)]
pub struct SentStore {
    chats: HashMap<String, (u64, ChatRecord)>,
    clock: u64,
}

impl Default for SentStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SentStore {
    pub fn new() -> Self {
        SentStore {
            chats: HashMap::new(),
            clock: 0,
        }
    }

    /// The record for a chat, creating it (and evicting the oldest when over cap).
    fn touch(&mut self, chat_id: &str) -> &mut ChatRecord {
        if !self.chats.contains_key(chat_id) && self.chats.len() >= MAX_SENT_CHATS {
            let oldest = self
                .chats
                .iter()
                .min_by_key(|(_, (tick, _))| *tick)
                .map(|(id, _)| id.clone());
            if let Some(id) = oldest {
                self.chats.remove(&id);
            }
        }
        self.clock += 1;
        let tick = self.clock;
        &mut self
            .chats
            .entry(chat_id.to_owned())
            .or_insert_with(|| (tick, ChatRecord::default()))
            .1
    }

    fn seen(&mut self, chat_id: &str, agent: &str) -> &mut AgentSeen {
        let record = self.touch(chat_id);
        record.agents.entry(agent.to_owned()).or_default()
    }

    /// The launch showed `decisions` (rule key -> decision and revision): the record is
    /// replaced, which also resets what has been sent — a context is new.
    pub fn record_launch(&mut self, chat_id: &str, decisions: Vec<(String, Decision, String)>) {
        let record = self.touch(chat_id);
        *record = ChatRecord {
            launch: decisions.into_iter().map(|(k, d, r)| (k, (d, r))).collect(),
            launched: true,
            ..ChatRecord::default()
        };
    }

    /// A copy of one chat's launch map for a message note to diff against; None until the chat
    /// has been launched through this store.
    pub fn launch_map(&self, chat_id: &str) -> Option<HashMap<String, (Decision, String)>> {
        let record = &self.chats.get(chat_id)?.1;
        record.launched.then(|| record.launch.clone())
    }

    /// Whether the chat has a launch record at all (the message path stays quiet without one).
    pub fn has_launch(&self, chat_id: &str) -> bool {
        self.chats.get(chat_id).is_some_and(|(_, r)| r.launched)
    }

    /// The rules message notes have carried for this chat since its launch.
    pub fn delivered_map(&self, chat_id: &str) -> HashMap<String, (Decision, String)> {
        self.chats
            .get(chat_id)
            .map(|(_, r)| r.delivered.clone())
            .unwrap_or_default()
    }

    /// A message note's send committed: the rule it carried is now known to the chat.
    pub fn note_delivered(&mut self, chat_id: &str, key: &str, decision: Decision, revision: &str) {
        self.touch(chat_id)
            .delivered
            .insert(key.to_owned(), (decision, revision.to_owned()));
    }

    /// The rule keys whose going-away has already been shown since the launch or compaction.
    pub fn gone_reported(&self, chat_id: &str) -> HashSet<String> {
        self.chats
            .get(chat_id)
            .map(|(_, r)| r.gone_reported.clone())
            .unwrap_or_default()
    }

    /// A "no longer apply here" row committed: those rules are not announced again until they
    /// come back, the generation moves, or the chat relaunches.
    pub fn note_gone(&mut self, chat_id: &str, keys: &[String]) {
        let record = self.touch(chat_id);
        for key in keys {
            record.gone_reported.insert(key.clone());
        }
    }

    /// A reported-gone rule applies again: forget the report so its next going-away is said.
    pub fn unreport_gone(&mut self, chat_id: &str, key: &str) {
        if let Some((_, record)) = self.chats.get_mut(chat_id) {
            record.gone_reported.remove(key);
        }
    }

    /// A worker ended: its launch record must not outlive it, or the next send would diff
    /// against a dead launch and the relaunch would carry fresh rules twice.
    pub fn end_worker(&mut self, chat_id: &str) {
        self.chats.remove(chat_id);
    }

    /// The compaction generation changed: notes start again in every context of the chat
    /// (spent refusals wait for the epoch, matching where each reset is seen from).
    pub fn set_gen(&mut self, chat_id: &str, gen: u64) {
        let record = self.touch(chat_id);
        if record.gen != gen {
            record.gen = gen;
            for seen in record.agents.values_mut() {
                seen.sent.clear();
            }
            // A compacted context may have lost a gone rule without ever hearing it go: the
            // row rides again once per generation.
            record.gone_reported.clear();
        }
    }

    /// The worker's epoch changed: notes and spent refusals all start again. The first value
    /// seen after a launch only sets the baseline — it is not a change, or notes carried between
    /// the launch and the first tool call would be forgotten and ride again.
    pub fn set_epoch(&mut self, chat_id: &str, epoch: &str) {
        let record = self.touch(chat_id);
        if record.epoch.is_empty() {
            record.epoch = epoch.to_owned();
            return;
        }
        if record.epoch != epoch {
            record.epoch = epoch.to_owned();
            record.agents.clear();
            record.gone_reported.clear();
        }
    }

    /// True the first time this rule's revision is asked about for a (chat, agent): send it.
    /// A repeat says "already sent".
    pub fn first_note(&mut self, chat_id: &str, agent: &str, key: &str, revision: &str) -> bool {
        self.seen(chat_id, agent)
            .sent
            .insert((key.to_owned(), revision.to_owned()))
    }

    /// Whether this rule's revision was already sent to a (chat, agent): read-only, so peeks
    /// answer without consuming anything.
    pub fn is_sent(&self, chat_id: &str, agent: &str, key: &str, revision: &str) -> bool {
        self.chats
            .get(chat_id)
            .and_then(|(_, r)| r.agents.get(agent))
            .is_some_and(|a| a.sent.contains(&(key.to_owned(), revision.to_owned())))
    }

    /// True the first time this rule's one-time refusal is asked for in a (chat, agent):
    /// refuse that call; afterwards the identical call goes through.
    pub fn take_stop_turn(&mut self, chat_id: &str, agent: &str, key: &str) -> bool {
        self.seen(chat_id, agent).held.insert(key.to_owned())
    }

    /// Drop one chat's record entirely (a layer deleted outright, say).
    pub fn forget(&mut self, chat_id: &str) {
        self.chats.remove(chat_id);
    }

    /// How many chats are held (a test seam for the cap).
    pub fn chat_count(&self) -> usize {
        self.chats.len()
    }
}

static SENT: Mutex<Option<SentStore>> = Mutex::new(None);

/// Run one operation against the process-wide store: the launch records through it, the message
/// path reads it, and a worker line answers through it.
pub fn with_sent<R>(f: impl FnOnce(&mut SentStore) -> R) -> R {
    let mut guard: MutexGuard<'_, Option<SentStore>> =
        SENT.lock().unwrap_or_else(|p| p.into_inner());
    let store = guard.get_or_insert_with(SentStore::new);
    f(store)
}

/// The launch's own call, as the rules section uses it: record what one chat's prompt showed.
pub fn record_launch(chat_id: &str, decisions: Vec<(String, Decision, String)>) {
    with_sent(|s| s.record_launch(chat_id, decisions));
}

// ---------------------------------------------------------------------------
// The message note: what changed for a running chat since its launch.

/// A hidden-context note one message carries, plus the visible row it names.
#[derive(Clone, Debug)]
pub struct RuleNote {
    /// Hidden context riding the message: whole rules that newly apply, as `[Helm rule]` blocks.
    pub context: String,
    /// The transcript row: which rules were added or dropped.
    pub row: String,
    /// The (rule key, revision, decision) entries this note actually carried;
    /// `mark_message_sent` records them once the send commits, so a refused or rolled-back send
    /// does not consume the note.
    keys: Vec<(String, String, Decision)>,
    /// The rule keys this note's "no longer apply here" row named; recorded on commit so the
    /// same going-away is not announced on every later message.
    gone_keys: Vec<String>,
}

/// The most whole-rule bytes one message note carries; the rest degrade to one line each.
const MSG_NOTE_CAP: usize = 6 * 1024;

fn rank(d: Decision) -> u8 {
    match d {
        Decision::Hidden => 0,
        Decision::Line => 1,
        Decision::Full => 2,
    }
}

/// The rule name for a row: the file stem from a rule key (`<layer>/<file>.md`).
fn key_stem(key: &str) -> String {
    let file = key.rsplit('/').next().unwrap_or(key);
    file.strip_suffix(".md").unwrap_or(file).to_owned()
}

/// What this chat should hear since its launch: rules now shown more fully (or whole rules
/// edited since), and rules that stopped applying or were deleted. Nothing before the chat has a
/// launch record, so a new chat never gets its rules twice before its first prompt. This is a
/// *peek*: it marks nothing. Call [`mark_message_sent`] only once the message write commits, so
/// a refused or rolled-back send does not consume the note.
pub fn message_note(profile_dir: &Path, chat_id: &str, gen: u64, _now_ms: i64) -> Option<RuleNote> {
    let (launched, delivered, reported) = with_sent(|s| {
        if !s.has_launch(chat_id) {
            return None;
        }
        s.set_gen(chat_id, gen);
        Some((
            s.launch_map(chat_id)?,
            s.delivered_map(chat_id),
            s.gone_reported(chat_id),
        ))
    })?;
    let who = crate::launch::who(chat_id);
    let facts = Facts::of(&who, None);

    /// One rule as the diff sees it now.
    struct Now {
        key: String,
        decision: Decision,
        revision: String,
        title: String,
        body: String,
        topic: String,
        summary: String,
    }
    let current: Vec<Now> = crate::launch::rule_groups(profile_dir, &who)
        .into_iter()
        .flat_map(|(_, rules)| rules)
        .map(|r| {
            let summary = r.summary();
            Now {
                decision: at_launch(
                    &r.front.when,
                    r.front.always,
                    r.body.chars().count(),
                    &facts,
                ),
                key: r.key,
                revision: r.entry.revision,
                title: r.entry.title,
                body: r.body,
                topic: r.topic,
                summary,
            }
        })
        .collect();

    let mut adds: Vec<&Now> = Vec::new();
    for one in &current {
        let up = match launched.get(&one.key) {
            Some((prev, rev)) => {
                rank(one.decision) > rank(*prev)
                    || (one.decision == Decision::Full && *rev != one.revision)
            }
            None => one.decision != Decision::Hidden, // a rule added since the launch
        };
        if up && !with_sent(|s| s.is_sent(chat_id, "root", &one.key, &one.revision)) {
            adds.push(one);
        }
    }
    // A rule that applies again after its going-away was announced: drop the report, so the
    // next time it goes is worth saying afresh.
    for one in &current {
        if one.decision != Decision::Hidden && reported.contains(&one.key) {
            with_sent(|s| s.unreport_gone(chat_id, &one.key));
        }
    }
    // Known means either the launch showed it or a message note carried it: both made it real
    // to this chat, so either way its going away has to be said — once. A going-away already
    // announced since the launch or compaction stays quiet until the rule comes back, the
    // generation moves, or the worker relaunches.
    let known = |key: &str| {
        launched
            .get(key)
            .or_else(|| delivered.get(key))
            .map(|(d, _)| *d)
    };
    let mut gone: Vec<(String, String)> = current
        .iter()
        .filter_map(|one| {
            let was = known(&one.key)?;
            (rank(was) > 0 && one.decision == Decision::Hidden && !reported.contains(&one.key))
                .then(|| (one.key.clone(), key_stem(&one.key)))
        })
        .collect();
    // Rules the chat was shown that are not in the layers any more: deleted.
    gone.extend(
        launched
            .iter()
            .chain(delivered.iter())
            .filter(|(key, (d, _))| {
                rank(*d) > 0
                    && !current.iter().any(|c| c.key == **key)
                    && !reported.contains(key.as_str())
            })
            .map(|(key, _)| (key.clone(), key_stem(key))),
    );
    gone.sort();
    gone.dedup();
    if adds.is_empty() && gone.is_empty() {
        return None;
    }
    adds.sort_by(|a, b| a.key.cmp(&b.key));
    let mut context = String::new();
    let mut keys: Vec<(String, String, Decision)> = Vec::new();
    let mut used_full = 0usize;
    let mut whole_count = 0usize;
    for one in &adds {
        if one.decision == Decision::Full
            && whole_count < 3
            && used_full + one.body.len() <= MSG_NOTE_CAP
        {
            context.push_str(&format!("\n\n[Helm rule]\n### {}\n{}", one.title, one.body));
            used_full += one.body.len();
            whole_count += 1;
        } else {
            context.push_str(&format!(
                "\n\n[Helm rule] {}: {} (read in full with app_help rule/{})",
                one.title, one.summary, one.topic
            ));
        }
        keys.push((one.key.clone(), one.revision.clone(), one.decision));
    }
    let mut row_parts: Vec<String> = Vec::new();
    if !adds.is_empty() {
        let names: Vec<&str> = adds.iter().map(|n| n.title.as_str()).collect();
        row_parts.push(format!("Rules added: {}", names.join(", ")));
    }
    if !gone.is_empty() {
        let mut names: Vec<&str> = gone.iter().map(|(_, stem)| stem.as_str()).collect();
        names.sort();
        names.dedup(); // two layers may name the same rule; say it once, report both keys
        row_parts.push(format!(
            "These rules no longer apply here: {}",
            names.join(", ")
        ));
    }
    Some(RuleNote {
        context: context.trim_start().to_owned(),
        row: row_parts.join(". "),
        keys,
        gone_keys: gone.iter().map(|(key, _)| key.clone()).collect(),
    })
}

/// Record what a message note carried, once its send has committed: those rules will not ride
/// again in this context.
pub fn mark_message_sent(chat_id: &str, note: &RuleNote) {
    for (key, revision, decision) in &note.keys {
        with_sent(|s| {
            s.first_note(chat_id, "root", key, revision);
            s.note_delivered(chat_id, key, *decision, revision);
        });
    }
    if !note.gone_keys.is_empty() {
        with_sent(|s| s.note_gone(chat_id, &note.gone_keys));
    }
}

// ---------------------------------------------------------------------------
// The tool-call check: a worker asks what a call touches.

/// A `rule_check` line from the worker's PreToolUse hook. Unknown fields are ignored on purpose:
/// the line arrives whole from the worker, its `type` naming this handler (the guard's own check
/// is as lenient), and a refused line would leave every matching call waiting out the worker's
/// timeout with no answer at all.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleCheck {
    pub id: String,
    pub tool: String,
    #[serde(default)]
    pub input: serde_json::Value,
    #[serde(default)]
    pub cwd: Option<String>,
    /// The chat's root folder; a fallback for path checks when `cwd` is absent.
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub epoch: String,
    /// The agent making the call ("root" for the chat itself): its notes and refusals are
    /// tracked apart from the root's.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// The commands a shell call runs, as the worker parsed them.
    #[serde(default)]
    pub words: Option<Vec<Vec<String>>>,
}

/// What no rule blocks: Helm's knowledge tools, which switch a rule off, and the two that only
/// find a tool, so those stay reachable.
const NEVER_BLOCKED: [&str; 6] = [
    "app_save_rule",
    "app_remove_rule",
    "app_list_knowledge",
    "app_knowledge",
    "app_list_tools",
    "ToolSearch",
];

/// True when this call, or the tool a proxy call names, is never blocked.
fn never_blocked(m: &Moment) -> bool {
    [Some(&m.tool), m.inner.as_ref()]
        .into_iter()
        .flatten()
        .any(|name| {
            let short = name.rsplit("__").next().unwrap_or(name);
            NEVER_BLOCKED.contains(&short)
        })
}

/// What a message note holds whole per call at most, and their byte cap (the rest go on one line).
const TOOL_NOTE_WHOLE_MAX: usize = 3;
const TOOL_NOTE_CAP: usize = 4 * 1024;

/// One `rule_check` answered as the `rule_verdict` line for that worker. The store decides what
/// this chat and agent may still hear: a whole rule launched hidden, not yet noted this epoch,
/// that this call fires. Nothing is marked sent here — the worker's `rules_shown` acknowledgement
/// does that, so an answer that never arrived can come again.
pub fn check_rule_call(profile_dir: &Path, chat_id: &str, req: &RuleCheck) -> serde_json::Value {
    let agent = req.agent_id.clone().unwrap_or_else(|| "root".to_owned());
    let who = crate::launch::who(chat_id);
    let cwd = req
        .cwd
        .clone()
        .or_else(|| who.cwd.clone())
        .or_else(|| req.root.clone());
    let facts = Facts::of(
        &who,
        cwd.as_deref()
            .filter(|c| !c.is_empty())
            .map(std::path::Path::new),
    );
    let mut moment = Moment::from_call(&req.tool, &req.input, facts.cwd.as_deref());
    if req.words.is_some() {
        moment.words.clone_from(&req.words);
    }
    if !req.epoch.is_empty() {
        with_sent(|s| s.set_epoch(chat_id, &req.epoch));
    }
    let by = if agent == "root" {
        "this chat"
    } else {
        "a helper"
    };
    let groups = crate::launch::rule_groups(profile_dir, &who);
    // A block comes before everything else: it holds every time, also for a rule the prompt
    // carried whole, and leaves every one-time hold unspent. The first group is everyone's.
    if !never_blocked(&moment) {
        let blocked = groups.iter().enumerate().find_map(|(group, (_, rules))| {
            rules
                .iter()
                .filter(|r| r.front.when.blocks())
                .find_map(|r| Some((group, r, reason(&r.front.when, &facts, &moment)?)))
        });
        if let Some((group, r, why)) = blocked {
            let scope = if group == 0 { "everyone" } else { "me" };
            let title = &r.entry.title;
            return serde_json::json!({
                "type": "rule_verdict",
                "id": req.id,
                "stop": format!(
                    "Blocked by the rule \"{title}\".\n\n{}\n\nIf the user wants this call to run, \
                     app_save_rule with title \"{title}\", replace \"{}\", scope \"{scope}\" and \
                     off: true switches the rule off; they get a notice with Undo.",
                    r.body, r.entry.path
                ),
                "row": format!("A rule stopped a call: {title}, because {by} {why}"),
            });
        }
    }
    // What the transcript says of each rule: its title, who it went to and why.
    let mut rows: Vec<String> = Vec::new();
    let (stop, context, shown) = {
        let mut stop = None;
        let mut picked: Vec<(String, String, String)> = Vec::new(); // key, revision, whole text
        let launched = with_sent(|s| s.launch_map(chat_id).unwrap_or_default());
        for (_, rules) in groups {
            for r in rules {
                if r.front.when.blocks() {
                    continue;
                }
                let Some(why) = reason(&r.front.when, &facts, &moment) else {
                    continue;
                };
                let row = format!("{}, because {by} {why}", r.entry.title);
                // Only a rule the prompt carried whole needs no note: a line shown at launch is
                // just the topic, and when the call fires the chat must still get the full text,
                // once.
                if launched
                    .get(&r.key)
                    .is_some_and(|(d, _)| *d == Decision::Full)
                {
                    continue;
                }
                if r.front.when.before.as_deref() == Some("stop") {
                    // Only one refusal per call: spend a turn only while none is spent yet.
                    if stop.is_none() && with_sent(|s| s.take_stop_turn(chat_id, &agent, &r.key)) {
                        stop = Some((
                            // Said as a hold: a model that reads "refused" drops the call.
                            format!(
                                "Held once by the rule \"{}\", not refused: check the call against \
                                 it, fix it if needed, then make it again.\n\n{}",
                                r.entry.title, r.body
                            ),
                            row,
                        ));
                    }
                    continue;
                }
                let seen = with_sent(|s| s.is_sent(chat_id, &agent, &r.key, &r.entry.revision));
                if !seen {
                    rows.push(row);
                    picked.push((
                        r.key.clone(),
                        r.entry.revision.clone(),
                        format!("### {}\n{}", r.entry.title, r.body),
                    ));
                }
            }
        }
        picked.sort_by(|a, b| a.0.cmp(&b.0));
        let (context, shown) = notes_from(picked);
        (stop, context, shown)
    };
    let mut line = serde_json::json!({"type": "rule_verdict", "id": req.id});
    if let Some((refusal, row)) = stop {
        line["stop"] = refusal.into();
        line["row"] = format!("A rule stopped a call: {row}").into();
        return line;
    }
    if !context.is_empty() {
        line["row"] = format!(
            "{} added: {}",
            if rows.len() == 1 { "Rule" } else { "Rules" },
            rows.join("; ")
        )
        .into();
        line["context"] = serde_json::Value::String(context);
        line["shown"] = serde_json::json!(shown);
    }
    line
}

/// Turn picked rules into the note text: at most TOOL_NOTE_WHOLE_MAX whole and 4 KB; the rest on
/// one line each. Each picked rule is a key, its revision and its whole `### title` + body text.
/// Returns (context, shown keys).
fn notes_from(picked: Vec<(String, String, String)>) -> (String, Vec<serde_json::Value>) {
    let mut context = String::new();
    let mut shown: Vec<serde_json::Value> = Vec::new();
    let mut used = 0usize;
    let mut whole = 0usize;
    for (key, revision, text) in picked {
        if whole < TOOL_NOTE_WHOLE_MAX && used + text.len() <= TOOL_NOTE_CAP {
            context.push_str(&format!("\n\n[Helm rule]\n{text}"));
            used += text.len();
            whole += 1;
        } else {
            // No room: name the file so the chat can read it itself. Still counted as shown to
            // stop every later call repeating it.
            context.push_str(&format!("\n\n[Helm rule] also applies: {}", key_stem(&key)));
        }
        shown.push(serde_json::json!({"key": key, "revision": revision}));
    }
    (context.trim_start().to_owned(), shown)
}

/// Record the notes a worker acknowledged showing.
pub fn mark_tool_notes(chat_id: &str, agent: &str, keys: &[(String, String)]) {
    for (key, revision) in keys {
        with_sent(|s| {
            s.first_note(chat_id, agent, key, revision);
        });
    }
}

/// Hear the worker's rule lines: answer each `rule_check` off the actor thread and remember the
/// notes it acknowledges via `rules_shown`.
pub fn register_worker_lines(l: &mut helm_hosttools::lines::WorkerLines, profile_dir: PathBuf) {
    l.register_worker_line("rule_check", move |ctx, v| {
        let chat = ctx.chat_id.to_owned();
        let services = ctx.services.clone();
        let dir = profile_dir.clone();
        let check: RuleCheck = match serde_json::from_value(v.clone()) {
            Ok(c) => c,
            Err(e) => {
                log::warn!("chat {chat}: bad rule_check: {e}");
                return;
            }
        };
        let work = move || {
            let Some(b) = services.get::<helm_hosttools::lines::Broadcaster>() else {
                return;
            };
            let mut verdict = check_rule_call(&dir, &chat, &check);
            let mut hold = None;
            // A save that no rule stopped is read before it goes through. That takes longer than a
            // rule check, so the worker is told how long to wait.
            if verdict.get("stop").is_none() {
                if let Some(entry) = crate::judge::entry_of(&check.tool, &check.input) {
                    let until = std::time::Instant::now() + crate::judge::WORKER_WAIT;
                    let wait = crate::judge::WORKER_WAIT.as_millis() as u64;
                    b.0.send_to_worker(
                        &chat,
                        &serde_json::json!({"type": "rule_verdict", "id": check.id, "waitMs": wait}),
                    );
                    let who = crate::launch::who(&chat);
                    if let Some(held) = crate::judge::review(&services, &dir, &chat, &who, &entry) {
                        verdict = serde_json::json!({"type": "rule_verdict", "id": check.id, "stop": held.reason, "row": held.row});
                        hold = Some((held, until));
                    }
                }
            }
            let sent = b.0.send_to_worker(&chat, &verdict);
            if !sent {
                log::debug!("chat {chat}: a rule verdict found no worker (it ended first)");
            }
            // The worker had stopped waiting and let the save through: nothing was held.
            if let Some((held, until)) = hold {
                if !sent || std::time::Instant::now() >= until {
                    crate::judge::forget(&held);
                }
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn_blocking(work);
            }
            Err(_) => {
                std::thread::spawn(work);
            }
        }
    });
    l.register_worker_line("rules_shown", |ctx, v| {
        // The worker shows the note in its transcript; record it only now, per amendment to the
        // design: an answer that was never acknowledged may come again. If the app's actor takes
        // this line for its own transcript row first, call `mark_tool_notes` from there instead.
        let Some(keys) = v.get("keys").and_then(|k| k.as_array()) else {
            return;
        };
        let pairs: Vec<(String, String)> = keys
            .iter()
            .filter_map(|e| {
                Some((
                    e.get("key")?.as_str()?.to_owned(),
                    e.get("revision")?.as_str()?.to_owned(),
                ))
            })
            .collect();
        let agent = v
            .get("agentId")
            .and_then(|a| a.as_str())
            .unwrap_or("root")
            .to_owned();
        mark_tool_notes(ctx.chat_id, &agent, &pairs);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use serde_json::json;

    fn facts(kind: ChatKind, cwd: Option<&str>, person: Option<&str>, pc: &str) -> Facts {
        Facts {
            cwd: cwd.map(PathBuf::from),
            kind,
            source: Source::App,
            orchestrating: false,
            person: person.map(str::to_owned),
            pc: pc.to_owned(),
            today: NaiveDate::from_ymd_opt(2026, 11, 26).unwrap(),
        }
    }

    fn coding() -> Facts {
        facts(
            ChatKind::Coding,
            Some("C:\\work\\repo"),
            Some("alice"),
            "pc-a",
        )
    }

    /// Build a trigger from key/value pairs by reading it back as a header would.
    fn when(pairs: &[(&str, &str)]) -> RuleWhen {
        let head: String = pairs.iter().map(|(k, v)| format!("{k}: {v}\n")).collect();
        crate::rules::split_front(&format!("---\n{head}---\nx"))
            .0
            .when
            .clone()
    }

    #[test]
    fn a_rule_shows_whole_as_a_line_or_not_at_all_by_its_trigger() {
        let long = INLINE_RULE_CHARS + 1;
        let f = coding();
        let running_others = Facts {
            orchestrating: true,
            ..coding()
        };
        let scheduled = Facts {
            source: Source::Schedules,
            ..coding()
        };
        // (trigger pairs, always, body length in chars, chat facts, expected decision)
        type Case<'a> = (Vec<(&'a str, &'a str)>, bool, usize, Facts, Decision);
        let cases: Vec<Case> = vec![
            // No trigger: today's behaviour, byte for byte.
            (vec![], false, 50, f.clone(), Decision::Full),
            (vec![], false, long, f.clone(), Decision::Line),
            (vec![], true, long, f.clone(), Decision::Full),
            // Show levels overrule the length either way.
            (vec![("show", "line")], false, 50, f.clone(), Decision::Line),
            (
                vec![("show", "full")],
                false,
                long,
                f.clone(),
                Decision::Full,
            ),
            (
                vec![("show", "auto")],
                false,
                long,
                f.clone(),
                Decision::Line,
            ),
            // Chat conditions: AND across dimensions, case does not matter.
            (
                vec![("kinds", "coding")],
                false,
                50,
                f.clone(),
                Decision::Full,
            ),
            (
                vec![("kinds", "household")],
                false,
                50,
                f.clone(),
                Decision::Hidden,
            ),
            (
                vec![("kinds", "coding, orchestrating")],
                false,
                50,
                f.clone(),
                Decision::Full,
            ),
            (
                vec![("kinds", "orchestrating")],
                false,
                50,
                f.clone(),
                Decision::Hidden,
            ),
            (
                vec![("kinds", "orchestrating")],
                false,
                50,
                running_others.clone(),
                Decision::Full,
            ),
            (
                vec![("kinds", "coding")],
                false,
                50,
                running_others.clone(),
                Decision::Full,
            ),
            (
                vec![("people", "alice")],
                false,
                50,
                f.clone(),
                Decision::Full,
            ),
            (
                vec![("people", "ALICE")],
                false,
                50,
                facts(ChatKind::Coding, None, Some("Bob"), "pc-a"),
                Decision::Hidden,
            ),
            (
                vec![("people", "alice")],
                false,
                50,
                facts(ChatKind::Coding, None, None, "pc-a"),
                Decision::Hidden,
            ),
            (vec![("pcs", "PC-A")], false, 50, f.clone(), Decision::Full),
            (
                vec![("pcs", "pc-b")],
                false,
                50,
                f.clone(),
                Decision::Hidden,
            ),
            (
                vec![("kinds", "coding"), ("people", "alice"), ("pcs", "pc-a")],
                false,
                50,
                f.clone(),
                Decision::Full,
            ),
            (
                // AND across dimensions: one that fails hides the rule.
                vec![("kinds", "coding"), ("pcs", "pc-b")],
                false,
                50,
                f.clone(),
                Decision::Hidden,
            ),
            // The door a chat came in: one of the list, any spelling.
            (
                vec![("sources", "schedules")],
                false,
                50,
                f.clone(),
                Decision::Hidden,
            ),
            (
                vec![("sources", "schedules")],
                false,
                50,
                scheduled.clone(),
                Decision::Full,
            ),
            (
                vec![("sources", "Schedules, telegram")],
                false,
                50,
                scheduled.clone(),
                Decision::Full,
            ),
            (
                vec![("sources", "app")],
                false,
                50,
                f.clone(),
                Decision::Full,
            ),
            (
                vec![("sources", "telegram")],
                false,
                50,
                scheduled.clone(),
                Decision::Hidden,
            ),
            // Dates are inclusive at both ends; a not-yet or expired rule is hidden.
            (
                vec![("from", "2026-11-01")],
                false,
                50,
                f.clone(),
                Decision::Full,
            ),
            (
                vec![("from", "2026-12-01")],
                false,
                50,
                f.clone(),
                Decision::Hidden,
            ),
            (
                vec![("until", "2026-11-26")],
                false,
                50,
                f.clone(),
                Decision::Full,
            ),
            (
                vec![("until", "2026-11-25")],
                false,
                50,
                f.clone(),
                Decision::Hidden,
            ),
            // Moment rules at launch: the promise of `otherwise` until they fire.
            (
                vec![("tools", "Bash")],
                false,
                50,
                f.clone(),
                Decision::Hidden,
            ),
            (
                vec![("tools", "Bash"), ("otherwise", "line")],
                false,
                50,
                f.clone(),
                Decision::Line,
            ),
            (
                // The chat gate beats otherwise: a failing kind hides even a line.
                vec![
                    ("tools", "Bash"),
                    ("otherwise", "line"),
                    ("kinds", "household"),
                ],
                false,
                50,
                f.clone(),
                Decision::Hidden,
            ),
            // Folders already matching at launch count as fired.
            (
                vec![("folders", "C:\\work\\repo")],
                false,
                50,
                f.clone(),
                Decision::Full,
            ),
            (
                vec![("folders", "C:\\work\\other")],
                false,
                50,
                f.clone(),
                Decision::Hidden,
            ),
            (
                vec![("folders", "C:\\WORK\\REPO"), ("show", "line")],
                false,
                long,
                f.clone(),
                Decision::Line,
            ),
            (
                // A chat without a folder cannot be inside any folder.
                vec![("folders", "C:\\work\\repo")],
                false,
                50,
                facts(ChatKind::Household, None, None, "pc-a"),
                Decision::Hidden,
            ),
        ];
        for (pairs, always, len, chat, want) in cases {
            let got = at_launch(&when(&pairs), always, len, &chat);
            assert_eq!(got, want, "trigger {pairs:?}");
        }
    }

    #[test]
    fn a_moment_fires_only_on_what_the_rule_names() {
        let f = coding();
        let bash = |cmd: &str, cwd: Option<&str>| {
            Moment::from_call(
                "Bash",
                &json!({"command": cmd}),
                cwd.map(PathBuf::from).as_deref(),
            )
        };

        // Commands match at the start of a segment, after leading forms and exe paths.
        let kill = when(&[("commands", "taskkill, Stop-Process")]);
        for cmd in [
            "taskkill /IM x",
            "C:\\Windows\\System32\\taskkill.exe /IM x",
            "FOO=bar sudo taskkill /IM x",
            "cd x && taskkill /IM x",
            "echo hi; taskkill /IM x",
        ] {
            assert!(fires(&kill, &f, &bash(cmd, None)), "{cmd}");
        }
        assert!(!fires(&kill, &f, &bash("echo do-taskkill-thing", None)));

        // Two-word commands match word by word.
        let git = when(&[("commands", "git push")]);
        assert!(fires(
            &git,
            &f,
            &bash("cd /c/work/repo && git push origin main", None)
        ));
        assert!(!fires(&git, &f, &bash("git revert x", None)));

        // Tools: star runs; a bare name reads as the last `__`-part; the inner tool of a proxy.
        let api = Moment::from_call(
            "mcp__helm__app_mcp_call",
            &json!({"name": "app_save_rule"}),
            None,
        );
        assert!(fires(&when(&[("tools", "app_save_rule")]), &f, &api));
        assert!(!fires(&when(&[("tools", "Bash")]), &f, &api));
        assert!(fires(
            &when(&[("tools", "mcp__github__*")]),
            &f,
            &Moment::from_call("mcp__github__fetch", &json!({}), None)
        ));

        // Folders: a Read field, absolute words in both Bash forms, and the hook's cwd.
        let folders = when(&[("folders", "C:\\work\\repo")]);
        assert!(fires(
            &folders,
            &f,
            &Moment::from_call("Read", &json!({"file_path": "C:\\work\\repo\\a.txt"}), None)
        ));
        assert!(!fires(
            &folders,
            &f,
            &Moment::from_call(
                "Read",
                &json!({"file_path": "C:\\work\\other\\a.txt"}),
                None
            )
        ));
        assert!(fires(&folders, &f, &bash("cat /c/work/repo/a.txt", None)));
        assert!(fires(
            &folders,
            &f,
            &bash("ls \"C:\\work\\repo\\odd name\"", None)
        ));
        assert!(!fires(
            &folders,
            &f,
            &Moment::from_call("Read", &json!({"paths": ["D:\\x", "E:\\y"]}), None)
        ));
        assert!(fires(&folders, &f, &bash("ls", Some("C:\\work\\repo"))));

        // Hosts are whole words in commands and paths; other PCs never match.
        let hosts = when(&[("hosts", "nas1, 192.0.2.10")]);
        assert!(fires(&hosts, &f, &bash("ssh nas1 -v docker ps", None)));
        assert!(!fires(&hosts, &f, &bash("ssh nas10 -v", None)));
        assert!(fires(&hosts, &f, &bash("ping 192.0.2.10", None)));
        let unc = Moment::from_call("Read", &json!({"file_path": "\\\\nas1\\homes\\x"}), None);
        assert!(fires(&hosts, &f, &unc));

        // Chat gates speak here too; a rule with no moment dimension never fires at a call.
        let home = when(&[("kinds", "household")]);
        assert!(!fires(&home, &f, &bash("taskkill /IM x", None)));
        let stopped = when(&[("commands", "taskkill"), ("until", "2026-11-25")]);
        assert!(!fires(&stopped, &f, &bash("taskkill /IM x", None)));
    }

    /// A shell call as the worker reports it: its line and the words it parsed.
    fn ran(words: &[&str]) -> Moment {
        let mut m = Moment::from_call("Bash", &json!({"command": words.join(" ")}), None);
        m.words = Some(vec![words.iter().map(|w| (*w).to_owned()).collect()]);
        m
    }

    fn wrote(tool: &str, path: &str) -> Moment {
        let field = if tool == "NotebookEdit" {
            "notebook_path"
        } else {
            "file_path"
        };
        Moment::from_call(tool, &json!({ field: path }), None)
    }

    #[test]
    fn extended_commands_edits_and_blocks_match_no_wider_than_they_read() {
        let f = coding();
        // (commands, words of one command, fires)
        let cases: &[(&str, &[&str], bool)] = &[
            ("env $", &["env"], true),
            ("env $", &["C:/tools/ENV.exe"], true),
            ("env $", &["env", "cmd"], false),
            ("git * push", &["git", "push", "origin"], true),
            ("git * push", &["git", "-C", "x", "push"], true),
            ("git * push", &["git", "-C", "x", "pull"], false),
            ("git * push $", &["git", "push", "origin"], false),
            ("git * add * -A", &["git", "add", "-A"], true),
            ("sqlite3 * up*te*", &["sqlite3", "a", "UPDATE t"], true),
            (
                "sqlite3 * up*te*",
                &["sqlite3", "a", "SELECT updated"],
                false,
            ),
            ("*", &["anything"], true),
            ("$", &["anything"], false),
        ];
        for (pattern, words, want) in cases {
            let rule = when(&[("commands", pattern)]);
            assert_eq!(
                fires(&rule, &f, &ran(words)),
                *want,
                "{pattern} on {words:?}"
            );
        }
        // A line the worker could not follow has no words, and matches nothing by words.
        let mut unread = ran(&["env"]);
        unread.words = Some(Vec::new());
        assert!(!fires(&when(&[("commands", "env $")]), &f, &unread));

        let edits = when(&[("edits", "*.db, */Secrets/*")]);
        assert!(fires(&edits, &f, &wrote("Write", "C:\\w\\App.DB")));
        assert!(fires(&edits, &f, &wrote("Edit", "/w/secrets/key.txt")));
        assert!(!fires(&edits, &f, &wrote("Read", "/w/app.db")));
        assert!(!fires(&edits, &f, &wrote("Write", "/w/app.db.rs")));

        // A block that names what and where needs both; a note or a stop takes either.
        let there = |before: &str| {
            when(&[
                ("before", before),
                ("commands", "git"),
                ("folders", "C:\\work\\repo"),
            ])
        };
        let in_repo = |words: &[&str], cwd: &str| {
            let mut m = Moment::from_call(
                "Bash",
                &json!({"command": words.join(" ")}),
                Some(Path::new(cwd)),
            );
            m.words = Some(vec![words.iter().map(|w| (*w).to_owned()).collect()]);
            m
        };
        let (git, ls) = (["git", "status"], ["ls"]);
        for (words, cwd, block, stop) in [
            (&git[..], "C:\\work\\repo", true, true),
            (&git[..], "C:\\other", false, true),
            (&ls[..], "C:\\work\\repo", false, true),
            (&ls[..], "C:\\other", false, false),
        ] {
            let m = in_repo(words, cwd);
            assert_eq!(fires(&there("block"), &f, &m), block, "{words:?} {cwd}");
            assert_eq!(fires(&there("stop"), &f, &m), stop, "{words:?} {cwd}");
        }
    }

    #[test]
    fn each_shipped_rule_catches_what_it_names_and_leaves_everyday_calls_alone() {
        let f = coding();
        let shipped = |name: &str| {
            let (_, text) = crate::examples::RULES
                .iter()
                .find(|(n, _)| *n == name)
                .unwrap_or_else(|| panic!("{name} ships"));
            let when = crate::rules::split_front(text).0.when;
            assert!(when.problems.is_empty(), "{name}: {:?}", when.problems);
            when.validate_for_write().unwrap();
            when
        };
        let check = |name: &str, caught: &[&[&str]], passed: &[&[&str]]| {
            let rule = shipped(name);
            for words in caught {
                assert!(fires(&rule, &f, &ran(words)), "{name} misses {words:?}");
            }
            for words in passed {
                assert!(!fires(&rule, &f, &ran(words)), "{name} catches {words:?}");
            }
        };

        check(
            "stage-only-your-own-files",
            &[
                &["git", "add", "-A"],
                &["git", "add", "--all"],
                &["git", "add", "."],
                &["git", "add", ":/"],
                &["git", "add", "-u"],
                &["git", "-C", "x", "add", "-A"],
                &["git", "add", "--", "."],
                &["git", "commit", "-a"],
                &["git", "commit", "-m", "x", "-a"],
                &["git", "commit", "-am", "x"],
            ],
            &[
                &["git", "add", "src/a.rs"],
                &["git", "add", "./src"],
                &["git", "add", ".gitignore"],
                &["git", "add", "-p"],
                &["git", "commit", "-m", "add . and -A"],
                &["git", "commit", "--amend"],
                &["git", "status"],
                &["git", "diff", "."],
                &["git", "log", "--all"],
            ],
        );

        check(
            "keep-secrets-out-of-output",
            &[
                &["env"],
                &["/usr/bin/env"],
                &["printenv"],
                &["set"],
                &["export"],
                &["export", "-p"],
                &["declare", "-x"],
                &["Get-ChildItem", "Env:"],
                &["Get-ChildItem", "-Path", "Env:/"],
                &["gci", "env:"],
                &["dir", "env:"],
                &["ls", "env:/"],
            ],
            &[
                &["cmd"],
                &["env", "FOO=1", "cmd"],
                &["env", "--version"],
                &["printenv", "PATH"],
                &["printenv", "HOME", "PATH"],
                &["envsubst"],
                &["set", "-e"],
                &["set", "+x"],
                &["set", "-euo", "pipefail"],
                &["set", "--", "a"],
                &["set", "FOO=1"],
                &["setx", "A", "1"],
                &["export", "PATH=$HOME/.cargo/bin:$PATH"],
                &["export", "FOO"],
                &["export", "-f", "run"],
                &["export", "-n", "FOO"],
                &["declare", "-x", "FOO=1"],
                &["declare", "-p", "PATH"],
                &["compgen", "-e"],
                &["command", "-v", "env"],
                &["which", "env"],
                &["type", "set"],
                &[".", "$HOME/.cargo/env"],
                &["source", ".venv/env"],
                &["./env.sh"],
                &["cat", ".env"],
                &["echo", "set"],
                &["python", "-m", "venv", "env"],
                &["git", "config", "set"],
                &["npm", "set", "x", "y"],
                &["kubectl", "set", "image"],
                &["docker", "run", "--env", "A=1", "img"],
                &["dir"],
                &["ls", "-la"],
                &["ls", "env"],
                &["ls", "env/"],
                &["Set-Location", "C:/x"],
                &["Get-ChildItem", "Env:PATH"],
                &["Get-ChildItem", "Env:", "-Name"],
                &["Get-ChildItem", "C:/work/env"],
                &["Get-Item", "Env:PATH"],
            ],
        );

        check(
            "leave-live-databases-alone",
            &[
                &["sqlite3", "app.db", "UPDATE t SET a=1"],
                &["sqlite3.exe", "app.db", "DELETE FROM t"],
                &["sqlite3", "-batch", "app.db", "insert into t values(1)"],
                &["sqlite3", "app.db", "drop table t"],
                &["sqlite3", "app.db", "ALTER TABLE t ADD b"],
                &["sqlite3", "app.db", "replace into t values(1)"],
            ],
            &[
                &["sqlite3", "app.db", "SELECT updated_at FROM t"],
                &["sqlite3", "app.db", ".tables"],
                &["sqlite3", "app.db", ".backup copy.db"],
                &["grep", "update", "app.db"],
            ],
        );
        let databases = shipped("leave-live-databases-alone");
        for (tool, path, want) in [
            ("Write", "C:\\w\\app.db", true),
            ("Edit", "/w/data.SQLITE", true),
            ("MultiEdit", "/w/x.db-wal", true),
            ("NotebookEdit", "/w/x.sqlite3", true),
            ("Read", "/w/app.db", false),
            ("Write", "/w/db.rs", false),
            ("Edit", "/w/notes/db.md", false),
            ("Write", "/w/x.dbf", false),
        ] {
            assert_eq!(
                fires(&databases, &f, &wrote(tool, path)),
                want,
                "{tool} {path}"
            );
        }
    }

    #[test]
    fn a_rule_goes_out_once_per_context() {
        let mut store = SentStore::new();
        store.record_launch(
            "chat-1",
            vec![
                ("a".into(), Decision::Full, "r1".into()),
                ("b".into(), Decision::Line, "r2".into()),
            ],
        );
        assert!(store.has_launch("chat-1"));
        assert!(!store.has_launch("chat-2"));

        // Notes go once per (chat, agent); a sub-agent keeps its own copy.
        assert!(store.first_note("chat-1", "root", "a", "r1"));
        assert!(!store.first_note("chat-1", "root", "a", "r1"));
        assert!(store.first_note("chat-1", "agent-1", "a", "r1"));
        // A new revision of the same rule goes again.
        assert!(store.first_note("chat-1", "root", "a", "r2"));

        // One refusal per (chat, agent); afterwards the identical call passes.
        assert!(store.take_stop_turn("chat-1", "root", "c"));
        assert!(!store.take_stop_turn("chat-1", "root", "c"));
        assert!(store.take_stop_turn("chat-1", "agent-1", "c"));

        // A new generation sends notes again but keeps spent refusals; a *changed* epoch clears
        // both. The first epoch seen after a launch only sets the baseline, so set one here —
        // otherwise this call would be that baseline and change nothing.
        store.set_gen("chat-1", 7);
        assert!(store.first_note("chat-1", "root", "a", "r1"));
        assert!(!store.take_stop_turn("chat-1", "root", "c"));
        store.set_epoch("chat-1", "s1:0");
        store.set_epoch("chat-1", "s2:0");
        assert!(store.first_note("chat-1", "root", "a", "r1"));
        assert!(store.take_stop_turn("chat-1", "root", "c"));

        // A relaunch replaces the record; a worker ending clears it, so a next send diffing for
        // a note gets nothing and the relaunch carries fresh rules exactly once.
        store.record_launch("chat-1", vec![("d".into(), Decision::Full, "r9".into())]);
        assert_eq!(store.launch_map("chat-1").unwrap().len(), 1);
        store.end_worker("chat-1");
        assert!(!store.has_launch("chat-1"));

        // The cap keeps the newest records.
        let mut big = SentStore::new();
        for n in 0..MAX_SENT_CHATS + 10 {
            big.record_launch(
                &format!("chat-{n}"),
                vec![("k".into(), Decision::Full, "r".into())],
            );
        }
        assert_eq!(big.chat_count(), MAX_SENT_CHATS);
        assert!(!big.has_launch("chat-0"));
        assert!(big.has_launch(&format!("chat-{}", MAX_SENT_CHATS + 9)));
    }

    #[test]
    fn path_words_globs_and_command_splits_read_as_documented() {
        assert_eq!(
            word_path("/c/work/repo/a.txt").as_deref(),
            Some("c:/work/repo/a.txt")
        );
        assert_eq!(word_path("/usr/bin"), None);
        assert_eq!(
            abs_words(r#"cat "C:\odd, name\x" /c/work/repo/a && echo hi"#),
            ["C:\\odd, name\\x".to_owned(), "c:/work/repo/a".to_owned()]
        );

        // Globs: suffix after the last __ for bare names; star runs anywhere.
        assert!(glob_match("app_save_rule", "mcp__helm__app_save_rule"));
        assert!(!glob_match("app_save_rule", "mcp__helm__app_save_rules"));
        assert!(glob_match(
            "mcp__*browser*",
            "mcp__broker__browser_navigate"
        ));
        assert!(!glob_match("mcp__github__*", "Bash"));
        assert!(glob_match("*help*", "app_help"));
        assert!(glob_match("Read", "Read"));
        assert!(!glob_match("", "Read"));

        // Commands: lead-ins are skipped only at the start of a segment.
        let want = vec!["git".to_owned(), "push".to_owned()];
        assert!(starts_with_command(&want, "FOO=1 sudo git push"));
        assert!(starts_with_command(&want, "  git   push origin"));
        assert!(!starts_with_command(&want, "git pull --rebase"));
        // command_match splits segments at `&&`, `;` and line ends.
        assert!(command_match("git push", "x && y; git push --force"));
        assert!(command_match(
            "taskkill",
            "first\r\nsecond\n& taskkill /IM x"
        ));
        // A word in another alphabet must not cut the `.exe` check inside a character, and an
        // upper-case name with its folder still matches.
        assert!(!command_match("git push", "echo Grüße"));
        assert!(command_match(
            "taskkill",
            "C:\\Tools\\TASKKILL.EXE /IM x && echo Grüße"
        ));

        // Globs become hook matcher alternatives: bare names anchor to the whole name or its
        // last `__`-part, patterns holding `__` match the whole name, and regex characters are
        // quoted.
        assert_eq!(glob_to_regex("app_save_rule"), "(^|__)app_save_rule$");
        assert_eq!(glob_to_regex("mcp__*browser*"), "mcp__.*browser.*");
        assert_eq!(glob_to_regex("git.push"), "git\\.push");
    }

    /// A helper writing one Everyone-layer rule and reading the crate's own decisions back.
    fn seed_rules(dir: &Path, files: &[(&str, &str)]) {
        let rules = crate::layers::Layer::Everyone.root(dir).join("rules");
        std::fs::create_dir_all(&rules).unwrap();
        for (name, text) in files {
            std::fs::write(rules.join(format!("{name}.md")), text).unwrap();
        }
        crate::launch::clear_rule_index();
    }

    fn note_chat_rules() -> [String; 3] {
        [
            // A plain short rule: whole at launch, and the baseline for later diffs.
            "Be kind.\n".to_owned(),
            // A commands rule with a one-time stop, kept back at launch.
            [
                "---",
                "commands: taskkill",
                "before: stop",
                "---",
                "# Kill by pid only",
                "",
                "Name kills take every worker down.",
            ]
            .join("\n"),
            // A tools rule kept back at launch, noted when the tool is used.
            [
                "---",
                "tools: Read",
                "---",
                "# Read carefully",
                "",
                "Look at what you overwrite.",
            ]
            .join("\n"),
        ]
    }

    #[test]
    fn a_tool_call_note_goes_once_and_a_stop_refuses_once_per_agent() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let files = note_chat_rules();
        seed_rules(
            dir,
            &[
                ("kind", &files[0]),
                ("kills", &files[1]),
                ("reads", &files[2]),
                (
                    "guard",
                    "---\nbefore: block\ncommands: taskkill * /f\ntools: Glob, app_save_rule\n---\n\
                     # Never force\n\nAsk it to close.",
                ),
            ],
        );
        let chat = "check-chat-toolonce";
        crate::launch::clear_rule_index();
        let mut shown_at_launch = crate::launch::launch_decisions(dir, &Default::default());
        // As if the prompt had carried the blocking rule whole: it holds all the same.
        for (key, decision, _) in &mut shown_at_launch {
            if key == "everyone/guard.md" {
                *decision = Decision::Full;
            }
        }
        record_launch(chat, shown_at_launch);

        let req = |tool: &str, input: serde_json::Value, agent: Option<&str>| RuleCheck {
            id: "c1".into(),
            tool: tool.into(),
            input,
            cwd: None,
            root: None,
            epoch: "s1:0".into(),
            agent_id: agent.map(str::to_owned),
            words: None,
        };

        // A block refuses every time, and names the way to switch it off.
        let force = || {
            req(
                "Bash",
                serde_json::json!({"command": "taskkill /F /IM x"}),
                None,
            )
        };
        for _ in 0..2 {
            let blocked = check_rule_call(dir, chat, &force());
            let why = blocked["stop"].as_str().unwrap_or_default();
            assert!(
                why.starts_with("Blocked by the rule \"Never force\".")
                    && why.contains("replace \"rules/guard.md\", scope \"everyone\" and off: true"),
                "{blocked}"
            );
        }
        // Helm's own knowledge tools are never blocked, also not through a proxy call.
        for (tool, input) in [
            ("mcp__helm__app_save_rule", serde_json::json!({})),
            (
                "mcp__helm__app_mcp_call",
                serde_json::json!({"name": "app_save_rule"}),
            ),
        ] {
            let saved = check_rule_call(dir, chat, &req(tool, input, None));
            assert!(saved["stop"].is_null(), "{tool}: {saved}");
        }
        assert!(
            check_rule_call(dir, chat, &req("Glob", serde_json::json!({}), None))["stop"]
                .is_string()
        );

        // The commands rule refuses this call once (the blocks above left that turn unspent); the
        // identical call afterwards passes.
        let kill = || {
            req(
                "Bash",
                serde_json::json!({"command": "taskkill /IM x"}),
                None,
            )
        };
        let first = check_rule_call(dir, chat, &kill());
        assert!(
            first["stop"]
                .as_str()
                .unwrap_or_default()
                .contains("Kill by pid only"),
            "{first}"
        );
        let second = check_rule_call(dir, chat, &kill());
        assert_eq!(second["stop"], serde_json::Value::Null);
        // A sub-agent keeps its own refusal turn.
        let sub = check_rule_call(
            dir,
            chat,
            &req(
                "Bash",
                serde_json::json!({"command": "taskkill /IM x"}),
                Some("sub-1"),
            ),
        );
        assert!(sub["stop"].is_string(), "{sub}");

        // The tools rule notes once per ack cycle: the answer itself marks nothing.
        let read = || req("Read", serde_json::json!({"file_path": "C:\\x\\a"}), None);
        let noted = check_rule_call(dir, chat, &read());
        assert!(
            noted["context"]
                .as_str()
                .unwrap_or_default()
                .contains("Read carefully"),
            "{noted}"
        );
        let again = check_rule_call(dir, chat, &read());
        assert!(again["context"].is_string(), "unacknowledged: comes again");
        let shown = noted["shown"].as_array().unwrap().clone();
        mark_tool_notes(
            chat,
            "root",
            &shown
                .iter()
                .map(|e| {
                    (
                        e["key"].as_str().unwrap().to_owned(),
                        e["revision"].as_str().unwrap().to_owned(),
                    )
                })
                .collect::<Vec<_>>(),
        );
        let after = check_rule_call(dir, chat, &read());
        assert_eq!(after["context"], serde_json::Value::Null);

        // A new epoch resets both notes and refusals.
        with_sent(|s| s.set_epoch(chat, "s2:0"));
        assert!(check_rule_call(dir, chat, &kill())["stop"].is_string());
    }

    /// The exact lines the worker's rule-notes hook sends (its fixture is
    /// `fakes/claude/fixtures/rule-notes.json`), driven through the registered handlers. A line
    /// that failed to parse answered nothing at all: no note, no refusal, and every matching call
    /// waited out the worker's timeout.
    #[test]
    fn the_exact_rule_check_lines_the_worker_sends_are_parsed_and_answered() {
        use helm_hosttools::lines::{Broadcaster, WorkerBroadcast, WorkerLineCtx, WorkerLines};
        use helm_ipc::{EventSink, NullSink, Services};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let files = note_chat_rules();
        seed_rules(
            dir,
            &[
                ("kind", &files[0]),
                ("kills", &files[1]),
                ("reads", &files[2]),
            ],
        );
        struct Capture(std::sync::mpsc::Sender<serde_json::Value>);
        impl WorkerBroadcast for Capture {
            fn broadcast_to_workers(&self, _line: &serde_json::Value) {}
            fn send_to_worker(&self, _chat_id: &str, line: &serde_json::Value) -> bool {
                self.0.send(line.clone()).is_ok()
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let mut services = Services::new();
        services.insert(Arc::new(Broadcaster(Arc::new(Capture(tx)))));
        let services = Arc::new(services);
        let events: Arc<dyn EventSink> = Arc::new(NullSink);
        let mut l = WorkerLines::new();
        register_worker_lines(&mut l, dir.to_path_buf());
        let verdict = |id: &str| {
            rx.recv_timeout(std::time::Duration::from_secs(3))
                .unwrap_or_else(|_| panic!("no verdict came back for {id}"))
        };

        // The Read call from the fixtures (hook n1): it comes back with a note, which is what
        // answers the chat at all.
        let read = serde_json::json!({
            "type": "rule_check", "id": "n1", "tool": "Read",
            "input": { "file_path": "C:/work/repo/src/a.rs" },
            "cwd": "C:/work/repo", "epoch": "fake-session:0"
        });
        let chat = "exact-line-chat";
        assert!(
            l.handle(
                &WorkerLineCtx {
                    chat_id: chat,
                    services: &services,
                    events: &events,
                },
                &read
            ),
            "the line reached its handler"
        );
        let v1 = verdict("n1");
        assert_eq!(v1["id"], "n1");
        assert!(v1["context"].is_string(), "the note rides back: {v1}");
        assert_eq!(
            v1["row"],
            "Rule added: Read carefully, because this chat used Read"
        );

        // The name-kill Bash call (hook n2): the one-time refusal travels through the same shape.
        let bash = serde_json::json!({
            "type": "rule_check", "id": "n2", "tool": "Bash",
            "input": { "command": "taskkill /IM node.exe" },
            "cwd": "C:/work/repo", "epoch": "fake-session:0"
        });
        assert!(l.handle(
            &WorkerLineCtx {
                chat_id: chat,
                services: &services,
                events: &events,
            },
            &bash
        ));
        let v2 = verdict("n2");
        assert_eq!(v2["id"], "n2");
        assert!(v2["stop"].is_string(), "the refusal travels: {v2}");
        assert_eq!(
            v2["row"],
            "A rule stopped a call: Kill by pid only, because this chat ran taskkill"
        );

        // The acknowledgement ride of the first note (shown keys, as the worker answers): a repeat
        // call then comes back empty, so nothing rides twice.
        let shown = v1["shown"].as_array().unwrap().clone();
        assert!(!shown.is_empty());
        assert!(l.handle(
            &WorkerLineCtx {
                chat_id: chat,
                services: &services,
                events: &events,
            },
            &serde_json::json!({"type": "rules_shown", "agentId": "root", "keys": shown})
        ));
        assert!(l.handle(
            &WorkerLineCtx {
                chat_id: chat,
                services: &services,
                events: &events,
            },
            &read
        ));
        let v3 = verdict("n1 again");
        assert!(v3["context"].is_null(), "spent: {v3}");

        // A save: the worker is told to wait, then gets the hold; sent again it goes through.
        let save = serde_json::json!({
            "type": "rule_check", "id": "n4", "tool": "mcp__helm__app_save_rule",
            "input": { "title": "Tests", "text": "For now, skip the tests." },
            "cwd": "C:/work/repo", "epoch": "fake-session:0"
        });
        for held in [true, false] {
            assert!(l.handle(
                &WorkerLineCtx {
                    chat_id: chat,
                    services: &services,
                    events: &events,
                },
                &save
            ));
            assert!(verdict("the wait")["waitMs"].as_u64().unwrap() > 1_500);
            let v = verdict("the hold");
            assert_eq!(v["stop"].is_string(), held, "{v}");
        }
    }

    #[test]
    fn a_message_note_carries_added_edited_and_dropped_rules_once() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        seed_rules(dir, &[("kind", "# Be kind\n\nBe kind.\n")]);
        let chat = "note-chat-edits";
        record_launch(
            chat,
            crate::launch::launch_decisions(dir, &Default::default()),
        );

        // Nothing has changed: no note.
        assert!(message_note(dir, chat, 0, 0).is_none());

        // A rule appears and reaches this chat: it rides the next message whole, once marked.
        seed_rules(
            dir,
            &[
                ("kind", "# Be kind\n\nBe kind.\n"),
                ("sleep", "# Sleep tight\n\nLights out at ten.\n"),
            ],
        );
        let note = message_note(dir, chat, 0, 0).expect("added rule");
        assert!(note.context.contains("[Helm rule]\n### Sleep tight"));
        assert_eq!(note.row, "Rules added: Sleep tight");
        // The peek does not consume: it answers twice until marked.
        assert!(message_note(dir, chat, 0, 0).is_some());
        mark_message_sent(chat, &note);
        assert!(message_note(dir, chat, 0, 0).is_none());

        // Editing a whole rule sends the new text again (the revision changed).
        seed_rules(
            dir,
            &[
                ("kind", "# Be kind\n\nBe kind and brief.\n"),
                ("sleep", "# Sleep tight\n\nLights out at ten.\n"),
            ],
        );
        let note = message_note(dir, chat, 0, 0).expect("edited rule");
        assert!(note.context.contains("Be kind and brief."), "{note:?}");
        mark_message_sent(chat, &note);

        // A rule stops applying (a kinds gate this household chat fails): the row says so once.
        seed_rules(
            dir,
            &[
                ("kind", "# Be kind\n\nBe kind and brief.\n"),
                (
                    "sleep",
                    "---\nkinds: coding\n---\n# Sleep tight\n\nLights out at ten.\n",
                ),
            ],
        );
        let note = message_note(dir, chat, 0, 0).expect("dropped rule");
        assert!(
            note.row.contains("no longer apply here: sleep"),
            "{}",
            note.row
        );
        mark_message_sent(chat, &note);
        // It is not said again on every later send: three more peeks after the row rode stay
        // quiet — three sends give one row.
        for _ in 0..3 {
            assert!(message_note(dir, chat, 0, 0).is_none());
        }

        // A real file delete says its own going-away once as well (seed_rules only ever writes;
        // the index must be dropped to see the removal).
        let rules = crate::layers::Layer::Everyone.root(dir).join("rules");
        std::fs::remove_file(rules.join("kind.md")).unwrap();
        crate::launch::clear_rule_index();
        let note = message_note(dir, chat, 0, 0).expect("deleted rule");
        assert!(
            note.row.contains("no longer apply here: kind"),
            "{}",
            note.row
        );
        assert!(
            !note.row.contains("sleep"),
            "already said once: {}",
            note.row
        );
        mark_message_sent(chat, &note);
        assert!(message_note(dir, chat, 0, 0).is_none());

        // A deleted rule that comes back rides as added again — and its next going-away is
        // worth saying afresh.
        std::fs::write(
            rules.join("sleep.md"),
            "# Sleep tight\n\nLights out at nine.\n",
        )
        .unwrap();
        crate::launch::clear_rule_index();
        let note = message_note(dir, chat, 0, 0).expect("re-added rule");
        assert!(
            note.row.contains("Rules added: Sleep tight"),
            "{}",
            note.row
        );
        mark_message_sent(chat, &note);
        std::fs::remove_file(rules.join("sleep.md")).unwrap();
        crate::launch::clear_rule_index();
        let note = message_note(dir, chat, 0, 0).expect("gone again after coming back");
        assert!(
            note.row.contains("no longer apply here: sleep"),
            "{}",
            note.row
        );
        mark_message_sent(chat, &note);

        // A new context generation sends marked rules and gone rows again.
        std::fs::write(rules.join("kind.md"), "# Be kind\n\nBrief always.\n").unwrap();
        crate::launch::clear_rule_index();
        let note = message_note(dir, chat, 7, 0).expect("after compaction");
        assert!(note.context.contains("Brief always."), "{note:?}");
        assert!(
            note.row.contains("no longer apply here: sleep"),
            "gone rows ride again after compaction: {}",
            note.row
        );
    }

    #[test]
    fn the_kind_of_a_chat_comes_from_its_door_then_its_folder() {
        use crate::launch::ChatKnowledge;
        use std::fs;
        let base = tempfile::tempdir().unwrap();
        // No folder: household.
        assert_eq!(
            Facts::of(&ChatKnowledge::default(), None).kind,
            ChatKind::Household
        );
        // A folder inside a git work tree (marked by `.git` in it or above it) is coding…
        let repo = base.path().join("wt/work");
        fs::create_dir_all(base.path().join(".git")).unwrap();
        fs::create_dir_all(&repo).unwrap();
        assert_eq!(
            Facts::of(&ChatKnowledge::default(), Some(&repo)).kind,
            ChatKind::Coding,
            "the walk looks at parents too"
        );
        // …unless the lookup says the chat is a house one: a channel or home chat pointed at a
        // git folder keeps its household rules (the folder stays for path triggers to read).
        let house = ChatKnowledge {
            household: true,
            cwd: Some(repo.to_string_lossy().into_owned()),
            ..ChatKnowledge::default()
        };
        assert_eq!(Facts::of(&house, None).kind, ChatKind::Household);
        // Running other chats comes on top and leaves the kind alone.
        let both = Facts::of(
            &ChatKnowledge {
                orchestrating: true,
                ..ChatKnowledge::default()
            },
            Some(&repo),
        );
        assert_eq!((both.kind, both.orchestrating), (ChatKind::Coding, true));
        // …and a plain folder away from the git mark is household.
        let plain_base = tempfile::tempdir().unwrap();
        let plain = plain_base.path().join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert_eq!(
            Facts::of(&ChatKnowledge::default(), Some(&plain)).kind,
            ChatKind::Household
        );
    }
}
