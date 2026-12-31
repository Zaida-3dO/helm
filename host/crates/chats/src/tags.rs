//! Tags on a chat: short labels a person or a chat sets. One has a meaning of its own,
//! [`LONG_LIVED`]: tidying up never archives such a chat, neither Helm's own sweep of finished
//! chats nor another chat's archive call, and a list asked for to tidy up leaves it out. A person
//! archiving by hand is not tidying up, and is not stopped.

use rusqlite::{params, Transaction};

/// The tag of a chat that stays until a person says otherwise.
pub const LONG_LIVED: &str = "long-lived";
pub const MAX_TAGS: usize = 8;
pub const MAX_TAG_CHARS: usize = 32;

pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_tags (
             chat_id  TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
             tag      TEXT NOT NULL,
             PRIMARY KEY (chat_id, tag)
         );",
    )
}

/// The tags as stored: lowercase, words joined with hyphens ("Long lived" is `long-lived`),
/// each once, in the order given. `Err` says which limit they break.
pub fn normalize<S: AsRef<str>>(tags: &[S]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        let t = t
            .as_ref()
            .split(|c: char| c.is_whitespace() || c == '_' || c == '-')
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join("-")
            .to_lowercase();
        if t.is_empty() || out.contains(&t) {
            continue;
        }
        if t.chars().count() > MAX_TAG_CHARS || t.chars().any(char::is_control) {
            return Err(format!("A tag is at most {MAX_TAG_CHARS} characters."));
        }
        out.push(t);
    }
    if out.len() > MAX_TAGS {
        return Err(format!("A chat takes at most {MAX_TAGS} tags."));
    }
    Ok(out)
}

/// Replace the chat's tags with `tags`, already [`normalize`]d.
pub fn set(tx: &Transaction<'_>, chat_id: &str, tags: &[String]) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM chat_tags WHERE chat_id = ?1", [chat_id])?;
    for tag in tags {
        tx.execute(
            "INSERT INTO chat_tags(chat_id, tag) VALUES (?1, ?2)",
            params![chat_id, tag],
        )?;
    }
    Ok(())
}

pub fn of(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<Vec<String>> {
    tx.prepare_cached("SELECT tag FROM chat_tags WHERE chat_id = ?1 ORDER BY rowid")?
        .query_map([chat_id], |r| r.get(0))?
        .collect()
}
