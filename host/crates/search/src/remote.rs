//! Chats that run on the household's other PCs, searched in this PC's copy of them.
//!
//! The copy (kept by the devices crate in tables of its own) holds every other PC's list of
//! chats, so their titles are always searchable, but the messages only of chats opened here
//! recently, so a text match covers what this PC has seen of them. Nothing goes over the line: a
//! search stays on this PC. The chats searched are the ones the sidebar shows by default: the
//! viewer's own and those shared with them (every chat when every profile is shown, none when the
//! profile has no household person). Titles match as they do here, text by the same rule as the
//! index (every word starts a word in the message).

use crate::rank::snippet;
use crate::search::{Who, KEEP_TEXT, KEEP_TITLES};
use crate::types::SearchHit;
use rusqlite::{params, Connection};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Copied messages holding the first word, newest first, read before they are checked fully.
const ROW_CANDIDATES: i64 = 1_000;

struct Chat {
    id: String,
    title: String,
    project: String,
    device: String,
    active_at: i64,
}

/// The best copied message of a chat: its id, words and time.
struct Text {
    row_id: i64,
    text: String,
    at: i64,
}

fn has_copy(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'mirror_chats')",
        [],
        |r| r.get(0),
    )
}

/// Title matches (most recently active first), then text matches (newest message first), one
/// hit per chat, each naming the PC the chat runs on.
pub(crate) fn hits(
    conn: &Connection,
    query: &str,
    words: &[String],
    archived: bool,
    project: Option<&str>,
    who: &Who,
) -> rusqlite::Result<Vec<SearchHit>> {
    let person = match who {
        Who::Everyone => None,
        Who::Profile {
            person: Some(p), ..
        } => Some(p.as_str()),
        Who::Profile { person: None, .. } => return Ok(Vec::new()),
    };
    if !has_copy(conn)? {
        return Ok(Vec::new());
    }
    let chats = chats(conn, person, archived, project)?;
    if chats.is_empty() {
        return Ok(Vec::new());
    }
    let texts = texts(conn, &chats, words)?;

    let needle = query.to_lowercase();
    let mut titled: Vec<&Chat> = chats
        .values()
        .filter(|c| c.title.to_lowercase().contains(&needle))
        .collect();
    titled.sort_by(|a, b| b.active_at.cmp(&a.active_at).then_with(|| a.id.cmp(&b.id)));
    titled.truncate(KEEP_TITLES);
    let listed: HashSet<&str> = titled.iter().map(|c| c.id.as_str()).collect();
    let mut by_text: Vec<(&Chat, &Text)> = texts
        .iter()
        .filter(|(id, _)| !listed.contains(id.as_str()))
        .filter_map(|(id, t)| chats.get(id).map(|c| (c, t)))
        .collect();
    by_text.sort_by(|a, b| b.1.at.cmp(&a.1.at).then_with(|| a.0.id.cmp(&b.0.id)));

    let hit = |c: &Chat, t: Option<&Text>| SearchHit {
        chat_id: c.id.clone(),
        title: c.title.clone(),
        project: c.project.clone(),
        message_id: t.map(|t| t.row_id.to_string()),
        snippet: t.map(|t| snippet(&t.text, words)).unwrap_or_default(),
        title_only: t.is_none(),
        device: Some(c.device.clone()),
    };
    let mut out: Vec<SearchHit> = titled.iter().map(|c| hit(c, texts.get(&c.id))).collect();
    out.extend(
        by_text
            .into_iter()
            .take(KEEP_TEXT)
            .map(|(c, t)| hit(c, Some(t))),
    );
    Ok(out)
}

