//! AFK: spans, Windows auto-AFK and the "While you were out"
//! digest. A global "all chats" mode.
//!
//! | Module | What |
//! |---|---|
//! | [`settings`] | the AFK record, read leniently, written strictly |
//! | [`monitor`] | the pure auto-AFK decision function |
//! | [`store`] | the `afk_settings`, `afk_spans` and `afk_digests` tables |
//! | [`digest`] | the digest prompt and the delivery step |
//! | [`service`] | the change engine, the 30 s tick and digest delivery |
//! | [`signals`] | Windows lock, sleep/resume and idle, on a hidden window of its own |
//! | [`policy`] | what AFK does with a chat's asks and turns |
//! | [`texts`] | the words agents are told |
//! | `ops` | the UI-only `afk_*` ops |
//!
//! While AFK is on for all chats, running chats get a note, every new turn carries a line saying
//! so, questions get the automatic answer, plans follow the saved choice, and permission cards
//! wait for the user ([`policy`]). What AFK did is kept for the digest.
//!
//! Not built yet: one-chat mode (per-chat AFK), refusing permission cards instead of leaving
//! them waiting, the unsigned-commit authority (no wrapper on Windows), box chats, and the 5 s
//! sleep hold.

pub mod digest;
pub mod monitor;
mod ops;
pub mod policy;
pub mod service;
pub mod settings;
pub mod settings_key;
pub mod signals;
pub mod store;
pub mod texts;

pub use ops::register_ops;
pub use service::{AfkHooks, AfkService, AfkView, AskSource, DigestSender};

use helm_chats::ChatRuntime;
use helm_core::db::Database;
use helm_ipc::{EventSink, Services};
use std::sync::Arc;

pub fn register_migrations(reg: &mut helm_core::db::MigrationRegistry) {
    reg.initializer("afk", store::init);
}

/// Digests go through the chats crate's host-send path: origin App; on a running turn it is
/// handed in at the next tool boundary.
struct RuntimeSender(ChatRuntime);

impl DigestSender for RuntimeSender {
    fn send(&self, chat_id: &str, submission_id: &str, text: &str) -> Result<(), (String, String)> {
        helm_chats::submit::host_send(
            &self.0,
            helm_chats::submit::HostSend {
                chat_id,
                submission_id,
                text,
                origin: helm_chats::types::SubmissionOrigin::App,
                page: None,
                kind: None,
                wait: None,
            },
        )
        .map(|_| ())
        .map_err(|e| (e.code.to_string(), e.message))
    }
}

/// Chats waiting on the user, from the attention summary's "needs you" rows.
struct AttentionAsks(ChatRuntime);

impl AskSource for AttentionAsks {
    fn waiting(&self) -> Vec<String> {
        self.0
            .attention()
            .map(|a| a.needs_you.into_iter().map(|r| r.chat_id).collect())
            .unwrap_or_default()
    }
}

/// How AFK reaches the working chats: notes through the chats crate's host-send path (steered
/// into a running turn) and the interaction sweep.
struct RuntimeHooks(ChatRuntime);

impl AfkHooks for RuntimeHooks {
    fn busy_chats(&self) -> Vec<String> {
        self.0.busy_chats()
    }

    fn note(&self, chat_id: &str, submission_id: &str, text: &str) -> Result<(), (String, String)> {
        helm_chats::submit::host_send_afk_note(
            &self.0,
            helm_chats::submit::HostSend {
                chat_id,
                submission_id,
                text,
                origin: helm_chats::types::SubmissionOrigin::App,
                page: None,
                kind: None,
                wait: None,
            },
        )
        .map(|_| ())
        .map_err(|e| (e.code.to_string(), e.message))
    }

    fn sweep(&self) {
        self.0.afk_sweep();
    }
}

/// The shared [`AfkService`]. Needs the database and the chat runtime.
pub fn register_services(services: &mut Services, events: &Arc<dyn EventSink>) {
    let (Some(db), Some(rt)) = (services.get::<Database>(), services.get::<ChatRuntime>()) else {
        return;
    };
    let rt = (*rt).clone();
    let svc = Arc::new(AfkService::new(
        db,
        events.clone(),
        Arc::new(RuntimeSender(rt.clone())),
        Arc::new(AttentionAsks(rt.clone())),
    ));
    svc.set_hooks(Arc::new(RuntimeHooks(rt.clone())));
    rt.set_afk_policy(Arc::new(policy::ServicePolicy(svc.clone())));
    services.insert(svc);
}

/// Start auto-AFK: the Windows signal thread and the 30 s tick (which also delivers digests).
pub fn start(runtime: &ChatRuntime, services: &Services) {
    let Some(svc) = services.get::<AfkService>() else {
        return;
    };
    signals::start(svc.clone());
    runtime.handle().spawn(async move {
        let mut every = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            every.tick().await;
            let svc = svc.clone();
            let _ = tokio::task::spawn_blocking(move || {
                svc.tick(helm_core::now_ms(), signals::idle_secs())
            })
            .await;
        }
    });
}
