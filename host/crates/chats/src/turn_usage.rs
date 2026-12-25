//! What each turn used: its tokens and the cost Claude Code reported.
//!
//! A reply's own usage (from the request that produced it) stays on its message row, where the
//! token chip and the context size read it. What a turn cost is worked out once, when Claude Code
//! reports the turn's result, and written to the session log as a `usage` entry, projected into
//! `chat_turn_usage`. Cost reports read that table only, so nothing is counted twice.
//!
//! Claude Code reports cost as a running total for the whole process, subagents included, and a
//! process that resumes a session starts from that session's saved total. So a turn's share is the
//! running total minus the one seen after the previous turn of the same session (kept in
//! `chat_turn_usage.running`, so it survives a worker restart). The running totals started over
//! (a `/clear`, or a resume that restored nothing), and the whole of them is new, when they went
//! down, or when the difference is smaller than the turn's own main-conversation tokens, which
//! it always contains: a fresh process whose first turn happens to pass the saved totals.
//!
//! What cannot be told apart: a hard-killed process may have saved older totals than Helm last
//! saw, and a resume then restores those. The drop reads as a fresh start, so that first turn can
//! count part of the earlier spend again.

use crate::types::Usage;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::Value;

/// A usage object in either spelling: Helm's (`inputTokens`, `costUsd`) or the Messages API's
/// (`input_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`). `None` when it has
/// no token count at all.
pub fn parse(u: &Value) -> Option<Usage> {
    let n = |camel: &str, snake: &str| {
        u.get(camel)
            .or_else(|| u.get(snake))
            .and_then(Value::as_i64)
    };
    let input = n("inputTokens", "input_tokens");
    let output = n("outputTokens", "output_tokens");
    let read = n("cacheReadTokens", "cache_read_input_tokens");
    let write = n("cacheWriteTokens", "cache_creation_input_tokens");
    if input.is_none() && output.is_none() && read.is_none() && write.is_none() {
        return None;
    }
    Some(Usage {
        input_tokens: input.unwrap_or(0),
        output_tokens: output.unwrap_or(0),
        cache_read_tokens: read.unwrap_or(0),
        cache_write_tokens: write.unwrap_or(0),
        cost_usd: u.get("costUsd").and_then(Value::as_f64).unwrap_or(0.0),
    })
}

fn tokens(u: &Usage) -> i64 {
    u.input_tokens + u.output_tokens + u.cache_read_tokens + u.cache_write_tokens
}

/// The turn's share of `running`, measured from `base` (the running totals after the session's
/// previous turn). `main` is the turn's own token count for the main conversation: a share
/// always holds at least that much, and it stands in when the running totals carry no token counts.
pub fn share(base: &Usage, running: &Usage, main: &Usage) -> Usage {
    let counted = tokens(running) > 0;
    // Every count grew, and by at least the main conversation's tokens in all (compared as one
    // sum, so a count the two reports file differently cannot trip it).
    let grew = running.cost_usd + 1e-12 >= base.cost_usd
        && running.input_tokens >= base.input_tokens
        && running.output_tokens >= base.output_tokens
        && running.cache_read_tokens >= base.cache_read_tokens
        && running.cache_write_tokens >= base.cache_write_tokens
        && (!counted || tokens(running) - tokens(base) >= tokens(main));
    let mut d = if grew {
        Usage {
            input_tokens: running.input_tokens - base.input_tokens,
            output_tokens: running.output_tokens - base.output_tokens,
            cache_read_tokens: running.cache_read_tokens - base.cache_read_tokens,
            cache_write_tokens: running.cache_write_tokens - base.cache_write_tokens,
            cost_usd: (running.cost_usd - base.cost_usd).max(0.0),
        }
    } else {
        running.clone()
    };
    if !counted {
        d.input_tokens = main.input_tokens;
        d.output_tokens = main.output_tokens;
        d.cache_read_tokens = main.cache_read_tokens;
        d.cache_write_tokens = main.cache_write_tokens;
    }
    d
}

/// True when the share holds nothing worth a record.
pub fn is_empty(u: &Usage) -> bool {
    tokens(u) == 0 && u.cost_usd <= 0.0
}

