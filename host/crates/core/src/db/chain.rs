//! Where a chat's cards show.
//!
//! A chat started by another chat works for it: the person talks to the one at the top and does
//! not visit the ones below. So an approval, question or plan raised by a chat with a parent shows
//! in the top chat of its chain. Nothing about this is stored: it is read from the parent links
//! each time, so it holds after a restart and follows a chat that rolls over or is moved.
//!
//! The walk goes up while the parent can be shown: a parent that rolled over stands for its newest
//! session, and the walk ends below one that is archived, gone, a side chat, on another PC or
//! another person's. A chat with no such parent keeps its own cards.

use super::Database;
use rusqlite::{OptionalExtension, Transaction};

/// Far past the five levels chats nest and any real number of roll overs; it only ends a loop.
const MAX_STEPS: usize = 200;

struct Link {
    id: String,
    archived: bool,
    side: bool,
    profile: String,
    next: Option<String>,
}

fn link(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<Link>> {
    tx.prepare_cached(
        "SELECT id, archived, side_source_id IS NOT NULL, COALESCE(profile_id, ''), next_session_id
         FROM chats WHERE id = ?1",
    )?
    .query_row([id], |r| {
        Ok(Link {
            id: r.get(0)?,
            archived: r.get(1)?,
            side: r.get(2)?,
            profile: r.get(3)?,
            next: r.get(4)?,
        })
    })
    .optional()
}

fn parent_of(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<String>> {
    Ok(tx
        .prepare_cached("SELECT parent_chat_id FROM chats WHERE id = ?1")?
        .query_row([id], |r| r.get(0))
        .optional()?
        .flatten())
}

/// The chat that shows `chat_id`'s cards: the top of its chain, or itself.
pub fn shown_in(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<String> {
    let mut at = chat_id.to_owned();
    let Some(asker) = link(tx, chat_id)? else {
        return Ok(at);
    };
    let mut steps = 0;
    while let Some(parent) = parent_of(tx, &at)? {
        let mut up = link(tx, &parent)?;
        while let Some(next) = up
            .as_ref()
            .filter(|l| l.archived)
            .and_then(|l| l.next.clone())
        {
            steps += 1;
            if steps > MAX_STEPS {
                return Ok(chat_id.to_owned());
            }
            up = link(tx, &next)?;
        }
        let Some(up) = up.filter(|l| !l.archived && !l.side && l.profile == asker.profile) else {
            break;
        };
        steps += 1;
        // A loop in the links: no top to show it in.
        if steps > MAX_STEPS || up.id == chat_id {
            return Ok(chat_id.to_owned());
        }
        at = up.id;
    }
    Ok(at)
}

/// Where the person sees a card `chat_id` raises, for the note its agent gets: "in this chat", or
/// the chat they are talking to, by its title.
pub fn card_place(db: &Database, chat_id: &str) -> String {
    let top = db.snapshot(|tx| {
        let top = shown_in(tx, chat_id)?;
        if top == chat_id {
            return Ok(None);
        }
        tx.query_row("SELECT title FROM chats WHERE id = ?1", [&top], |r| {
            r.get::<_, Option<String>>(0)
        })
        .map(|t| Some(t.unwrap_or_default()))
    });
    match top {
        Ok::<_, rusqlite::Error>(Some(title)) => {
            let title: String = title.split_whitespace().collect::<Vec<_>>().join(" ");
            let title = if title.is_empty() { "Untitled" } else { &title };
            format!("in \"{title}\", the chat they are talking to, which this chat works under (so do not pass it on yourself)")
        }
        _ => "in this chat".to_owned(),
    }
}
