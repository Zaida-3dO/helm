//! How big new chats start, and which part of the start grew.
//!
//! The launch of a new chat measures the parts Helm knows, in characters ([`Parts::measure`]): the
//! texts it is putting together anyway, and the size on disk of the notes Claude Code reads by
//! itself (their contents are never read here). The chat's first reply brings the real size of the
//! request it answered ([`first_reply`]), and the two are kept as one row per new chat for
//! [`KEEP_DAYS`]. A part's tokens are therefore an estimate; the total is what the model reported,
//! less the first message.
//!
//! [`report`] compares the last days with the two weeks before them, per kind of model. When a kind
//! has grown by a tenth, the same sentence is shown once as a notice and stays on the usage page.

use crate::runtime::Shared;
use crate::types::{SkillInfo, StartPart, StartSize};
use helm_ipc::AppEvent;
use helm_workers::contrib::LaunchExtras;
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DAY_MS: i64 = 86_400_000;
const KEEP_DAYS: i64 = 90;
/// "Now" is this many days, and "before" the [`BEFORE_DAYS`] that end where it begins.
const RECENT_DAYS: i64 = 3;
const BEFORE_DAYS: i64 = 14;
/// Fewer chats than this on either side say nothing about a change.
const MIN_CHATS: usize = 3;
/// Growth that is worth a word, and under which an earlier warning is over, in percent.
const GREW_PCT: i64 = 10;
const SETTLED_PCT: i64 = 5;
/// Characters per token of a chat's opening request, as measured on whole requests.
const CHARS_PER_TOKEN: i64 = 3;

/// The parts of a new chat's first request, in characters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Parts {
    rules: usize,
    skills: usize,
    tools: usize,
    memories: usize,
    project_notes: usize,
    helm: usize,
    /// The first message: kept so the start can be told without it, and never shown as a part.
    message: usize,
}

impl Parts {
    /// The measured parts by the name a person reads.
    fn named(&self) -> [(&'static str, usize); 6] {
        [
            ("Rules", self.rules),
            ("Skills", self.skills),
            ("Tools", self.tools),
            ("Memories", self.memories),
            ("Project notes", self.project_notes),
            ("Helm's instructions", self.helm),
        ]
    }

    /// What this launch carries. `prompt` is the whole text Helm appends to the system prompt and
    /// `tools` the host tools as the launch file lists them.
    pub(crate) fn measure(
        cwd: &str,
        local: bool,
        extras: &LaunchExtras,
        prompt: Option<&str>,
        tools: Option<&Value>,
        home: Option<&Path>,
    ) -> Self {
        let section = |id: &str| -> usize {
            let sizes = extras.section_chars.iter();
            sizes.filter(|(i, _)| *i == id).map(|(_, n)| n).sum()
        };
        let (rules, knowledge) = (section("rules"), section("knowledge"));
        let cwd = Path::new(cwd);
        Self {
            rules,
            skills: 0,
            tools: tools.map_or(0, |t| tool_chars(t, local)),
            memories: knowledge + home.map_or(0, |h| file_size(&memory_index(h, cwd))),
            project_notes: note_files(cwd, home).iter().map(|f| file_size(f)).sum(),
            helm: prompt
                .map_or(0, |p| p.chars().count())
                .saturating_sub(rules + knowledge),
            message: 0,
        }
    }
}

/// What the tool list costs: a local model gets the core tools whole, Claude Code gives Claude
/// their names and hands out the rest when asked.
fn tool_chars(tools: &Value, local: bool) -> usize {
    let on = |t: &Value, key: &str| t.get(key).and_then(Value::as_bool);
    let listed = tools.as_array().into_iter().flatten().filter(|t| {
        t.get("aliasOf").is_none_or(Value::is_null)
            && on(t, "hidden") != Some(true)
            && (!local || on(t, "core") != Some(false))
    });
    let text = |t: &Value, key: &str| t[key].as_str().map_or(0, |s| s.chars().count());
    listed
        .map(|t| {
            let name = "mcp__helm__".len() + text(t, "name") + 1;
            if local {
                name + text(t, "description") + t["inputSchema"].to_string().chars().count()
            } else {
                name
            }
        })
        .sum()
}

fn file_size(path: &Path) -> usize {
    std::fs::metadata(path).map_or(0, |m| m.len() as usize)
}

/// The `CLAUDE.md` files Claude Code loads for a chat in `cwd`: the person's own, and those of the
/// folder and every folder above it.
fn note_files(cwd: &Path, home: Option<&Path>) -> BTreeSet<PathBuf> {
    let mut files: BTreeSet<PathBuf> = cwd
        .ancestors()
        .flat_map(|d| ["CLAUDE.md", "CLAUDE.local.md", ".claude/CLAUDE.md"].map(|f| d.join(f)))
        .collect();
    files.extend(home.map(|h| h.join(".claude/CLAUDE.md")));
    files
}

/// The index of the memories Claude Code keeps for a folder.
fn memory_index(home: &Path, cwd: &Path) -> PathBuf {
    let folder = cwd
        .to_string_lossy()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    home.join(".claude/projects")
        .join(folder)
        .join("memory/MEMORY.md")
}

/// What the launches of new chats measured, until each chat's first reply takes it.
#[derive(Default)]
pub struct LaunchParts(Mutex<HashMap<String, Parts>>);

impl LaunchParts {
    pub(crate) fn note(&self, chat_id: &str, parts: Parts) {
        let mut all = self.0.lock().unwrap_or_else(|p| p.into_inner());
        all.insert(chat_id.to_owned(), parts);
    }

