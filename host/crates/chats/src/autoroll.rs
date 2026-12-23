//! When a chat rolls itself over: the checks behind the automatic roll over.
//!
//! At the end of a turn the chat's real context size (the figure the context line and the
//! large-chat bar show, [`crate::turn_usage::context_reported_at`]) is compared with the
//! line. The line is the `rolloverTokens` setting or, when the chat's window is known, the smaller
//! of that and a share of the window ([`line`]): a chat has to roll over before the model's own
//! automatic compaction, which would otherwise summarise it first. The roll over then runs through the same flow as the button and
//! `app_roll_over`, hand-off included ([`crate::rollover::on_turn_end`] starts it); this module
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

/// A chat's context window, as far as Helm knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub tokens: u64,
    /// The chat runs on a local model server: the window is the figure the server reported, and
    /// Claude Code's own compaction fires inside it (see [`COMPACT_RESERVE`]).
    pub local: bool,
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

/// The share of a Claude window a chat may fill before it rolls over.
const CLAUDE_SHARE_PERCENT: u64 = 90;

/// The context size at which a chat rolls over: the setting, or less when the window is known
/// ([`Window`]). A local chat's line stays under Claude Code's own compaction point so the chat
/// rolls over instead of being summarised; a Claude chat's is 90% of its window. A Claude window
/// is Helm's working figure ([`crate::turn_usage::claude_window`]), so a reading that is already
/// past it shows the figure was too small and only the setting applies. `setting` must be above 0.
pub(crate) fn line(setting: u64, window: Option<Window>, reading: u64) -> u64 {
    let share = match window {
        Some(w) if w.local => {
            let compacts_at = w.tokens.saturating_sub(COMPACT_RESERVE);
            Some(
                (w.tokens * LOCAL_SHARE_PERCENT / 100)
                    .min(compacts_at * COMPACT_MARGIN_PERCENT / 100),
            )
        }
        Some(w) if reading <= w.tokens => Some(w.tokens * CLAUDE_SHARE_PERCENT / 100),
        _ => None,
    };
    share.map_or(setting, |s| setting.min(s.max(1)))
}

/// The window of a chat's model: a local model's is the figure its server last reported (the
/// one the context line is measured against), a Claude model's Helm's working figure. `None`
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
    if provider.is_none() {
        return Some(Window {
            tokens: crate::turn_usage::claude_window(&model_id),
            local: false,
        });
    }
    let tokens = sh
        .local
        .get()?
        .catalogue(false)
        .into_iter()
        .find(|m| m.id == model_id)?
        .context_tokens?;
    Some(Window {
        tokens,
        local: true,
    })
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
        .filter(|n| *n >= line(threshold as u64, window, *n)))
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

    /// Where the line falls: the setting alone with no window, the smaller of the setting and a
    /// share of the window otherwise; a local line sits under Claude Code's compaction point.
    #[test]
    fn the_line_is_the_setting_or_a_share_of_the_window() {
        let local = |tokens| {
            Some(Window {
                tokens,
                local: true,
            })
        };
        let claude = |tokens| {
            Some(Window {
                tokens,
                local: false,
            })
        };
        // (setting, window, reading, the line)
        let table = [
            // No window known: the setting.
            (300_000, None, 100_000, 300_000),
            // A local 262,144 window: 75% (196,608), under the 229,144 compaction point.
            (300_000, local(262_144), 100_000, 196_608),
            // A setting below the share wins.
            (150_000, local(262_144), 100_000, 150_000),
            // A small local window: the share would pass its compaction point (32,536), so the
            // line is 90% of that point.
            (300_000, local(65_536), 20_000, 29_282),
            // A Claude 1M window: 90% is 900,000, the 300,000 setting is lower.
            (300_000, claude(1_000_000), 230_000, 300_000),
            (950_000, claude(1_000_000), 230_000, 900_000),
            // A Claude 200k window: 90% is 180,000.
            (300_000, claude(200_000), 100_000, 180_000),
            // A reading past the guessed Claude window: the guess was too small, setting only.
            (300_000, claude(200_000), 230_000, 300_000),
        ];
        for (setting, window, reading, want) in table {
            assert_eq!(
                line(setting, window, reading),
                want,
                "setting {setting}, window {window:?}, reading {reading}"
            );
        }
    }
}
