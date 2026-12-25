//! Who started a chat's work: a person, or Helm by itself.
//!
//! Claude's allowance is shared out by this (see [`helm_core::plan_limits`]): work a person
//! started may use nearly all of it, work that started by itself keeps pace with the clock.
//!
//! - One value per chat, `chats.started_by`: `person`, or nothing for work that started by itself.
//! - A person writing in a chat makes it theirs ([`wrote`]).
//! - A chat made by a chat takes the value of its maker, and so does the chat that carries on
//!   after a roll over, and a fork ([`inherit`]).
//! - A repeating schedule belongs to nobody. One that fires once belongs to whoever set it up.
//! - `chats.week_pct` is the share of the week the person allowed this piece of work when it is
//!   not the usual one. It travels the same way, and [`allow_week`] sets it for the whole piece of
//!   work: every chat that led to this one and every chat they made.

use crate::types::SubmissionOrigin;
use helm_core::plan_limits::Who;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

const PERSON: &str = "person";

/// The chats a piece of work can be spread over; a longer chain is a mistake in the data.
const MAX_CHATS: usize = 500;

pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let has: bool = tx.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('chats') WHERE name = 'started_by'",
        [],
        |r| r.get::<_, i64>(0).map(|n| n > 0),
    )?;
    if has {
        return Ok(());
    }
    tx.execute_batch(
        "ALTER TABLE chats ADD COLUMN started_by TEXT;
         ALTER TABLE chats ADD COLUMN week_pct INTEGER;",
    )?;
    // The chats already here: a person's where a person wrote, then whatever those led to.
    tx.execute(
        "UPDATE chats SET started_by = ?1 WHERE id IN (
             SELECT s.chat_id FROM submissions s JOIN submission_meta m ON m.submission_id = s.id
             WHERE m.origin IN ('user', 'typed', 'action', 'notification', 'answer', 'remote',
                                'page', 'telegram', 'voice', 'speaker'))",
        [PERSON],
    )?;
    for _ in 0..MAX_CHATS {
        let more = tx.execute(
            "UPDATE chats SET started_by = ?1 WHERE started_by IS NULL AND id IN (
                 SELECT c.id FROM chats c JOIN chats m ON m.id = c.created_by_chat
                 WHERE m.started_by = ?1
                 UNION
                 SELECT x.chat_id FROM chat_succession x JOIN chats p ON p.id = x.predecessor_id
                 WHERE p.started_by = ?1)",
            [PERSON],
        )?;
        if more == 0 {
            break;
        }
    }
    Ok(())
}

/// Whether a person stands behind a message of this origin.
fn is_person(origin: SubmissionOrigin) -> bool {
    origin.is_users_own()
        || matches!(
            origin,
            SubmissionOrigin::Telegram | SubmissionOrigin::Voice | SubmissionOrigin::Speaker
        )
}

/// A message goes into the chat: a person's makes the chat theirs.
pub(crate) fn wrote(
    tx: &Connection,
    chat_id: &str,
    origin: SubmissionOrigin,
) -> rusqlite::Result<()> {
    if is_person(origin) {
        mark_person(tx, chat_id)?;
    }
    Ok(())
}

/// This chat's work is a person's.
pub fn mark_person(tx: &Connection, chat_id: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE chats SET started_by = ?2 WHERE id = ?1 AND started_by IS NOT ?2",
        params![chat_id, PERSON],
    )?;
    Ok(())
}

/// `to` carries on, or was made by, the work of `from`.
pub fn inherit(tx: &Connection, from: &str, to: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE chats SET
             started_by = COALESCE((SELECT started_by FROM chats WHERE id = ?1), started_by),
             week_pct = COALESCE((SELECT week_pct FROM chats WHERE id = ?1), week_pct)
         WHERE id = ?2",
        params![from, to],
    )?;
    Ok(())
}

/// How the plan's rules see the next turn of this chat, opened by a message of `origin` (none for
/// a turn Helm would open itself).
pub fn who(
    tx: &Connection,
    chat_id: &str,
    origin: Option<SubmissionOrigin>,
) -> rusqlite::Result<Who> {
    // A page's sends can repeat by themselves, so they count as the person's work, not as a
    // person waiting for an answer.
    if origin.is_some_and(|o| is_person(o) && o != SubmissionOrigin::Page) {
        return Ok(Who::Person);
    }
    let row: Option<(Option<String>, Option<i64>)> = tx
        .query_row(
            "SELECT started_by, week_pct FROM chats WHERE id = ?1",
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        Some((Some(by), pct)) if by == PERSON => Who::TheirWork {
            week_pct: pct.and_then(|p| u64::try_from(p).ok()),
        },
        _ => Who::Itself,
    })
}

