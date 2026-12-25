//! A model Claude will not run any more.
//!
//! A chat can be set to a version that has since gone. Claude Code then ends the turn at once with
//! a sentence naming the model, or refuses the change when the model was picked in a running
//! chat. Nothing was answered and nothing was done, so the chat can move to its family's newest
//! model and the message can go again. This module reads those two answers and names the model to
//! move to; the actor does the rest, once per message.

use std::time::Duration;
use tokio::time::Instant;

/// How a turn on a refused model ends: "There's an issue with the selected model (claude-...). It
/// may not exist or you may not have access to it. ..."
const TURN_REFUSED: &str = "issue with the selected model (";

/// The model a failed turn's error says was refused.
pub(crate) fn refused_by_turn(error: &str) -> Option<&str> {
    let (before, rest) = error.trim_start().split_once(TURN_REFUSED)?;
    // The sentence itself, not some longer error that quotes it.
    if !matches!(before, "There's an " | "There\u{2019}s an ") {
        return None;
    }
    rest.split_once(')').map(|(id, _)| id)
}

/// The model Claude Code refused to change to: "Model 'claude-...' not found".
pub(crate) fn refused_by_change(error: &str) -> Option<&str> {
    let rest = error.trim_start().strip_prefix("Model '")?;
    rest.split_once("' not found").map(|(id, _)| id)
}

/// The model a chat set to `chat_model` moves to now that `refused` was refused: its family's own
/// row, which is the newest version. `None` when the refusal is about another model than the
/// chat's, when the chat is on a family's row already, and when the id names no known family.
pub(crate) fn replacement(chat_model: &str, refused: &str) -> Option<String> {
    let plain = |id: &str| {
        let id = id.trim().to_ascii_lowercase();
        id.strip_suffix("[1m]").map(str::to_owned).unwrap_or(id)
    };
    if plain(chat_model) != plain(refused) {
        return None;
    }
    crate::catalogue::family_row(chat_model)
}

/// The line the chat shows for the move; `resent` when its message went again with it.
pub(crate) fn moved_line(from: &str, to: &str, resent: bool) -> String {
    let mut line = format!(
        "{} is not available, so this chat now uses the newest {}.",
        crate::catalogue::label(from),
        crate::catalogue::row_name(to),
    );
    if resent {
        line.push_str(" The message was sent again.");
    }
    line
}

/// Whether an update leaves a start more time: what is left of `limit`, counted from `held`, the
/// moment starts were last let through. `None` when no update held anything up that recently, so
/// the limit stands as it was.
pub(crate) fn left_after_update(
    held: Option<std::time::Instant>,
    limit: Duration,
) -> Option<Duration> {
    let since = held?;
    let left = (Instant::from_std(since) + limit).saturating_duration_since(Instant::now());
    (!left.is_zero()).then_some(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_names_the_model_and_the_familys_row_replaces_it() {
        let turn = |id: &str| {
            format!("There's an issue with the selected model ({id}). It may not exist or you may not have access to it. Run --model to pick a different model.")
        };
        // (the chat's model, the model refused, the one it moves to)
        for (chat, refused, to) in [
            ("claude-opus-5-5", "claude-opus-5-5", Some("opus")),
            ("claude-opus-5-5[1m]", "claude-opus-5-5", Some("opus[1m]")),
            (
                "claude-haiku-4-5-20251001",
                "claude-haiku-4-5-20251001",
                Some("haiku"),
            ),
            (
                "claude-3-5-sonnet-20241022",
                "claude-3-5-sonnet-20241022",
                Some("sonnet"),
            ),
            // No family Helm knows, the family's own row, and a refusal of some other model.
            ("claude-nova-1", "claude-nova-1", None),
            ("opus", "claude-opus-5-6", None),
            ("opus", "opus", None),
            ("claude-opus-5-5", "claude-haiku-5-5", None),
            // Another maker's model whose name holds a family's.
            ("acme-opus-2", "acme-opus-2", None),
        ] {
            let error = turn(refused);
            assert_eq!(refused_by_turn(&error), Some(refused));
            let error = format!("Model '{refused}' not found");
            assert_eq!(refused_by_change(&error), Some(refused));
            assert_eq!(replacement(chat, refused).as_deref(), to, "{chat}");
        }
        for other in [
            "API error",
            "Model not found",
            "The tool said: There's an issue with the selected model (claude-opus-5-5).",
            "There's an issue with the selected model",
        ] {
            assert_eq!(refused_by_turn(other), None, "{other}");
            assert_eq!(refused_by_change(other), None, "{other}");
        }
        assert_eq!(
            moved_line("claude-opus-5-5", "opus", true),
            "Opus 5.5 is not available, so this chat now uses the newest Opus. The message was sent again."
        );
    }
}
