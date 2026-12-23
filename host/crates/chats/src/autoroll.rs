//! When a chat rolls itself over: the checks behind the automatic roll over.
//!
//! At the end of a turn the chat's real context size (the figure the context line and the
//! large-chat bar show, [`crate::turn_usage::context_reported_at`]) is compared with the
//! line. The line is the `rolloverTokens` setting or, for a local chat, the smaller of that and a
//! share of its window ([`line`]): a local chat has to roll over before Claude Code's own
//! automatic compaction, which would otherwise summarise it first. The roll over then runs through
//! the same flow as the button and `app_roll_over`, hand-off included ([`crate::rollover::on_turn_end`] starts it); this module
//! only decides whether it should, and words the note the person is given.
//!
//! The chat is left alone when the setting is 0, when it is a side chat, archived or not idle,
//! when a message of it is saved or on its way, and when it is a roll-over successor that has
//! not yet had a turn of its own after the one that carried the hand-off in: two roll overs
//! never follow each other without work in between, however low the setting is. A roll over
//! already running for the chat, and one already started for it this run, are checked by the
//! caller.

use crate::rollover::DEFAULT_ROLLOVER_TOKENS;
use crate::runtime::Shared;
use helm_core::prefs::ROLLOVER_TOKENS;
use rusqlite::{OptionalExtension, Transaction};

/// A local chat's context window: the figure its model server reported. Claude Code's own
/// compaction fires inside it (see [`COMPACT_RESERVE`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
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

/// The context size at which a chat rolls over: the setting, or less for a local chat, whose
/// `window` is known ([`Window`]). A local chat's line stays under Claude Code's own compaction
/// point so the chat rolls over instead of being summarised. A Claude chat has no window here:
/// its window figure is only a guess, so it rolls over at the setting alone. `setting` must be
/// above 0.
pub(crate) fn line(setting: u64, window: Option<Window>) -> u64 {
    let Some(w) = window else { return setting };
    let compacts_at = w.tokens.saturating_sub(COMPACT_RESERVE);
    let share =
        (w.tokens * LOCAL_SHARE_PERCENT / 100).min(compacts_at * COMPACT_MARGIN_PERCENT / 100);
    setting.min(share.max(1))
}

/// The window of a local chat's model: the figure its server last reported (the one the context
/// line is measured against). `None` for a Claude chat, and when a local server does not say.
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
    provider.as_ref()?;
    let tokens = sh
        .local
        .get()?
        .catalogue(false)
        .into_iter()
        .find(|m| m.id == model_id)?
        .context_tokens?;
    Some(Window { tokens })
}

/// The context size the chat has reached, when it is over the line ([`line`], for the chat's
/// `window`) and nothing holds the roll over back; `None` otherwise. The size counts as over at
/// exactly the line.
pub(crate) fn over_the_line(
    tx: &Transaction<'_>,
    chat_id: &str,
    window: Option<Window>,
) -> rusqlite::Result<Option<u64>> {
    let threshold = helm_core::prefs::get_or(tx, ROLLOVER_TOKENS, DEFAULT_ROLLOVER_TOKENS);
    if threshold <= 0 {
        return Ok(None);
    }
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
        .filter(|n| *n >= line(threshold as u64, window)))
}

/// The line the old chat gets when Helm starts the roll over by itself.
pub(crate) fn note(tokens: u64) -> String {
    format!(
        "Helm is rolling this chat over: its context reached {} tokens. The agent is writing a hand-off and the work carries on in a new chat; this one will be archived.",
        tokens
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the line falls: the setting alone with no window (every Claude chat), the smaller
    /// of the setting and a share of the window for a local chat, under Claude Code's compaction
    /// point.
    #[test]
    fn the_line_is_the_setting_or_a_share_of_a_local_window() {
        let local = |tokens| Some(Window { tokens });
        // (setting, window, the line)
        let table = [
            // No window (a Claude chat, or a server that does not say): the setting.
            (300_000, None, 300_000),
            // A local 262,144 window: 75% (196,608), under the 229,144 compaction point.
            (300_000, local(262_144), 196_608),
            // A setting below the share wins.
            (150_000, local(262_144), 150_000),
            // A small local window: the share would pass its compaction point (32,536), so the
            // line is 90% of that point.
            (300_000, local(65_536), 29_282),
        ];
        for (setting, window, want) in table {
            assert_eq!(
                line(setting, window),
                want,
                "setting {setting}, window {window:?}"
            );
        }
    }
}
