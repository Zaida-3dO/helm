//! A chat's helpers are asked to wind up before the chat goes.
//!
//! The agents a chat starts run inside its worker, so closing the worker ends them wherever they
//! are: half an edit, an uncommitted branch, a report nobody reads. Before an archive or a roll
//! over, the chat is asked to bring them to a safe point and collect what they have. The wait is
//! bounded ([`WAIT`]): past it the chat goes anyway, and what was cut off is named.
//!
//! Shell commands left running in the background are not waited for. A dev server never ends, and
//! a chat that is leaving no longer needs one; a roll over names them for the new chat instead.

use crate::runtime::ChatRuntime;
use crate::submit::HostSend;
use crate::types::{ContextKind, MessageKind, SubagentStatus, SubmissionOrigin};
use helm_ipc::OpCtx;
use serde_json::json;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// How long helpers get to reach a safe point.
pub(crate) const WAIT: Duration = Duration::from_secs(10 * 60);
const POLL: Duration = Duration::from_secs(1);
const QUIET_LOOKS: u32 = 5;

/// What a chat that archives another is told when that one is still winding up.
pub(crate) const PENDING: &str = "That chat has helpers still working. It was asked to stop them at a safe point, and it is archived when they have, or after 10 minutes at most. Archive it again to do it now.";

/// Chats that are archived once their helpers have wound up. Kept beside the chat as well
/// (`chat_activity.leaving_since`), so a restart in between finishes the archive ([`finish`]).
static LEAVING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// The chat's running helpers, by what each was asked to do.
pub(crate) fn helpers(rt: &ChatRuntime, chat: &str) -> Vec<String> {
    let Some(t) = rt.live_thread(chat) else {
        return Vec::new();
    };
    t.subagents
        .iter()
        .filter(|s| s.status == SubagentStatus::Running)
        .map(|s| {
            let what = if s.description.is_empty() {
                &s.name
            } else {
                &s.description
            };
            format!("\"{what}\"")
        })
        .collect()
}

/// What the chat is asked to do about its helpers. `then` says what follows.
pub(crate) fn request(helpers: &[String], then: &str) -> String {
    format!(
        "{} still working for you: {}. They end when this chat closes. Ask each one now to stop at the next safe point, commit or save what it has, and report what is done and what is left; stop any that cannot. Start no new work. {then}",
        match helpers.len() {
            1 => "1 helper is".to_owned(),
            n => format!("{n} helpers are"),
        },
        helpers.join(", "),
    )
}

/// Archive `chat` once its helpers have wound up. False when there is nothing to wait for,
/// or the chat is waiting already and was asked for again: archive it now.
pub(crate) fn archive_after(ctx: &OpCtx, rt: &ChatRuntime, chat: &str) -> bool {
    let working = helpers(rt, chat);
    if working.is_empty() || !LEAVING.lock().unwrap().insert(chat.to_owned()) {
        return false;
    }
    let asked = crate::submit::host_send(
        rt,
        HostSend {
            chat_id: chat,
            submission_id: &uuid::Uuid::new_v4().to_string(),
            text: &request(
                &working,
                "When they have reported, send what is left to the chat that needs it, if there is one, and end your turn with where things stand. Helm then archives this chat.",
            ),
            origin: SubmissionOrigin::App,
            page: None,
            kind: Some(MessageKind::Steer),
            wait: None,
        },
    );
    if let Err(e) = asked {
        // It cannot be asked (its model is gone, say), so there is nothing to wait for.
        log::warn!(
            "archive of {chat}: its helpers were not asked to wind up: {}",
            e.message
        );
        LEAVING.lock().unwrap().remove(chat);
        return false;
    }
    rt.add_context_row(
        chat,
        ContextKind::Notice,
        &format!(
            "This chat is archived once its helpers have stopped at a safe point, or after {} minutes at most. Archive it again to do it now, or send a message to keep it open.",
            WAIT.as_secs() / 60
        ),
    );
    let (ctx, rt, chat) = (ctx.clone(), rt.clone(), chat.to_owned());
    // From the request on: what was there before it does not keep the chat open.
    let since = helm_core::now_ms() + 1;
    note(&rt, &chat, Some(since));
    rt.handle().clone().spawn(async move {
        let keep = wait(&rt, &chat, WAIT, since).await;
        // Still marked while it archives, so that archive does not start another wait.
        if !keep {
            let (ctx, id) = (ctx, chat.clone());
            let done = tokio::task::spawn_blocking(move || {
                crate::manage::chat_archive(&ctx, json!({"chatId": id}))
            })
            .await;
            if let Ok(Err(e)) = done {
                log::warn!("archive of {chat} after its helpers: {}", e.message);
            }
        }
        note(&rt, &chat, None);
        LEAVING.lock().unwrap().remove(&chat);
    });
    true
}

fn note(rt: &ChatRuntime, chat: &str, since: Option<i64>) {
    let noted = rt.db().write(|tx| {
        tx.execute(
            "INSERT INTO chat_activity(chat_id, last_activity_at, leaving_since) VALUES (?1, ?2, ?3)
             ON CONFLICT(chat_id) DO UPDATE SET leaving_since = excluded.leaving_since",
            rusqlite::params![chat, helm_core::now_ms(), since],
        )
    });
    if let Err(e) = noted {
        log::warn!("chat {chat}: its archive is not kept over a restart: {e}");
    }
}

/// At start: Helm closed while these chats were winding up, which ended their helpers, so they are
/// archived now instead of being asked to carry on. One the user has written to since stays.
pub(crate) fn finish(rt: &ChatRuntime) {
    let leaving: Vec<(String, i64)> = rt
        .db()
        .snapshot(|tx| {
            let mut st = tx.prepare(
                "SELECT chat_id, leaving_since FROM chat_activity WHERE leaving_since IS NOT NULL",
            )?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()
        })
        .unwrap_or_default();
    for (chat, since) in leaving {
        if !crate::rollover::user_wrote_since(rt, &chat, since) {
            let done = rt
                .db()
                .write(|tx| crate::archive::archive_in_tx(tx, &chat, helm_core::now_ms()));
            match done {
                Ok(Ok(_)) => {
                    crate::submit::emit_chat(rt, &chat);
                }
                Ok(Err(e)) => log::warn!("chat {chat}: not archived after the restart: {e:?}"),
                Err(e) => log::warn!("chat {chat}: not archived after the restart: {e}"),
            }
        }
        note(rt, &chat, None);
    }
}

/// Wait until the chat and its helpers are quiet, or for `cap`. True when it stays: the user wrote
/// to it after `since`, or it is archived already. A helper's report opens the chat's next turn a
/// moment after the helper ends, so quiet means quiet for a few looks in a row.
async fn wait(rt: &ChatRuntime, chat: &str, cap: Duration, since: i64) -> bool {
    let deadline = tokio::time::Instant::now() + cap;
    let mut looks = 0;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(POLL).await;
        if crate::rollover::user_wrote_since(rt, chat, since) || archived(rt, chat) {
            return true;
        }
        let quiet = crate::rollover::settled(rt, chat) && helpers(rt, chat).is_empty();
        looks = if quiet { looks + 1 } else { 0 };
        if looks == QUIET_LOOKS {
            return false;
        }
    }
    false
}

fn archived(rt: &ChatRuntime, chat: &str) -> bool {
    rt.db()
        .snapshot(|tx| {
            tx.query_row("SELECT archived FROM chats WHERE id = ?1", [chat], |r| {
                r.get(0)
            })
        })
        .unwrap_or(true)
}
