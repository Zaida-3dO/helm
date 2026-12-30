//! Who started a chat's work: a person, or Helm by itself.
//!
//! Claude's allowance is shared out by this (see [`helm_core::plan_limits`]): work a person
//! started may use nearly all of it, work that started by itself keeps pace with the clock.
//!
//! - One value per chat, `chats.started_by`: `person`, or nothing for work that started by itself.
//! - A person writing in a chat makes it theirs ([`wrote`]).
//! - A chat made by a chat takes the value of its maker ([`made_by`]), and so do the chat that
//!   carries on after a roll over and a fork ([`inherit`]).
//! - A repeating schedule belongs to nobody. A turn it opens counts as work that started by itself
//!   whatever chat it lands in, and so does a chat made in that turn (`submission_meta.repeats`).
//!   A schedule that fires once belongs to whoever set it up.
//! - `chats.week_pct` is the share of the week a person allowed this piece of work when it is not
//!   the usual one, and `chats.week_until` the reset of the week they allowed it for: the next week
//!   starts at the usual share again. It travels the same way, and [`allow_week`] sets it for the
//!   whole piece of work: every chat that led to this one and every chat they made.

use crate::types::SubmissionOrigin;
use helm_core::plan_limits::{self, Who, Window};
use helm_hosttools::{SettingsExtension, StagedPart};
use helm_ipc::AppEvent;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const PERSON: &str = "person";

/// The chats a piece of work can be spread over; a longer chain is a mistake in the data.
const MAX_CHATS: usize = 500;

pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let add = |table: &str, column: &str, kind: &str| -> rusqlite::Result<bool> {
        let has: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            [table, column],
            |r| r.get(0),
        )?;
        if !has {
            tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))?;
        }
        Ok(!has)
    };
    add("submission_meta", "repeats", "INTEGER NOT NULL DEFAULT 0")?;
    add("chats", "week_pct", "INTEGER")?;
    add("chats", "week_until", "INTEGER")?;
    if !add("chats", "started_by", "TEXT")? {
        return Ok(());
    }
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

