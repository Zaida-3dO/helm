//! When a chat rolls itself over: the checks behind the automatic roll over.
//!
//! A turn that does not end is checked at its replies too ([`over_mid_turn`]). At the end of a turn the chat's real context size (the figure the composer's gauge and the
//! large-chat bar show, [`crate::turn_usage::context_reported_at`]) is compared with the size it
//! rolls over at ([`RollSize`]): the chat's own size when it has one, else the one set for its
//! model (`rolloverTokensByModel`), else the `rolloverTokens` setting, and never more than the
//! chat can hold before Claude Code's own automatic compaction would summarise it first
//! ([`local_room`]). The roll over then runs through the same flow as the button and `app_roll_over`,
//! hand-off included ([`crate::rollover::on_turn_end`] starts it); this module only decides whether
//! it should, and words the note the person is given.
//!
//! The chat is left alone when the size is 0, when it is a side chat, archived or not idle,
//! when a message of it is saved or on its way, and when it is a roll-over successor that has
//! not yet had a turn of its own after the one that carried the hand-off in: two roll overs
//! never follow each other without work in between, however low the setting is. A roll over
//! already running for the chat, and one already started for it this run, are checked by the
//! caller.

use crate::rollover::DEFAULT_ROLLOVER_TOKENS;
use crate::runtime::Shared;
use crate::types::{ChatEvent, ChatRecord, ChatSetRolloverArgs};
use crate::ChatRuntime;
use helm_core::prefs::{ROLLOVER_TOKENS, ROLLOVER_TOKENS_BY_MODEL};
use helm_ipc::ApiError;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Serialize;

/// A local chat's context window: the figure its model server reported. Claude Code's own
/// compaction fires inside it (see [`COMPACT_RESERVE`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub tokens: u64,
}

/// What Claude Code keeps free before it compacts a chat by itself: its 20,000-token output
/// reserve plus a 13,000-token buffer. Measured on this machine's own local chats: every
/// automatic compaction on a 262,144-token window came right after a reply that reported
/// 224,000 to 229,000 tokens of context (the chat's last reading before it), which is the window
/// less 33,000 (229,144), about 87% of it.
const COMPACT_RESERVE: u64 = 33_000;

/// The share of a local window a chat may fill before it rolls over: 75%, which at 262,144
/// tokens is 196,608, some 32,000 under where Claude Code compacts. The check only runs when a
/// turn ends and the hand-off itself takes a turn, so the line sits well below the compaction
/// point, not at it.
const LOCAL_SHARE_PERCENT: u64 = 75;

/// For a small window the share above can lie past the compaction point (65,536 tokens compact at
/// 32,536), so the line is also capped at this share of that point.
const COMPACT_MARGIN_PERCENT: u64 = 90;

/// What a chat needs on top of its starting size before a roll over of it is worth anything: the
/// smallest size of its own is this far above its first request.
const WORK_TOKENS: u64 = 20_000;

/// The smallest size of its own for a chat whose starting size is not known yet: the smallest the
/// general setting takes.
const MIN_TOKENS: u64 = 50_000;

/// The size a chat rolls over at, and the range its own size may take. In tokens of context.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RollSize {
    /// Where it rolls over; `None` when it never does by itself.
    pub at: Option<u64>,
    /// The chat's own size, 0 for never; `None` when it follows the usual one.
    pub own: Option<u64>,
    /// The size without one of its own: its model's, else the general setting; 0 for never.
    pub usual: u64,
    /// The smallest and the largest size of its own the chat can have.
    pub min: u64,
    pub max: u64,
}

impl RollSize {
    /// `start` is what the chat's first request held and `room` the most its model can hold.
    fn settle(own: Option<u64>, usual: u64, start: Option<u64>, room: u64) -> Self {
        let min = start.map_or(MIN_TOKENS, |s| s + WORK_TOKENS).min(room);
        let own = own.map(|n| if n == 0 { 0 } else { n.clamp(min, room) });
        let usual = usual.min(room);
        Self {
            at: Some(own.unwrap_or(usual)).filter(|n| *n > 0),
            own,
            usual,
            min,
            max: room,
        }
    }