/// The copied chats in scope: the person's (or everyone's), not side chats, archived only when
/// asked, and in the project filtered to when there is one.
fn chats(
    conn: &Connection,
    person: Option<&str>,
    archived: bool,
    project: Option<&str>,
) -> rusqlite::Result<HashMap<String, Chat>> {
    let mut st = conn.prepare(
        "SELECT m.chat_id, m.record, m.person_id, m.shared_with, COALESCE(d.name, '')
         FROM mirror_chats m LEFT JOIN devices d ON d.uid = m.device_uid",
    )?;
    let mut rows = st.query([])?;
    let mut out = HashMap::new();
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        if let Some(p) = person {
            let owner: Option<String> = r.get(2)?;
            let shared: String = r.get(3)?;
            let shared_with = serde_json::from_str::<Vec<String>>(&shared)
                .is_ok_and(|l| l.iter().any(|s| s == p));
            if owner.as_deref() != Some(p) && !shared_with {
                continue;
            }
        }
        let record: String = r.get(1)?;
        let Ok(Value::Object(rec)) = serde_json::from_str::<Value>(&record) else {
            continue;
        };
        let text = |k: &str| rec.get(k).and_then(Value::as_str).unwrap_or("");
        if !text("sideSourceId").is_empty() {
            continue;
        }
        if !archived && rec.get("archived").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        // A chat is shown under its board on the PC it runs on, else under its folder.
        if project.is_some_and(|p| text("boardId") != p && text("projectId") != p) {
            continue;
        }
        let board = text("boardName");
        let device: String = r.get(4)?;
        out.insert(
            id.clone(),
            Chat {
                id,
                title: text("title").to_owned(),
                project: if board.is_empty() {
                    text("projectName")
                } else {
                    board
                }
                .to_owned(),
                device: if device.is_empty() {
                    "another PC".to_owned()
                } else {
                    device
                },
                active_at: rec
                    .get("lastActivityAt")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            },
        );
    }
    Ok(out)
}

/// The newest copied message of each chat in scope whose text holds every word at a word start.
fn texts(
    conn: &Connection,
    chats: &HashMap<String, Chat>,
    words: &[String],
) -> rusqlite::Result<HashMap<String, Text>> {
    let mut out = HashMap::new();
    let Some(first) = words.first() else {
        return Ok(out);
    };
    // A cheap look for the first word in the stored row narrows the rows before each is read.
    let mut st = conn.prepare(
        "SELECT chat_id, row_id, ts, row FROM mirror_rows
         WHERE instr(lower(row), lower(?1)) > 0
         ORDER BY ts DESC, row_id DESC LIMIT ?2",
    )?;
    let mut rows = st.query(params![first, ROW_CANDIDATES])?;
    while let Some(r) = rows.next()? {
        let chat: String = r.get(0)?;
        if !chats.contains_key(&chat) || out.contains_key(&chat) {
            continue;
        }
        let raw: String = r.get(3)?;
        let Ok(row) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if !matches!(
            row.get("role").and_then(Value::as_str),
            Some("user" | "assistant")
        ) {
            continue;
        }
        let text = row.get("text").and_then(Value::as_str).unwrap_or("");
        if text.is_empty() || !every_word_starts_a_word(text, words) {
            continue;
        }
        out.insert(
            chat,
            Text {
                row_id: r.get(1)?,
                text: text.to_owned(),
                at: r.get(2)?,
            },
        );
    }
    Ok(out)
}

/// Each word, ignoring case, begins a word of `text` (the start, or after a character that is not
/// a letter or digit): "ming" finds "Ming" and "ming-dynasty" but not "timing".
fn every_word_starts_a_word(text: &str, words: &[String]) -> bool {
    let lower = text.to_lowercase();
    words.iter().all(|w| {
        let w = w.to_lowercase();
        lower.match_indices(w.as_str()).any(|(i, _)| {
            lower[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_must_start_a_word() {
        let w = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        for (text, query, want) in [
            ("Ming came by", "ming", true),
            ("the ming-dynasty vase", "ming", true),
            ("the timing was off", "ming", false),
            ("fix the login form", "log fo", true),
            ("fix the login", "log form", false),
            ("(Ming)", "ming", true),
        ] {
            assert_eq!(
                every_word_starts_a_word(text, &w(query)),
                want,
                "{text:?} / {query:?}"
            );
        }
    }
}