    /// Taken once: every later reply of the chat finds nothing.
    pub(crate) fn take(&self, chat_id: &str) -> Option<Parts> {
        let mut all = self.0.lock().unwrap_or_else(|p| p.into_inner());
        all.remove(chat_id)
    }
}

/// The skills list as Claude Code gives it to the model: a name and what it is for, a line each.
pub(crate) fn skills_chars(skills: &[SkillInfo]) -> usize {
    skills
        .iter()
        .map(|s| s.name.chars().count() + s.description.chars().count() + "- : \n".len())
        .sum()
}

/// A reply arrived: when it is a new chat's first, keep how big the chat started and say so once
/// if its kind of chat has grown. `skills` answers the length of the skills list Claude Code
/// reported.
pub(crate) fn first_reply(sh: &Shared, chat_id: &str, msg: &Value, skills: impl Fn() -> usize) {
    let Some(usage) = msg.get("usage").and_then(crate::turn_usage::parse) else {
        return;
    };
    let tokens = usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
    let Some(mut parts) = (tokens > 0)
        .then(|| sh.spawner.launch_parts(chat_id))
        .flatten()
    else {
        return;
    };
    parts.skills = skills();
    let model = msg["model"].as_str().unwrap_or_default();
    let now = helm_core::now_ms();
    let told = sh.db.write(|tx| {
        let Some(kind) = record(tx, chat_id, model, tokens, parts, now)? else {
            return Ok(None);
        };
        warn_once(tx, &kind, now)
    });
    match told {
        Ok(Some(text)) => sh
            .events
            .emit(AppEvent::new("runtime_notice").with("text", text)),
        Ok(None) => {}
        Err(e) => log::warn!("chat {chat_id}: its starting size was not kept: {e}"),
    }
}

pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_start_sizes (
             chat_id  TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE,
             at       INTEGER NOT NULL,
             kind     TEXT NOT NULL,
             tokens   INTEGER NOT NULL,
             parts    TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS chat_start_warned (
             kind    TEXT PRIMARY KEY,
             tokens  INTEGER NOT NULL
         );",
    )
}

