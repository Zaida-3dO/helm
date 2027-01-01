//! The model a small job around a chat asks: its title, and the rest of the sentence being typed.
//!
//! - Claude's small model, through the person's own sign-in. That is the helper's own default, so
//!   the job names no model.
//! - A local model when Claude's limit is reached: one that is loaded and idle, or, for a title
//!   (nobody waits for it), one Helm can load beside what is on the graphics card. A title and
//!   offered names also go to it when Claude could not make them.
//! - A chat on a local model server keeps its words on this PC as far as it can: its draft never
//!   goes to Claude, and its title gives Claude the one message it is made from and nothing else.
//! - With neither, the job is not run ([`Miss::NoModel`]).

use crate::runtime::Shared;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};

/// Which small job asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Small {
    Title,
    /// Names offered to a person who asked for them and is waiting.
    Names,
    Draft,
}

/// Why a small job gave nothing.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    /// No model could be asked now.
    NoModel(String),
    /// The model that was asked gave no answer.
    Failed(String),
}

impl Miss {
    pub(crate) fn why(self) -> String {
        match self {
            Self::NoModel(why) | Self::Failed(why) => why,
        }
    }
}

/// A title job holds one message only: no later request, no recent excerpts, none of the
/// person's other titles and not the chat's current title (which may be one the person typed).
fn first_message_only(job: &mut Value) {
    if let Some(o) = job.as_object_mut() {
        for k in [
            "latest",
            "recent",
            "siblingTitles",
            "profileTitles",
            "currentTitle",
        ] {
            o.remove(k);
        }
    }
}

/// Put a local model on the job: its server's address, its key (which the spawner moves into the
/// helper's environment) and its limits.
pub(crate) fn on_local(sh: &Shared, kind: Small, job: &mut Value) -> Result<(), String> {
    let local = sh.local.get().cloned().ok_or("no local model is set up")?;
    let (server, model) = local
        .small_job_model(kind == Small::Title)
        .ok_or("no local model is ready")?;
    let s = local.server(&server, &model, None)?;
    job["model"] = json!(model);
    job["localBaseUrl"] = json!(s.base_url);
    job["localKey"] = json!(s.key);
    if let Some(n) = s.context_tokens {
        job["localContextTokens"] = json!(n);
    }
    if let Some(n) = s.max_output_tokens {
        job["localMaxOutputTokens"] = json!(n);
    }
    Ok(())
}

/// Whether `chat_id` runs on a local model server, so its words stay on this machine; `None` when
/// there is no such chat.
pub fn on_local_model(tx: &rusqlite::Connection, chat_id: &str) -> rusqlite::Result<Option<bool>> {
    tx.query_row(
        &format!(
            "SELECT {} FROM chats WHERE id = ?1",
            crate::local::uses_card_sql("provider")
        ),
        [chat_id],
        |r| r.get(0),
    )
    .optional()
}

/// Blocking. Run one small job for a chat on the first model that can take it.
pub(crate) fn ask<T>(
    sh: &Shared,
    chat_id: &str,
    kind: Small,
    mut job: Value,
    run: impl Fn(&Value) -> Result<T, String>,
) -> Result<T, Miss> {
    let is_local: bool = sh
        .db
        .snapshot(|tx| on_local_model(tx, chat_id))
        .map_err(|_| Miss::NoModel("the chat could not be read".into()))?
        .unwrap_or(false);
    let mut failed = None;
    if !(is_local && kind == Small::Draft)
        && helm_core::plan_limits::claude_shut(&sh.db, helm_core::now_ms()).is_none()
    {
        let mut on_claude = job.clone();
        if is_local {
            first_message_only(&mut on_claude);
        }
        match run(&on_claude) {
            Ok(t) => return Ok(t),
            // The person is typing: a second try would come too late.
            Err(why) if kind == Small::Draft => return Err(Miss::Failed(why)),
            Err(why) => failed = Some(why),
        }
    }
    if let Err(why) = on_local(sh, kind, &mut job) {
        return Err(match failed {
            Some(claude) => Miss::Failed(claude),
            None => Miss::NoModel(why),
        });
    }
    if let Some(claude) = failed {
        log::info!("chat {chat_id}: Claude made no title ({claude}); asking a local model");
    }
    run(&job).map_err(Miss::Failed)
}