/// Whether a person has ever written in this chat themselves: one made by another chat or by a
/// page has nobody sitting in front of it until they do.
pub fn a_person_wrote(tx: &Connection, chat_id: &str) -> rusqlite::Result<bool> {
    let mut st = tx.prepare(
        "SELECT DISTINCT m.origin FROM submissions s JOIN submission_meta m ON m.submission_id = s.id
         WHERE s.chat_id = ?1",
    )?;
    let origins = st
        .query_map([chat_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(origins.iter().any(|o| {
        let o = SubmissionOrigin::parse(o);
        o != SubmissionOrigin::Page && is_person(o)
    }))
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

/// `to` carries on the work of `from`.
pub fn inherit(tx: &Connection, from: &str, to: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE chats SET
             started_by = COALESCE((SELECT started_by FROM chats WHERE id = ?1), started_by),
             (week_pct, week_until) = (SELECT week_pct, week_until FROM chats WHERE id = ?1)
         WHERE id = ?2",
        params![from, to],
    )?;
    Ok(())
}

/// `to` was made by the turn `from` is in.
pub fn made_by(tx: &Connection, from: &str, to: &str, now: i64) -> rusqlite::Result<()> {
    inherit(tx, from, to)?;
    if matches!(who(tx, from, None, now)?, Who::Itself { .. }) {
        tx.execute("UPDATE chats SET started_by = NULL WHERE id = ?1", [to])?;
    }
    Ok(())
}

/// Whose work this chat is, whatever opened its last turn.
pub fn owner(tx: &Connection, chat_id: &str, now: i64) -> rusqlite::Result<Who> {
    let row: Option<(Option<String>, Option<u64>)> = tx
        .query_row(
            "SELECT started_by, CASE WHEN week_until > ?2 THEN week_pct END
             FROM chats WHERE id = ?1",
            params![chat_id, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (by, week_pct) = row.unwrap_or_default();
    Ok(match by.as_deref() {
        Some(PERSON) => Who::TheirWork { week_pct },
        _ => Who::Itself { week_pct },
    })
}

/// How the plan's rules see a turn of this chat: the one the message `sid` opens, or, with none,
/// the one Helm would open to carry on with what the chat was last given.
pub fn who(tx: &Connection, chat_id: &str, sid: Option<&str>, now: i64) -> rusqlite::Result<Who> {
    let read = |r: &rusqlite::Row<'_>| {
        Ok((
            SubmissionOrigin::parse(&r.get::<_, String>(0)?),
            r.get::<_, bool>(1)?,
        ))
    };
    let opened_by = match sid {
        Some(id) => tx
            .query_row(
                "SELECT origin, repeats FROM submission_meta WHERE submission_id = ?1",
                [id],
                read,
            )
            .optional()?
            // Helm's own notes only carry on what came before them.
            .filter(|(o, _)| *o != SubmissionOrigin::App),
        None => None,
    };
    let sid = sid.filter(|_| opened_by.is_some());
    let opener: Option<(SubmissionOrigin, bool)> = match opened_by {
        Some(it) => Some(it),
        None => tx
            .query_row(
                "SELECT m.origin, m.repeats FROM submissions s
             JOIN submission_meta m ON m.submission_id = s.id
             WHERE s.chat_id = ?1 AND s.state NOT IN ('saved', 'rejected') AND m.origin != 'app'
             ORDER BY s.created_at DESC, s.rowid DESC LIMIT 1",
                [chat_id],
                read,
            )
            .optional()?,
    };
    // A page's sends can repeat by themselves, so they count as the person's work, not as a
    // person waiting for an answer.
    if sid.is_some() && opener.is_some_and(|(o, _)| is_person(o) && o != SubmissionOrigin::Page) {
        return Ok(Who::Person);
    }
    Ok(match (owner(tx, chat_id, now)?, opener) {
        (Who::TheirWork { week_pct }, Some((_, true))) => Who::Itself { week_pct },
        (whose, _) => whose,
    })
}

/// What a yes to more of the week changed, as [`KEY`] files it for Undo: each chat of the piece of
/// work with the share it had, and the one it has now.
#[derive(Clone, Debug, PartialEq)]
pub struct Allowed {
    pub before: Value,
    pub after: Value,
}

/// Let the piece of work this chat belongs to use `pct` of this week, or, with none, the next
/// share up. Whose work it is stays as it was.
pub fn allow_week(
    tx: &Transaction<'_>,
    chat_id: &str,
    pct: Option<u64>,
    now: i64,
) -> rusqlite::Result<Allowed> {
    let plan = plan_limits::read_in(tx, now)?;
    let week = plan.figure(Window::Week);
    let pct = match (pct, owner(tx, chat_id, now)?) {
        (Some(p), _) => p,
        (None, Who::TheirWork { week_pct } | Who::Itself { week_pct }) => {
            plan_limits::next_share(week_pct.unwrap_or(plan.week_pct), week.map(|w| w.pct))
        }
        (None, Who::Person) => plan_limits::MORE_WEEK_PCT,
    };
    let until = week.map_or(now + Window::Week.length_ms(), |w| w.resets_at);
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
    let (mut before, mut after) = (Map::new(), Map::new());
    let new = json!({"weekPct": pct, "until": until});
    for id in work {
        // A chat that is gone has nothing to allow.
        let Some(was) = share_of(tx, &id)? else {
            continue;
        };
        set_share(tx, &id, &new)?;
        before.insert(id.clone(), was);
        after.insert(id, new.clone());
    }
    Ok(Allowed {
        before: before.into(),
        after: after.into(),
    })
}

/// The share of the week a chat was allowed, `null` for the usual one; none when it is gone.
fn share_of(tx: &Connection, chat_id: &str) -> rusqlite::Result<Option<Value>> {
    tx.query_row(
        "SELECT week_pct, week_until FROM chats WHERE id = ?1",
        [chat_id],
        |r| {
            let (pct, until): (Option<i64>, Option<i64>) = (r.get(0)?, r.get(1)?);
            Ok(pct.map_or(Value::Null, |p| json!({"weekPct": p, "until": until})))
        },
    )
    .optional()
}

fn set_share(tx: &Connection, chat_id: &str, share: &Value) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE chats SET week_pct = ?2, week_until = ?3 WHERE id = ?1",
        params![chat_id, share["weekPct"].as_i64(), share["until"].as_i64()],
    )?;
    Ok(())
}

/// The change-ring key a chat's yes to more of the week is filed under.
pub const KEY: &str = "weekShare";

struct WeekShare;

/// Undo for a share of the week a chat allowed. It is not listed among the settings.
pub fn settings_extension() -> Arc<dyn SettingsExtension> {
    Arc::new(WeekShare)
}

impl SettingsExtension for WeekShare {
    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        &[]
    }

    fn keys(&self) -> Vec<&'static str> {
        vec![KEY]
    }

    fn listed(&self, _key: &str) -> bool {
        false
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == KEY).then(|| {
            json!({"type": "object", "about": "Carries Undo for the share of the Claude week a piece of work may use, which app_queue_action (more_week) changes."})
        })
    }

    fn read(&self, _tx: &Transaction<'_>, _key: &str) -> Value {
        json!({})
    }

    fn apply(
        &self,
        _tx: &Transaction<'_>,
        _key: &str,
        _value: &Value,
    ) -> Result<(Value, Value), String> {
        Err("A share of the week is given with app_queue_action (more_week), not here.".into())
    }

    fn unchanged_since(&self, tx: &Transaction<'_>, _key: &str, after: &Value) -> Option<bool> {
        Some(after.as_object()?.iter().all(|(id, share)| {
            // A chat deleted since has nothing left to undo.
            share_of(tx, id).is_ok_and(|now| now.is_none_or(|now| now == *share))
        }))
    }

    fn restore(&self, tx: &Transaction<'_>, _key: &str, value: &Value) -> Result<(), String> {
        for (id, share) in value.as_object().into_iter().flatten() {
            set_share(tx, id, share).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new("queue_changed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::tests::temp_db;
    use crate::store;

    /// A message of `origin` in the chat, as a send writes it; its id.
    fn write(
        tx: &Transaction<'_>,
        chat: &str,
        origin: SubmissionOrigin,
        repeats: bool,
    ) -> rusqlite::Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, mode, state, created_at)
             VALUES (?1, ?2, 'x', 'prompt', 'complete', 1)",
            [&id, chat],
        )?;
        tx.execute(
            "INSERT INTO submission_meta(submission_id, origin, repeats) VALUES (?1, ?2, ?3)",
            params![id, origin.as_str(), repeats],
        )?;
        wrote(tx, chat, origin)?;
        Ok(id)
    }

    #[test]
    fn who_started_it_travels_with_the_work() {
        const NOW: i64 = 1_000;
        let week = Window::Week.length_ms();
        let (_d, db) = temp_db();
        db.write(|tx| {
            use SubmissionOrigin::{App, OtherChat, Page, Schedule, Telegram, Typed};
            let mk = || store::create_chat(tx, "C:/w/proj", None, None, 1);
            let who_at = |id: &str, sid: Option<&str>, now| who(tx, id, sid, now);
            let who = |id: &str, sid: Option<&str>| who_at(id, sid, NOW);
            let (itself, theirs) = (
                Who::Itself { week_pct: None },
                Who::TheirWork { week_pct: None },
            );
            let (lead, sub, next, own, once) = (mk()?, mk()?, mk()?, mk()?, mk()?);
            assert_eq!(who(&lead, None)?, itself, "nobody wrote yet");
            for quiet in [App, Schedule, OtherChat] {
                let id = write(tx, &lead, quiet, false)?;
                assert_eq!(who(&lead, Some(&id))?, itself, "{quiet:?}");
            }
            // Helm carrying a chat on is judged by what it carries on, not by its own note.
            let cut = mk()?;
            write(tx, &cut, Typed, false)?;
            write(tx, &cut, Schedule, true)?;
            let note = write(tx, &cut, App, false)?;
            assert_eq!(
                who(&cut, Some(&note))?,
                itself,
                "a repeating schedule's turn"
            );
            for (origin, want) in [
                (Telegram, Who::Person),
                (Typed, Who::Person),
                (Page, theirs),
                (OtherChat, theirs),
                (App, theirs),
                (Schedule, theirs),
            ] {
                let id = write(tx, &lead, origin, false)?;
                assert_eq!(who(&lead, Some(&id))?, want, "{origin:?}");
                assert_eq!(who(&lead, None)?, theirs, "after {origin:?}");
            }

            // A repeating schedule's turn is nobody's, in a person's chat too, and so is the chat
            // it makes and what Helm carries on with. The next message ends that.
            let again = write(tx, &lead, Schedule, true)?;
            write(tx, &lead, App, false)?;
            let routine = mk()?;
            made_by(tx, &lead, &routine, NOW)?;
            assert_eq!(
                (who(&lead, Some(&again))?, who(&lead, None)?),
                (itself, itself)
            );
            assert_eq!(who(&routine, None)?, itself);
            assert_eq!(owner(tx, &lead, NOW)?, theirs, "the chat stays theirs");
            write(tx, &lead, OtherChat, false)?;
            assert_eq!(who(&lead, None)?, theirs);

            crate::mute::set_created_by(tx, &sub, &lead)?;
            made_by(tx, &lead, &sub, NOW)?;
            crate::mute::inherit(tx, &sub, &next, 2)?;
            tx.execute(
                "INSERT INTO chat_succession(chat_id, predecessor_id) VALUES (?1, ?2)",
                [&next, &sub],
            )?;
            assert_eq!(
                who(&next, None)?,
                theirs,
                "through a sub-chat and a roll over"
            );

            // A yes given in the last chat holds for the whole piece of work, only for it, and
            // only until the week is over. Undo gives each chat back what it had.
            tx.execute("UPDATE chats SET started_by = NULL WHERE id = ?1", [&sub])?;
            let undo = |a: &Allowed| {
                assert_eq!(WeekShare.unchanged_since(tx, KEY, &a.after), Some(true));
                WeekShare.restore(tx, KEY, &a.before).unwrap();
            };
            let more = |week_pct| Who::TheirWork { week_pct };
            let yes = allow_week(tx, &next, None, NOW)?;
            assert_eq!(yes.after.as_object().unwrap().len(), 3);
            assert_eq!(
                (who(&lead, None)?, who(&next, None)?),
                (more(Some(95)), more(Some(95)))
            );
            assert_eq!(
                who(&sub, None)?,
                Who::Itself { week_pct: Some(95) },
                "whose work it is stays as it was"
            );
            assert_eq!(who_at(&lead, None, NOW + week)?, theirs, "a new week");
            let all = allow_week(tx, &lead, None, NOW)?;
            assert_eq!(who(&lead, None)?, more(Some(100)));
            assert_eq!(
                WeekShare.unchanged_since(tx, KEY, &yes.after),
                Some(false),
                "a later yes stands"
            );
            undo(&all);
            assert_eq!(who(&lead, None)?, more(Some(95)));
            assert_eq!(who(&own, None)?, itself);
            inherit(tx, &lead, &once)?;
            assert_eq!(who(&once, None)?, more(Some(95)));
            undo(&yes);
            assert_eq!(who(&lead, None)?, theirs);

            // Chats from before the value was kept are filled in the same way.
            tx.execute_batch(
                "ALTER TABLE chats DROP COLUMN started_by;
                 ALTER TABLE chats DROP COLUMN week_pct;
                 ALTER TABLE chats DROP COLUMN week_until;
                 ALTER TABLE submission_meta DROP COLUMN repeats;",
            )?;
            init(tx)?;
            for id in [&lead, &sub, &next] {
                assert_eq!(owner(tx, id, NOW)?, theirs);
            }
            assert_eq!(who(&own, None)?, itself);
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    }
}
