//! The read-only plan-usage meter.
//!
//! Plan usage comes **only** from the unmodified claude binary: the `get_usage` control request
//! (no model call, read by `helpers/usage`) and the `rate_limit_event` lines chats already see.
//! Helm never reads a credential store and never calls an OAuth endpoint (CLAUDE.md hard rule 2).
//!
//! | Module | What |
//! |---|---|
//! | [`types`] | the reading, readiness and snapshot shapes shared with the UI |
//! | [`store`] | newer-wins-per-window merging, staleness and the persisted last reading |
//! | [`service`] | the cadence (launch, 10 min while visible, Refresh; 60 s floor) and readiness |
//! | [`helper`] | starting `helpers/usage` |
//! | [`summary`] | the `app_usage_summary` host tool: tokens and cost by model, day and chat, the meter's plan windows, and one chat's share, context size and tree |
//! | [`prices`] | what local tokens would have cost on Claude, in one small price table |
//! | [`lines`] | the `plan_usage` worker line, through the host-tools registry |
//! | `clock` | the meter's own schedule, asking a running chat first, and telling the chats when a window opens |
//! | [`refusal`] | reading "You've hit your … limit" |
//! | `ops` | `usage_get`, `usage_refresh`, `usage_cost` and `chat_context` |
//! | [`bindings`] | generated TypeScript in `ui/src/api/generated/usage/` |
//!
//! What the wire does and does not say is in `NOTES.md` (US6).

pub mod bindings;
mod clock;
pub mod helper;
pub mod lines;
mod ops;
pub mod refusal;
pub mod prices;
pub mod service;
pub mod store;
pub mod summary;
pub mod types;

pub use clock::start;
pub use lines::register_worker_lines;
pub use ops::register_ops;
pub use prices::CompareChoice;
pub use service::{ControlAnswer, PlanReader, UsageService};
pub use summary::register_host_tools;
pub use types::*;

use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_ipc::{EventSink, Services};
use std::sync::Arc;

pub fn register_migrations(reg: &mut helm_core::db::MigrationRegistry) {
    reg.initializer("plan-usage", store::init);
}

/// The shared [`UsageService`], reading through the app's helper.
pub fn register_services(services: &mut Services, events: &Arc<dyn EventSink>) {
    let (Some(db), Some(profile)) = (services.get::<Database>(), services.get::<Profile>()) else {
        return;
    };
    let reader = Arc::new(clock::LiveFirst {
        chats: std::sync::OnceLock::new(),
        own: helper::ProcessReader::new(profile.path(""), cfg!(debug_assertions)),
    });
    services.insert(reader.clone());
    services.insert(Arc::new(UsageService::new(db, events.clone(), reader)));
}