/// The running totals recorded after the newest turn of `session`, in any chat (a fork resumes
/// its source's session, and Claude Code restores that session's totals).
pub fn baseline(tx: &Transaction<'_>, session: &str) -> rusqlite::Result<Option<Usage>> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT running FROM chat_turn_usage WHERE native_session = ?1
             ORDER BY timestamp DESC, rowid DESC LIMIT 1",
            [session],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.and_then(|r| serde_json::from_str(&r).ok()))
}

/// What the chat's conversation now holds in its context, and when it was measured: the input,
/// cache-read and cache-write counts of the newest reply that reports usage, with that reply's
/// time. A reply's usage is its own request — the whole conversation as the model last saw it.
/// A turn's recorded share is not it: that adds up every request of the turn (a turn with many
/// tool calls re-reads the conversation once per call), so a long turn would read as several
/// times the real size. `None` when no reply of the chat has reported usage. This is the same
/// reading the token chip and the context bar make, so an answer from a tool never disagrees
/// with what the chat shows, and it is what the model-switch capacity check goes by.
pub fn context_reported_at(tx: &Transaction<'_>, chat_id: &str) -> Option<(u64, i64)> {
    let row: Option<(i64, i64, i64, i64)> = tx
        .query_row(
            "SELECT COALESCE(json_extract(details, '$.usage.inputTokens'), 0),
                    COALESCE(json_extract(details, '$.usage.cacheReadTokens'), 0),
                    COALESCE(json_extract(details, '$.usage.cacheWriteTokens'), 0),
                    timestamp
             FROM messages
             WHERE chat_id = ?1 AND role = 'assistant' AND active = 1
               AND json_extract(details, '$.usage') IS NOT NULL
             ORDER BY timestamp DESC, id DESC LIMIT 1",
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .ok()?;
    let (input, read, write, at) = row?;
    let n = |v: i64| u64::try_from(v).unwrap_or(0);
    Some((n(input) + n(read) + n(write), at))
}

/// What the chat's first request held, read the same way: what a chat like it starts with. `None`
/// before a reply has reported usage.
pub fn first_context(tx: &Transaction<'_>, chat_id: &str) -> Option<u64> {
    tx.query_row(
        "SELECT COALESCE(json_extract(details, '$.usage.inputTokens'), 0)
              + COALESCE(json_extract(details, '$.usage.cacheReadTokens'), 0)
              + COALESCE(json_extract(details, '$.usage.cacheWriteTokens'), 0)
         FROM messages
         WHERE chat_id = ?1 AND role = 'assistant' AND active = 1
           AND json_extract(details, '$.usage') IS NOT NULL
         ORDER BY timestamp, id LIMIT 1",
        [chat_id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|n| u64::try_from(n).ok())
}

/// The context window a Claude model id gets when Claude Code has not reported one for the chat
/// ([`chat_window`]): a million tokens for current Sonnet and Opus (and the aliases and default,
/// which name them), for Haiku from generation 5 on, and for any id that asks for the longer window
/// (`[1m]`); two hundred thousand for ids of generation 4 or older. These are the figures the
/// binary itself reports for those models.
pub fn claude_window(model_id: &str) -> u64 {
    let id = model_id.to_ascii_lowercase();
    if id.contains("[1m]") {
        return 1_000_000;
    }
    // The generation is the first number in the id: `claude-opus-4-5`, `claude-3-7-sonnet`.
    let generation = id
        .split(['-', '.', '_'])
        .find_map(|part| part.parse::<u32>().ok().filter(|n| *n < 100));
    if generation.is_some_and(|g| g <= 4) {
        200_000
    } else {
        1_000_000
    }
}

/// The context window Claude Code last reported in this chat for `model_id` (the chat's model
/// setting as it stood for that turn, `default` when it had none). `None` when no turn under that
/// setting reported one.
pub fn reported_window(tx: &Transaction<'_>, chat_id: &str, model_id: &str) -> Option<u64> {
    tx.query_row(
        "SELECT context_window FROM chat_turn_usage
         WHERE chat_id = ?1 AND model = ?2 AND context_window > 0
         ORDER BY timestamp DESC, rowid DESC LIMIT 1",
        [chat_id, model_id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|w| u64::try_from(w).ok())
}

/// The window a Claude chat runs in on `model_id`: the one Claude Code reported for it in this
/// chat when there is one, otherwise Helm's working figure ([`claude_window`]).
pub fn chat_window(tx: &Transaction<'_>, chat_id: &str, model_id: &str) -> u64 {
    reported_window(tx, chat_id, model_id).unwrap_or_else(|| claude_window(model_id))
}

/// Whether a model switch shrinks the box past what the chat holds: the target window is known,
/// smaller than the window the chat runs in now, and smaller than `context` (the measured size of
/// the conversation). A same-size or bigger target never refuses: the conversation already lives
/// at that size, and a real overflow is for the compaction that runs during the turn. When the
/// current window is not known (a local server that does not report one) the chat is not known to
/// be moving to a smaller box, so only the plain measure applies: the target is refused when the
/// conversation is already bigger than it.
pub fn switch_shrinks_past(current: Option<u64>, target: u64, context: u64) -> bool {
    context > target && current.is_none_or(|c| target < c)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The model-switch size rule: only a move to a strictly smaller window than the chat's own,
    /// and one the conversation does not fit, is refused.
    #[test]
    fn a_switch_is_refused_only_when_it_shrinks_the_box_past_the_conversation() {
        let (claude, million, small) = (Some(200_000), Some(1_000_000), 65_536);
        // (current window, target window, measured context, refused)
        let table = [
            // Sonnet to Opus at 203k: same window, goes through.
            (claude, 200_000, 203_000, false),
            // Claude 200k to a small local window at 150k: refused.
            (claude, small, 150_000, true),
            // The same, but the conversation fits the small window.
            (claude, small, 60_000, false),
            // A small local model back to Claude: bigger box, goes through.
            (Some(small), 200_000, 70_000, false),
            // Same model: same window.
            (Some(small), small, 70_000, false),
            // One million down to 200k with 300k held: refused; with 150k held it fits.
            (million, 200_000, 300_000, true),
            (million, 200_000, 150_000, false),
            // Up to the million window is always fine.
            (claude, 1_000_000, 203_000, false),
            // Current window unknown: only the plain measure applies.
            (None, 200_000, 203_000, true),
            (None, 200_000, 150_000, false),
        ];
        for (current, target, context, refused) in table {
            assert_eq!(
                switch_shrinks_past(current, target, context),
                refused,
                "from {current:?} to {target} holding {context}"
            );
        }
    }

    #[test]
    fn the_working_window_rule_reads_the_model_id() {
        // (model id, window)
        let table = [
            ("claude-fable-5.5[1m]", 1_000_000),
            ("Claude-Opus-9.9[1M]", 1_000_000),
            ("claude-sonnet-4-5[1m]", 1_000_000),
            // Current Sonnet and Opus, by id or alias, and the default that names one of them.
            ("claude-fable-5.5", 1_000_000),
            ("claude-opus-5-5", 1_000_000),
            ("claude-sonnet-5-5", 1_000_000),
            ("opus", 1_000_000),
            ("sonnet", 1_000_000),
            ("default", 1_000_000),
            ("", 1_000_000),
            ("haiku", 1_000_000),
            ("claude-haiku-5-5", 1_000_000),
            // The older generations.
            ("claude-haiku-4-5-20251001", 200_000),
            ("claude-opus-4-6", 200_000),
            ("claude-sonnet-4-5-20250929", 200_000),
            ("claude-3-7-sonnet-20250219", 200_000),
        ];
        for (id, window) in table {
            assert_eq!(claude_window(id), window, "{id}");
        }
    }

    /// The window Claude Code reported for the chat's model wins over the working figure; a turn
    /// under another model setting, another chat, or no report at all leaves the figure in place.
    #[test]
    fn the_reported_window_wins_for_the_model_it_was_reported_for() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE chat_turn_usage (chat_id TEXT, timestamp INTEGER, model TEXT,
                                           context_window INTEGER);
             INSERT INTO chat_turn_usage VALUES
               ('a', 1, 'opus', 1000000),
               ('a', 2, 'opus', 400000),
               ('a', 3, 'haiku', NULL),
               ('b', 1, 'sonnet', 300000);",
        )
        .unwrap();
        let tx = conn.transaction().unwrap();
        // (chat, model setting, window)
        let table = [
            ("a", "opus", 400_000),
            ("a", "haiku", 1_000_000),
            ("a", "sonnet", 1_000_000),
            ("b", "sonnet", 300_000),
            ("c", "default", 1_000_000),
        ];
        for (chat, model, window) in table {
            assert_eq!(chat_window(&tx, chat, model), window, "{chat} {model}");
        }
    }
}