    /// The nearest size of its own the chat can have to `tokens`; 0 stays 0.
    fn nearest(&self, tokens: i64) -> u64 {
        match u64::try_from(tokens).unwrap_or(0) {
            0 => 0,
            n => n.clamp(self.min, self.max),
        }
    }
}

/// The most context a local chat may reach before it rolls over: a share of its window, under
/// Claude Code's own compaction point.
fn local_room(w: Window) -> u64 {
    let compacts_at = w.tokens.saturating_sub(COMPACT_RESERVE);
    (w.tokens * LOCAL_SHARE_PERCENT / 100)
        .min(compacts_at * COMPACT_MARGIN_PERCENT / 100)
        .max(1)
}

/// The size `chat_id` rolls over at. `window` is a local chat's ([`Window`]), `None` for a Claude
/// chat and for a local one whose server does not say. `None` when there is no such chat.
pub fn size(
    tx: &Transaction<'_>,
    chat_id: &str,
    window: Option<Window>,
) -> rusqlite::Result<Option<RollSize>> {
    let row: Option<(Option<i64>, String, bool)> = tx
        .query_row(
            &format!(
                "SELECT c.rollover_tokens, COALESCE({}, 'default'), {}
                 FROM chats c WHERE c.id = ?1",
                crate::local::MODEL_ID_SQL,
                crate::local::not_claude_sql("c.provider")
            ),
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((own, model, local)) = row else {
        return Ok(None);
    };
    let tokens = |n: i64| u64::try_from(n).unwrap_or(0);
    let by_model = helm_core::prefs::read(tx, ROLLOVER_TOKENS_BY_MODEL.name())
        .and_then(|v| v.get(&model)?.as_i64());
    let usual =
        tokens(by_model.unwrap_or_else(|| {
            helm_core::prefs::get_or(tx, ROLLOVER_TOKENS, DEFAULT_ROLLOVER_TOKENS)
        }));
    let room = match window {
        Some(w) => local_room(w),
        // Nobody knows what this one holds: its size is only limited by what is set.
        None if local => usual
            .max(own.map_or(0, tokens))
            .max(DEFAULT_ROLLOVER_TOKENS as u64),
        None => crate::turn_usage::chat_window(tx, chat_id, &model).saturating_sub(COMPACT_RESERVE),
    };
    let start = crate::turn_usage::first_context(tx, chat_id);
    Ok(Some(RollSize::settle(own.map(tokens), usual, start, room)))
}

/// The size `chat_id` of this computer rolls over at.
pub(crate) fn size_of(sh: &Shared, chat_id: &str) -> Option<RollSize> {
    let window = window_of(sh, chat_id);
    sh.db
        .snapshot(|tx| size(tx, chat_id, window))
        .ok()
        .flatten()
}

/// The window the chat's model holds — the figure its model works in — for the roll-over notice's
/// hover: a local chat's reported window ([`window_of`]), a Claude chat's reported window or its
/// model's figure ([`crate::turn_usage::chat_window`]). `None` when a local server does not say.
pub(crate) fn model_window(sh: &Shared, chat_id: &str) -> Option<u64> {
    if let Some(w) = window_of(sh, chat_id) {
        return Some(w.tokens);
    }
    sh.db
        .snapshot(|tx| -> rusqlite::Result<Option<u64>> {
            let row: Option<(String, bool)> = tx
                .query_row(
                    &format!(
                        "SELECT COALESCE({}, 'default'), {}
                         FROM chats c WHERE c.id = ?1",
                        crate::local::MODEL_ID_SQL,
                        crate::local::not_claude_sql("c.provider")
                    ),
                    [chat_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((model, local)) = row else {
                return Ok(None);
            };
            Ok((!local).then(|| crate::turn_usage::chat_window(tx, chat_id, &model)))
        })
        .ok()
        .flatten()
}

/// Store the chat's own size (0 for never), or `None` to follow the usual one again. The caller
/// has put it within the chat's range.
pub fn set_own(tx: &Connection, chat_id: &str, tokens: Option<u64>) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE chats SET rollover_tokens = ?1 WHERE id = ?2",
        params![tokens.and_then(|n| i64::try_from(n).ok()), chat_id],
    )?;
    Ok(())
}

/// `chat_set_rollover`: the chat's own roll-over size. A size outside what the chat can have
/// becomes the nearest one it can. Like the fast-mode pick, it is a setting and not activity, so
/// `updated_at` stays as it is.
pub(crate) fn chat_set_rollover(
    rt: &ChatRuntime,
    a: ChatSetRolloverArgs,
) -> Result<ChatRecord, ApiError> {
    let sql = |e: rusqlite::Error| ApiError::internal(e.to_string());
    let window = window_of(&rt.sh, &a.chat_id);
    rt.db()
        .write(|tx| {
            let Some(now) = size(tx, &a.chat_id, window)? else {
                return Ok(());
            };
            set_own(tx, &a.chat_id, a.tokens.map(|n| now.nearest(n)))
        })
        .map_err(sql)?;
    rt.sh.events.emit(
        ChatEvent::Refresh {
            chat_id: a.chat_id.clone(),
        }
        .to_app_event(),
    );
    crate::submit::emit_chat(rt, &a.chat_id).ok_or_else(crate::ops::not_found)
}

/// How many other sessions the chat's roll-over stack holds: how often its work rolled over.
fn earlier_sessions(tx: &Connection, chat_id: &str) -> rusqlite::Result<i64> {
    tx.query_row(
        "SELECT COUNT(*) FROM chats WHERE stack_id = (SELECT stack_id FROM chats WHERE id = ?1)
           AND id <> ?1",
        [chat_id],
        |r| r.get(0),
    )
}

/// What a successor takes from the chat it carries on: its own roll-over size and its end-of-turn
/// check. When the work has
/// now rolled over twice or more on the usual size, the successor's agent is also told once, with
/// its first message, that the size can be raised.
pub(crate) fn inherit(tx: &Connection, from: &str, to: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE chats SET (rollover_tokens, end_check) =
             (SELECT rollover_tokens, end_check FROM chats WHERE id = ?1)
         WHERE id = ?2",
        params![from, to],
    )?;
    let rolls = earlier_sessions(tx, from)? + 1;
    let own: Option<i64> = tx.query_row(
        "SELECT rollover_tokens FROM chats WHERE id = ?1",
        [to],
        |r| r.get(0),
    )?;
    if rolls >= 2 && own.is_none() {
        tx.execute(
            "INSERT OR REPLACE INTO fork_carry(chat_id, text) VALUES (?1, ?2)",
            params![to, raise_hint(rolls)],
        )?;
    }
    Ok(())
}