/// Keep one new chat's start; its kind, when it says something about a usual start. A chat that
/// began with another chat's words, or with files, does not.
fn record(
    tx: &Transaction<'_>,
    chat_id: &str,
    model: &str,
    tokens: i64,
    mut parts: Parts,
    now: i64,
) -> rusqlite::Result<Option<String>> {
    let row: Option<(String, i64)> = tx
        .query_row(
            "SELECT COALESCE(c.provider, ''), LENGTH(m.text)
             FROM chats c JOIN messages m ON m.chat_id = c.id AND m.role = 'user' AND m.active = 1
             WHERE c.id = ?1 AND c.side_source_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM chat_forks f WHERE f.chat_id = c.id)
               AND json_extract(m.details, '$.images') IS NULL
               AND json_extract(m.details, '$.refs') IS NULL
             ORDER BY m.timestamp, m.id LIMIT 1",
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((provider, message)) = row else {
        return Ok(None);
    };
    parts.message = usize::try_from(message).unwrap_or(0);
    let kind = kind_of(model, &provider);
    tx.execute(
        "DELETE FROM chat_start_sizes WHERE at < ?1",
        [now - KEEP_DAYS * DAY_MS],
    )?;
    let json = serde_json::to_string(&parts).unwrap_or_default();
    tx.execute(
        "INSERT OR IGNORE INTO chat_start_sizes(chat_id, at, kind, tokens, parts)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![chat_id, now, kind, tokens, json],
    )?;
    Ok(Some(kind))
}

/// The kind of model a start is compared within: `Opus` for `claude-opus-5-5`.
fn kind_of(model: &str, provider: &str) -> String {
    if provider == crate::local::PAID_PROVIDER {
        return "Pay as you go".into();
    }
    if crate::local::not_claude(provider) {
        return "Local".into();
    }
    let family = model
        .split('-')
        .find(|w| *w != "claude" && w.chars().all(|c| c.is_ascii_alphabetic()) && !w.is_empty())
        .unwrap_or("claude");
    let (first, rest) = family.split_at(1);
    first.to_ascii_uppercase() + rest
}

/// One chat's start: its tokens without the first message, and each part's.
struct Start {
    tokens: i64,
    parts: Vec<i64>,
}

impl Start {
    fn new(total: i64, parts: &Parts) -> Self {
        let about = |chars: usize| chars as i64 / CHARS_PER_TOKEN;
        let tokens = (total - about(parts.message)).max(0);
        let parts: Vec<i64> = parts.named().iter().map(|(_, n)| about(*n)).collect();
        let sum: i64 = parts.iter().sum();
        Self {
            tokens,
            // Never more than the whole.
            parts: parts
                .iter()
                .map(|n| if sum > tokens { n * tokens / sum } else { *n })
                .collect(),
        }
    }
}

fn median(mut values: Vec<i64>) -> i64 {
    values.sort_unstable();
    match values.len() {
        0 => 0,
        n if n % 2 == 1 => values[n / 2],
        n => (values[n / 2 - 1] + values[n / 2]) / 2,
    }
}

