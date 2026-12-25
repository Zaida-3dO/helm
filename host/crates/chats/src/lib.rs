//! Helm chats: one Claude Code chat end to end.
//!
//! | Module | What |
//! |---|---|
//! | [`types`] | the records, op arguments and events the UI sees |
//! | [`ops`] | the chat `api` ops |
//! | [`send_behavior`] | the send-behaviour setting and its defaults |
//! | [`bindings`] | the generated TypeScript in `ui/src/api/generated/` |
//! | [`schema`] | side tables and recovery steps |
//! | [`store`] | chat rows, drafts, submissions and transcript pages |
//! | [`session_log`] | the session log, its projection and repair (`SESSION-FORMAT.md`) |
//! | [`catalogue`] | the Claude model catalogue |
//! | `model_refusal` | a model Claude no longer runs: what the refusal names and what replaces it |
//! | [`clock`] | the revision clock for UI events |
//! | [`runtime`] | the runtime service, the worker spawner seam, quit drain |
//! | `actor` | one task per chat: worker, streaming, tools, interactions, Stop, timers |
//! | [`submit`] | sends, in-flight actions, model changes, restart continuation |
//! | [`outage`] | sleep and outage lines in the transcript, and the continuation after an outage or a worker crash |
//! | [`exits`] | worker exits: the line the chat shows, the exit log, incidents and crashes |
//! | [`titles`] | automatic titles through `helpers/titles`, renames, suggestions |
//! | [`summary`] | the hover card's two-sentence summary, made on demand by a local model through `helpers/summarize` |
//! | [`toolsummary`] | the few plain words a running tool call shows in the progress lines |
//! | [`autocomplete`] | composer autocomplete through `helpers/autocomplete` |
//! | [`attachments`] | image attachments and their limits |
//! | [`message_images`], [`thumbs`] | the images in a user's bubble: the row references, `attachment_get`, and the cached thumbnails |
//! | [`outcome`] | how a turn ended: the one value a run's end is decided and kept as |
//! | [`archive`] | archive and restore inside a caller's transaction |
//! | [`attention`] | the attention summary behind the badge, tray and row marks |
//! | [`delete`] | hard delete and its batched, retried file cleanup |
//! | [`autoroll`] | the checks behind the automatic roll over at a context size |
//! | [`finished`] | finished chats (a completed report sent, then quiet) archive themselves |
//! | [`triage`] | the idle-chat check: a quiet helper says whether a chat needs you |
//! | [`edit`] | two-phase, crash-safe edit and resend |
//! | [`flags`] | the agent's own attention flag: one question for the user, per chat |
//! | [`fork`] | forks and side-chat creation |
//! | [`checkpoint`] | going back to before one of the user's messages: what it means, as a fork |
//! | [`manage`] | archive, restore, delete, unread marks and completion acks |
//! | [`seams`] | traits other crates implement (panel context, project gate, AFK, question gate) |
//! | [`remote`] | chats that run on another device: the ops that name one are answered from the mirror kept for it |
//! | [`local`] | chats on local model servers: the model id, the thinking budget and the server seam |
//! | [`pictures`] | picture chats: each message made into pictures on the host, with no worker, and the image generation seam |
//! | [`search_source`] | the searchable message text the search crate indexes |
//! | `timeline` | one log line per turn-opening send, from saved to first output |
//! | [`runtime_settings`] | Settings → Runtime: Node/Claude status, launch options, new-chat defaults |
//! | [`buildqueue`] | the build queue: features to run one after another, started by the host |

/// SQL for "this chat was addressed or snoozed, with no activity since" (`?1` is now; `c` is the
/// chat). Shared by the attention summary and the idle check, so they agree on what is set aside.
macro_rules! quiet_sql {
    () => {
        "EXISTS(SELECT 1 FROM chat_attention t WHERE t.chat_id = c.id AND ( \
             t.addressed_at >= MAX(c.updated_at, COALESCE((SELECT a.last_activity_at FROM chat_activity a WHERE a.chat_id = c.id), 0)) \
             OR (t.snoozed_until > ?1 AND t.snoozed_at >= MAX(c.updated_at, COALESCE((SELECT a.last_activity_at FROM chat_activity a WHERE a.chat_id = c.id), 0)))))"
    };
}
pub(crate) use quiet_sql;

mod actor;
pub mod advice;
pub mod archive;
pub mod attachments;
pub mod attention;
pub mod autocomplete;
pub mod autoroll;
mod background;
pub mod bindings;
pub mod buildqueue;
pub mod catalogue;
pub mod checkpoint;
pub mod childnote;
pub mod claimed;
pub mod clock;
pub mod delete;
pub mod edit;
pub mod exits;
pub mod failure;
pub mod finished;
pub mod flags;
pub mod fork;
pub mod hostcalls;
#[cfg(test)]
mod latency_tests;
pub mod local;
pub mod manage;
pub mod message_images;
mod model_refusal;
pub mod mute;
pub mod ops;
pub mod outage;
pub mod outcome;
pub mod output_save;
pub mod pictures;
pub mod queue;
pub mod queue_tools;
pub mod recovery;
pub mod remote;
pub mod rollover;
pub mod runtime;
pub mod runtime_ext;
pub mod runtime_settings;
#[cfg(test)]
mod runtime_tests;
pub mod schema;
pub mod seams;
pub mod search_source;
mod selfarchive;
pub mod send_behavior;
pub mod session_log;
pub mod shown_images;
mod spawning;
pub mod starter;
pub mod startsize;
pub mod store;
pub mod submit;
pub mod summary;
pub mod thumbs;
mod timeline;
pub mod titles;
pub mod tools;
mod toolsummary;
#[cfg(test)]
mod toolsummary_tests;
pub mod triage;
pub mod turn_usage;
pub mod types;
mod windup;

pub use hostcalls::HostSeam;
pub use ops::register_ops;
pub use output_save::FileSaver;
pub use runtime::{ChatRuntime, ChatTokenSource, ProcessSpawner, RuntimeConfig, RuntimeDrain};
pub use tools::register_host_tools;

pub fn register_migrations(reg: &mut helm_core::db::MigrationRegistry) {
    schema::register(reg);
}

/// Startup, after recovery: project any session-log entries the database is missing (a crash
/// between an append and its projection), chat by chat. A chat whose log cannot be read is logged
/// and skipped; its rows stay as they were.
pub fn reconcile_all(
    db: &helm_core::db::Database,
    profile: &helm_core::profile::Profile,
    clock: &clock::Clock,
) {
    let sessions = profile.path("sessions");
    let artifacts = profile.path("artifacts");
    let ids: Vec<String> = db
        .snapshot(|tx| {
            let mut st = tx.prepare("SELECT id FROM chats")?;
            let rows = st.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<Vec<String>>>()
        })
        .unwrap_or_default();
    // Edits a crash left staged.
    edit::recover_all(db, &profile.path(""), clock.next());
    // Files a hard delete could not remove last time.
    let n = delete::run_cleanup(db, &profile.path(""));
    if n > 0 {
        log::info!("file cleanup: {n} leftover paths settled");
    }
    for id in ids {
        if !session_log::log_path(&sessions, &id).exists() {
            continue;
        }
        match session_log::reconcile(db, &sessions, &artifacts, &id, clock.next()) {
            Ok(0) => {}
            Ok(n) => log::info!("chat {id}: projected {n} entries missing from the database"),
            Err(e) => log::error!("chat {id}: session log not readable: {e}"),
        }
    }
}
