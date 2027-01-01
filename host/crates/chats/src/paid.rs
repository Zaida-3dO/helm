//! Who may make a pay-as-you-go model work. Each answer of one is billed to the person, so work
//! the person did not ask for themselves needs their switch ("Chats may use paid models without
//! asking", in Settings > Pay as you go). Two questions are answered here, for every path:
//!
//! - [`may_pick`]: a chat's tool is about to put work on such a model (a new chat, a change of
//!   model, a roll over, a fork).
//! - [`may_send`]: a message reaches a chat that is already on one. What the person writes goes
//!   through, and so do Helm's notes about the chat's own work: the person chose the model for
//!   that work. A schedule and a message from another chat start work of their own, so they need
//!   the switch. A helper of the chat (any depth below it) reports back freely.
//!
//! The monthly limit holds for all of it and is kept elsewhere, where the money is counted.

use crate::runtime::ChatRuntime;
use crate::types::SubmissionOrigin;
use helm_ipc::ApiError;
use rusqlite::OptionalExtension;

/// The setting a refusal names, and the change that turns it on.
const SWITCH: &str = "call app_stage_settings with changes {\"payAsYouGo\": {\"chatsMayUse\": true}} and a reason, and the user clicks Approve on one card; then this call works";

/// Why a chat cannot be made on or moved to a model whose server is not set up.
pub(crate) fn not_set_up(server: &str) -> &'static str {
    if server == crate::local::PAID_PROVIDER {
        "No OpenRouter key is saved, so that model cannot be used yet. It is typed in Settings > Pay as you go; app_stage_settings with changes {\"credentials\": {\"for\": \"payg\"}} opens that page."
    } else {
        "That local model server is not set up. Add it in Settings > Local models."
    }
}

fn allowed(rt: &ChatRuntime) -> bool {
    rt.local_models().is_some_and(|l| l.chats_may_pay())
}

/// Whether a chat's tool may put work on `model`. The refusal names the exact next call.
pub(crate) fn may_pick(rt: &ChatRuntime, model: Option<&str>) -> Result<(), String> {
    if !model.is_some_and(crate::local::is_paid_model) || allowed(rt) {
        return Ok(());
    }
    Err(format!(
        "Each answer of that model costs the user money, and chats may not start paid work by themselves yet. To change that, {SWITCH}. Or name a Claude model or a local one."
    ))
}

/// Whether a message of `origin` may reach `chat_id`, when that chat runs on a pay-as-you-go
/// model. `sender` is the chat that sends it, when one does.
pub fn may_send(
    rt: &ChatRuntime,
    chat_id: &str,
    origin: SubmissionOrigin,
    sender: Option<&str>,
) -> Result<(), ApiError> {
    if !matches!(
        origin,
        SubmissionOrigin::Schedule | SubmissionOrigin::OtherChat
    ) {
        return Ok(());
    }
    let (paid, below) = rt
        .db()
        .snapshot(|tx| {
            let paid = tx
                .query_row(
                    "SELECT COALESCE(provider, '') = ?2 FROM chats WHERE id = ?1",
                    [chat_id, crate::local::PAID_PROVIDER],
                    |r| r.get::<_, bool>(0),
                )
                .optional()?
                .unwrap_or(false);
            let below = match sender {
                Some(s) if paid => is_below(tx, s, chat_id)?,
                _ => false,
            };
            Ok::<_, rusqlite::Error>((paid, below))
        })
        .map_err(crate::ops::sql)?;
    if !paid || below || allowed(rt) {
        return Ok(());
    }
    Err(ApiError::new(
        "refused",
        format!(
            "That chat runs on a pay-as-you-go model, so each message to it costs the user money, and {} may not start paid work yet. Nothing was sent. To change that, {SWITCH}.",
            if origin == SubmissionOrigin::Schedule {
                "schedules"
            } else {
                "other chats"
            }
        ),
    ))
}

/// Whether `chat` was started under `top`, at any depth.
fn is_below(tx: &rusqlite::Connection, chat: &str, top: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "WITH RECURSIVE up(id) AS (
             SELECT ?1
             UNION
             SELECT COALESCE(c.parent_chat_id, e.parent_chat_id)
             FROM up JOIN chats c ON c.id = up.id
             LEFT JOIN chat_parents_elsewhere e ON e.chat_id = c.id
         )
         SELECT ?1 <> ?2 AND EXISTS (SELECT 1 FROM up WHERE id = ?2)",
        [chat, top],
        |r| r.get(0),
    )
}