/// The typical start of some chats: the median total, and the parts with what is left of it.
fn typical(chats: &[Start]) -> (i64, Vec<(&'static str, i64)>) {
    let total = median(chats.iter().map(|c| c.tokens).collect());
    let mut parts: Vec<(&'static str, i64)> = Parts::default()
        .named()
        .iter()
        .enumerate()
        .map(|(i, (name, _))| (*name, median(chats.iter().map(|c| c.parts[i]).collect())))
        .collect();
    let known: i64 = parts.iter().map(|(_, n)| n).sum();
    parts.push(("Claude Code itself", (total - known).max(0)));
    (total, parts)
}

/// How big new chats start, per kind of model, the most used kind first.
pub fn report(tx: &Transaction<'_>, now: i64) -> rusqlite::Result<Vec<StartSize>> {
    let recent_from = now - RECENT_DAYS * DAY_MS;
    let mut kinds: BTreeMap<String, (Vec<Start>, Vec<Start>)> = BTreeMap::new();
    let mut st =
        tx.prepare("SELECT kind, at, tokens, parts FROM chat_start_sizes WHERE at >= ?1")?;
    let rows = st.query_map([recent_from - BEFORE_DAYS * DAY_MS], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    for row in rows {
        let (kind, at, tokens, parts) = row?;
        let start = Start::new(tokens, &serde_json::from_str(&parts).unwrap_or_default());
        let (recent, before) = kinds.entry(kind).or_default();
        if at >= recent_from {
            recent.push(start);
        } else {
            before.push(start);
        }
    }
    let mut out: Vec<StartSize> = kinds
        .into_iter()
        .map(|(kind, (mut recent, mut before))| {
            let compared = recent.len() >= MIN_CHATS && before.len() >= MIN_CHATS;
            if !compared {
                recent.append(&mut before);
            }
            size_of(kind, &recent, compared.then_some(before.as_slice()))
        })
        .collect();
    out.sort_by_key(|s| std::cmp::Reverse(s.chats));
    Ok(out)
}

fn size_of(kind: String, chats: &[Start], before: Option<&[Start]>) -> StartSize {
    let (tokens, parts) = typical(chats);
    let old = before.map(typical);
    let parts: Vec<StartPart> = parts
        .into_iter()
        .enumerate()
        .map(|(i, (name, tokens))| StartPart {
            name: name.to_owned(),
            tokens,
            before: old.as_ref().map(|(_, p)| p[i].1),
        })
        .collect();
    let before = old.map(|(total, _)| total).filter(|n| *n > 0);
    let change_pct = before.map(|b| (tokens - b) * 100 / b);
    let warning = change_pct.filter(|pct| *pct >= GREW_PCT).and_then(|pct| {
        let grew = |p: &StartPart| p.tokens - p.before.unwrap_or(0);
        let most = parts.iter().max_by_key(|p| grew(p))?;
        Some(format!(
            "New {kind} chats start {pct}% larger than in the two weeks before, at {}k tokens. {} grew most, by about {:.1}k.",
            tokens / 1000,
            most.name,
            grew(most) as f64 / 1000.0,
        ))
    });
    StartSize {
        kind,
        tokens,
        chats: chats.len() as i64,
        change_pct,
        parts,
        warning,
    }
}

/// The warning for `kind` when it is news: not said yet, or grown by as much again since. Once the
/// growth is over, the next one is news.
fn warn_once(tx: &Transaction<'_>, kind: &str, now: i64) -> rusqlite::Result<Option<String>> {
    let Some(size) = report(tx, now)?.into_iter().find(|s| s.kind == kind) else {
        return Ok(None);
    };
    if size.change_pct.is_some_and(|pct| pct < SETTLED_PCT) {
        tx.execute("DELETE FROM chat_start_warned WHERE kind = ?1", [kind])?;
    }
    let told: Option<i64> = tx
        .query_row(
            "SELECT tokens FROM chat_start_warned WHERE kind = ?1",
            [kind],
            |r| r.get(0),
        )
        .optional()?;
    let news = told.is_none_or(|t| size.tokens * 100 >= t * (100 + GREW_PCT));
    let Some(text) = size.warning.filter(|_| news) else {
        return Ok(None);
    };
    tx.execute(
        "INSERT OR REPLACE INTO chat_start_warned(kind, tokens) VALUES (?1, ?2)",
        params![kind, size.tokens],
    )?;
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The parts of a launch: Helm's own texts by section, the tool list as the model gets it, and
    /// the notes on disk by their size.
    #[test]
    fn a_launch_is_measured_by_part() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cwd = home.join("work/app");
        let write = |path: PathBuf, n: usize| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x".repeat(n)).unwrap();
        };
        write(home.join(".claude/CLAUDE.md"), 100);
        write(home.join("work/CLAUDE.md"), 20);
        write(cwd.join("CLAUDE.md"), 3);
        write(memory_index(&home, &cwd), 40);
        // The machine's own notes above the temporary folder, where it has any.
        let above: usize = note_files(dir.path(), None)
            .iter()
            .map(|f| file_size(f))
            .sum();
        let extras = LaunchExtras {
            section_chars: vec![("rules", 50), ("knowledge", 5), ("links", 10)],
            ..Default::default()
        };
        let tools = json!([
            {"name": "app_one", "description": "Does it.", "inputSchema": {}},
            {"name": "app_far", "description": "Far.", "inputSchema": {}, "core": false},
            {"name": "app_hid", "hidden": true},
            {"name": "app_old", "aliasOf": {"tool": "app_one", "action": "x"}},
        ]);
        let (cwd, prompt) = (cwd.to_string_lossy(), "p".repeat(80));
        let of = |local: bool| {
            Parts::measure(
                &cwd,
                local,
                &extras,
                Some(&prompt),
                Some(&tools),
                Some(&home),
            )
        };
        assert_eq!(
            of(false),
            Parts {
                rules: 50,
                skills: 0,
                tools: 2 * "mcp__helm__app_one\n".len(),
                memories: 45,
                project_notes: above + 123,
                helm: 25,
                message: 0,
            }
        );
        // A local model is handed the core tools whole.
        assert_eq!(
            of(true).tools,
            "mcp__helm__app_one\n".len() + "Does it.".len() + 2
        );
    }

    #[test]
    fn kinds_come_from_the_model_that_answered() {
        for (model, provider, want) in [
            ("claude-opus-5-5", "", "Opus"),
            ("claude-3-7-sonnet-20250219", "", "Sonnet"),
            ("", "", "Claude"),
            ("qwen3:8b", "ollama", "Local"),
            ("z-ai/glm-5", "openrouter", "Pay as you go"),
        ] {
            assert_eq!(kind_of(model, provider), want, "{model}");
        }
    }

    /// A tenth more than the two weeks before is said once, with the part that grew; again only
    /// when it grows by as much again, or after it had settled. Too few chats say nothing.
    #[test]
    fn growth_is_told_once_and_names_the_part_that_grew() {
        let (_d, db) = crate::schema::tests::temp_db();
        db.write(|tx| {
            tx.execute(
                "INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 0)",
                [],
            )?;
            let now = 100 * DAY_MS;
            let mut n = 0;
            // One new chat `days` ago whose rules hold `rules` characters, as its first reply
            // records it.
            let mut chat = |days: i64, tokens: i64, rules: usize, details: &str| {
                n += 1;
                let id = format!("c{n}");
                tx.execute(
                    "INSERT INTO chats(id, project_id, title, created_at, updated_at)
                     VALUES (?1, 'p', 'T', 1, 1)",
                    [&id],
                )?;
                tx.execute(
                    "INSERT INTO messages(chat_id, source_key, role, text, timestamp, details)
                     VALUES (?1, 'u', 'user', ?2, 1, ?3)",
                    params![id, "m".repeat(3000), details],
                )?;
                let parts = Parts {
                    rules,
                    ..Default::default()
                };
                let at = now - days * DAY_MS;
                record(tx, &id, "claude-opus-5-5", tokens, parts, at)
            };
            // Gone at the next record: older than what is kept.
            chat(95, 1, 0, "{}")?;
            for days in [4, 9, 16] {
                chat(days, 31_000, 9_000, "{}")?;
            }
            chat(1, 36_000, 21_000, "{}")?;
            chat(1, 90_000, 0, r#"{"images":[1]}"#)?;
            let one = &report(tx, now)?[0];
            assert_eq!((one.chats, one.change_pct), (4, None), "too few to compare");
            assert_eq!(warn_once(tx, "Opus", now)?, None);

            chat(0, 36_000, 21_000, "{}")?;
            chat(2, 36_000, 21_000, "{}")?;
            let size = report(tx, now)?.remove(0);
            assert_eq!((size.tokens, size.change_pct), (35_000, Some(16)));
            assert_eq!(size.parts[0].name, "Rules");
            assert_eq!(
                (size.parts[0].tokens, size.parts[0].before),
                (7_000, Some(3_000))
            );
            assert_eq!(
                size.parts.iter().map(|p| p.tokens).sum::<i64>(),
                size.tokens
            );
            let text = warn_once(tx, "Opus", now)?.expect("news");
            assert_eq!(Some(&text), size.warning.as_ref());
            assert!(text.contains("16% larger") && text.contains("Rules grew most, by about 4.0k"));
            assert_eq!(warn_once(tx, "Opus", now)?, None, "said already");

            for _ in 0..4 {
                chat(0, 41_000, 21_000, "{}")?;
            }
            assert!(warn_once(tx, "Opus", now)?.is_some(), "as much again");
            for _ in 0..12 {
                chat(0, 31_000, 9_000, "{}")?;
            }
            assert_eq!(warn_once(tx, "Opus", now)?, None);
            let left: i64 =
                tx.query_row("SELECT COUNT(*) FROM chat_start_warned", [], |r| r.get(0))?;
            assert_eq!(left, 0, "over: the next growth is news");
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    }
}