/// The one sentence an agent gets when its work keeps rolling over.
fn raise_hint(rolls: i64) -> String {
    format!(
        "This work has now rolled over {rolls} times: if it is large by nature (pictures, video, long logs), raise this chat's own roll-over size with app_chat (action update, rolloverTokens)."
    )
}

/// The window of a local chat's model: the figure its server last reported (the one the context
/// line is measured against); of a pay-as-you-go one, its service's. `None` for a Claude chat, and
/// when a local server does not say.
pub(crate) fn window_of(sh: &Shared, chat_id: &str) -> Option<Window> {
    let (model_id, provider): (String, Option<String>) = sh
        .db
        .snapshot(|tx| {
            tx.query_row(
                &format!(
                    "SELECT COALESCE({}, 'default'), c.provider FROM chats c WHERE c.id = ?1",
                    crate::local::MODEL_ID_SQL
                ),
                [chat_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .ok()?;
    let local = sh.local.get()?;
    let provider = provider.filter(|p| crate::local::not_claude(p))?;
    if let Some(model) = crate::local::paid_split(&model_id) {
        let tokens = local.window(&provider, model)?;
        return Some(Window { tokens });
    }
    let tokens = local
        .catalogue(false)
        .into_iter()
        .find(|m| m.id == model_id)?
        .context_tokens?;
    Some(Window { tokens })
}

/// The context size the chat has reached, when that is the size it rolls over at ([`size`]) or
/// more and nothing holds the roll over back; `None` otherwise.
pub(crate) fn over_the_line(
    tx: &Transaction<'_>,
    chat_id: &str,
    window: Option<Window>,
) -> rusqlite::Result<Option<u64>> {
    let Some(line) = size(tx, chat_id, window)?.and_then(|s| s.at) else {
        return Ok(None);
    };
    let can_roll: bool = tx
        .query_row(
            "SELECT c.archived = 0 AND c.side_source_id IS NULL AND c.status = 'idle'
                    AND NOT EXISTS(SELECT 1 FROM submissions s WHERE s.chat_id = c.id
                        AND s.state IN ('saved', 'dispatching', 'accepted', 'delivered'))
                    AND (NOT EXISTS(SELECT 1 FROM chat_succession x WHERE x.chat_id = c.id)
                         OR (SELECT COUNT(*) FROM submissions s WHERE s.chat_id = c.id
                             AND s.state = 'complete') >= 2)
             FROM chats c WHERE c.id = ?1",
            [chat_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false);
    if !can_roll {
        return Ok(None);
    }
    Ok(crate::turn_usage::context_reported_at(tx, chat_id)
        .map(|(n, _)| n)
        .filter(|n| *n >= line))
}

/// Whether a running turn that has reached `reached` tokens is asked to roll over without waiting
/// for its end: a tenth past the chat's line, so a turn that is about to end still does so first,
/// and with real work behind it since the chat started.
pub(crate) fn over_mid_turn(
    tx: &Transaction<'_>,
    chat_id: &str,
    window: Option<Window>,
    reached: u64,
) -> rusqlite::Result<bool> {
    let Some(line) = size(tx, chat_id, window)?.and_then(|s| s.at) else {
        return Ok(false);
    };
    let start = crate::turn_usage::first_context(tx, chat_id).unwrap_or(0);
    if reached < (line + line / 10).max(start + WORK_TOKENS) {
        return Ok(false);
    }
    tx.query_row(
        "SELECT archived = 0 AND side_source_id IS NULL AND status = 'running'
         FROM chats WHERE id = ?1",
        [chat_id],
        |r| r.get(0),
    )
}

/// The line the old chat gets when Helm starts the roll over by itself: one sentence on screen.
/// The numbers the reader hovers for (the context reached, the size it rolls over at, the window
/// its model holds) ride in the row's `roll` ([`crate::types::RollInfo`]), not in the words.
pub(crate) fn note() -> String {
    "Helm is rolling this chat over to prevent long running sessions.".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a chat rolls over and the range of its own size: its own, else the usual one, always
    /// within what it can hold, with room for work above where it started.
    #[test]
    fn a_chat_rolls_over_at_its_own_size_or_the_usual_one_within_what_it_holds() {
        const HOLDS: u64 = 967_000;
        let local = |tokens| local_room(Window { tokens });
        // (own, usual, start, room, at, min)
        let table = [
            // No size of its own: the usual one, or never.
            (None, 300_000, Some(40_000), HOLDS, Some(300_000), 60_000),
            (None, 0, Some(40_000), HOLDS, None, 60_000),
            // Its own wins, both ways, and over "never".
            (
                Some(700_000),
                300_000,
                Some(40_000),
                HOLDS,
                Some(700_000),
                60_000,
            ),
            (
                Some(100_000),
                300_000,
                Some(40_000),
                HOLDS,
                Some(100_000),
                60_000,
            ),
            (Some(400_000), 0, Some(40_000), HOLDS, Some(400_000), 60_000),
            (Some(0), 300_000, Some(40_000), HOLDS, None, 60_000),
            // Held above its starting size and under what its model holds.
            (
                Some(50_000),
                300_000,
                Some(80_000),
                HOLDS,
                Some(100_000),
                100_000,
            ),
            (Some(2_000_000), 300_000, None, HOLDS, Some(HOLDS), 50_000),
            (None, 300_000, None, 167_000, Some(167_000), 50_000),
            // A local 262,144 window: 75% (196,608), under the 229,144 compaction point.
            (None, 300_000, None, local(262_144), Some(196_608), 50_000),
            (None, 150_000, None, local(262_144), Some(150_000), 50_000),
            // A small one: that share would pass its compaction point (32,536), so 90% of it.
            (
                None,
                300_000,
                Some(20_000),
                local(65_536),
                Some(29_282),
                29_282,
            ),
        ];
        for (own, usual, start, room, at, min) in table {
            let got = RollSize::settle(own, usual, start, room);
            let label = format!("own {own:?}, usual {usual}, start {start:?}, room {room}");
            assert_eq!((got.at, got.min, got.max), (at, min, room), "{label}");
        }
    }

    /// The size is read from the chat, its model's entry or the setting; a successor takes the
    /// chat's own, and one whose work keeps rolling over on the usual size is told it can rise.
    #[test]
    fn the_size_comes_from_the_chat_its_model_or_the_setting_and_follows_a_roll_over() {
        let (_d, db) = crate::schema::tests::temp_db();
        db.write(|tx| {
            tx.execute_batch(
                "INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 0);
                 INSERT INTO chats(id, project_id, title, model, created_at, updated_at) VALUES
                   ('a', 'p', 'A', 'opus', 1, 1), ('b', 'p', 'B', 'sonnet', 2, 2),
                   ('c', 'p', 'C', 'opus', 3, 3), ('d', 'p', 'D', 'opus', 4, 4);
                 INSERT INTO messages(chat_id, source_key, role, text, timestamp, details) VALUES
                   ('a', 'm1', 'assistant', 'one', 10, '{\"usage\":{\"inputTokens\":2000,\"cacheReadTokens\":30000,\"cacheWriteTokens\":8000}}'),
                   ('a', 'm2', 'assistant', 'two', 20, '{\"usage\":{\"inputTokens\":90000}}');",
            )?;
            helm_core::prefs::set_raw(tx, "rolloverTokensByModel", &serde_json::json!({"opus": 500_000}))
                .unwrap();
            let of = |id: &str| size(tx, id, None).unwrap().unwrap();
            assert_eq!(of("a").at, Some(500_000), "its model's");
            assert_eq!(of("a").min, 60_000, "above what its first request held");
            assert_eq!(of("b").at, Some(300_000), "no entry: the setting");
            assert!(size(tx, "nobody", None)?.is_none());

            // A first roll over carries the size and says nothing.
            let told = |id: &str| -> Option<String> {
                tx.query_row("SELECT text FROM fork_carry WHERE chat_id = ?1", [id], |r| r.get(0))
                    .optional()
                    .unwrap()
            };
            set_own(tx, "a", Some(700_000))?;
            crate::end_check::set(tx, "a", Some("npm test"))?;
            inherit(tx, "a", "c")?;
            let check = crate::end_check::get(tx, "c")?;
            assert_eq!(check.as_deref(), Some("npm test"), "the job's check goes on");
            assert_eq!(of("c").own, Some(700_000));
            assert_eq!(told("c"), None);
            // The second one, on the usual size, says it can be raised.
            tx.execute("UPDATE chats SET stack_id = 'a' WHERE id IN ('a', 'c')", [])?;
            inherit(tx, "c", "d")?;
            assert_eq!(told("d"), None, "it has a size of its own already");
            set_own(tx, "c", None)?;
            inherit(tx, "c", "d")?;
            assert_eq!(of("d").own, None);
            assert!(told("d").unwrap().contains("rolled over 2 times"));
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    }
}