/// Let the piece of work this chat belongs to use `pct` of the week (the usual share with
/// `None`). Answers how many chats that is. Allowing it is a person's word, so the work is
/// theirs from here on.
pub fn allow_week(tx: &Connection, chat_id: &str, pct: Option<u64>) -> rusqlite::Result<usize> {
    let mut work = vec![chat_id.to_owned()];
    let mut at = 0;
    while at < work.len() && work.len() < MAX_CHATS {
        let mut st = tx.prepare_cached(
            "SELECT created_by_chat FROM chats WHERE id = ?1 AND created_by_chat IS NOT NULL
             UNION SELECT id FROM chats WHERE created_by_chat = ?1
             UNION SELECT predecessor_id FROM chat_succession WHERE chat_id = ?1
             UNION SELECT chat_id FROM chat_succession WHERE predecessor_id = ?1",
        )?;
        let near = st
            .query_map([&work[at]], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in near {
            if !work.contains(&id) {
                work.push(id);
            }
        }
        at += 1;
    }
    let pct = pct.and_then(|p| i64::try_from(p).ok());
    let mut n = 0;
    for id in &work {
        n += tx.execute(
            "UPDATE chats SET week_pct = ?2, started_by = ?3 WHERE id = ?1",
            params![id, pct, PERSON],
        )?;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::tests::temp_db;
    use crate::store;

    #[test]
    fn who_started_it_travels_with_the_work() {
        let (_d, db) = temp_db();
        db.write(|tx| {
            let mk = || store::create_chat(tx, "C:/w/proj", None, None, 1);
            let who = |id: &str, o| who(tx, id, o);
            let (lead, sub, next, own, once) = (mk()?, mk()?, mk()?, mk()?, mk()?);
            assert_eq!(who(&lead, None)?, Who::Itself, "nobody wrote yet");
            for quiet in [
                SubmissionOrigin::App,
                SubmissionOrigin::Schedule,
                SubmissionOrigin::OtherChat,
            ] {
                wrote(tx, &lead, quiet)?;
            }
            assert_eq!(who(&lead, Some(SubmissionOrigin::Schedule))?, Who::Itself);
            wrote(tx, &lead, SubmissionOrigin::Telegram)?;
            let theirs = Who::TheirWork { week_pct: None };
            assert_eq!(who(&lead, Some(SubmissionOrigin::OtherChat))?, theirs);
            assert_eq!(who(&lead, Some(SubmissionOrigin::Page))?, theirs);
            assert_eq!(who(&lead, Some(SubmissionOrigin::Typed))?, Who::Person);

            crate::mute::set_created_by(tx, &sub, &lead)?;
            inherit(tx, &lead, &sub)?;
            crate::mute::inherit(tx, &sub, &next, 2)?;
            tx.execute(
                "INSERT INTO chat_succession(chat_id, predecessor_id) VALUES (?1, ?2)",
                [&next, &sub],
            )?;
            assert_eq!(who(&next, None)?, theirs, "through a sub-chat and a roll over");

            // A yes given in the last chat holds for the whole piece of work, and only for it.
            assert_eq!(allow_week(tx, &next, Some(95))?, 3);
            let more = Who::TheirWork { week_pct: Some(95) };
            assert_eq!((who(&lead, None)?, who(&next, None)?), (more, more));
            assert_eq!(who(&own, None)?, Who::Itself);
            inherit(tx, &lead, &once)?;
            assert_eq!(who(&once, None)?, more);
            assert_eq!(allow_week(tx, &lead, None)?, 3);
            assert_eq!(who(&sub, None)?, theirs);

            // Chats from before the value was kept are filled in the same way.
            tx.execute_batch(
                "ALTER TABLE chats DROP COLUMN started_by; ALTER TABLE chats DROP COLUMN week_pct;",
            )?;
            tx.execute(
                "INSERT INTO submissions(id, chat_id, text, mode, state, created_at)
                 VALUES ('s', ?1, 'x', 'prompt', 'complete', 1)",
                [&lead],
            )?;
            tx.execute(
                "INSERT INTO submission_meta(submission_id, origin) VALUES ('s', 'user')",
                [],
            )?;
            init(tx)?;
            for id in [&lead, &sub, &next] {
                assert_eq!(who(id, None)?, theirs);
            }
            assert_eq!(who(&own, None)?, Who::Itself);
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    }
}
