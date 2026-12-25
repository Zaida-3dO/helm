//! Schedules: saved prompts sent into a chat on a timer, or reminders shown to the user.
//!
//! - They run only while the app is open and awake.
//! - Runs missed meanwhile coalesce into one.
//! - A busy chat makes the run wait; it is claimed once the chat is idle.
//! - A prompt goes to an existing chat or to a fresh chat started in a project for each run. A
//!   reminder sends nothing: it posts a note the user sees in the app and dismisses.
//! - They are sent through `helm_chats::submit::host_send` with origin `schedule`, under a
//!   fixed submission id per (schedule, slot). Never through `chat_send`: that records the send as
//!   the user's own.
//! - A schedule can finish by itself: at an end time, after a number of runs, when a check program
//!   exits with 0, or when the chat that did a run says its condition in words is met. A finished
//!   schedule keeps the state `completed` with a reason, never fires again, and can be reopened.
//!
//! | Module | What |
//! |---|---|
//! | [`types`] | the shapes shared with the UI |
//! | [`timing`] | once / every N seconds / weekly next-run maths over an injectable timezone |
//! | [`store`] | the tables, create / update / cancel, the claim, recovery |
//! | [`scheduler`] | the 5 s tick, the prompt framing and the send |
//! | `follow` | what became of a run after it was sent |
//! | [`check`] | running a schedule's check program: split, vetted, timed, judged by its exit code |
//! | [`settings_key`] | the check programs as a setting a chat may remove but only stages to set |
//! | [`templates`] | the 30-minute check-in and the noon digest, off until enabled |
//! | `ops` | `schedule_list`, `schedule_runs`, `schedule_create`, `schedule_update`, `schedule_cancel`, `schedule_end`, `schedule_reopen`, `reminder_list`, `reminder_dismiss` |
//! | [`bindings`] | generated TypeScript in `ui/src/api/generated/schedules/` |

pub mod bindings;
pub mod check;
mod follow;
mod ops;
pub mod scheduler;
pub mod settings_key;
pub mod store;
pub mod templates;
pub mod timing;
pub mod types;

pub use ops::register_ops;
pub use scheduler::{EvictPictures, SchedulesService, Sender, SourcePick};
pub use types::*;

use helm_core::db::Database;
use helm_ipc::{EventSink, Services};
use std::sync::Arc;

pub fn register_migrations(reg: &mut helm_core::db::MigrationRegistry) {
    reg.initializer("schedules", store::init);
}

/// The shared [`SchedulesService`], and the tick when the chat runtime is there to send through.
pub fn register_services(services: &mut Services, events: &Arc<dyn EventSink>) {
    let Some(db) = services.get::<Database>() else {
        return;
    };
    let runtime = services.get::<helm_chats::ChatRuntime>();
    // The local models are installed on the runtime after this runs, so the pick looks them up
    // each time it is asked.
    let source_pick: Option<SourcePick> = runtime.clone().map(|rt| {
        Arc::new(move || {
            helm_chats::local::new_chat_pick(&rt, helm_chats::types::ChatSource::Schedules, None)
        }) as SourcePick
    });
    let evict_pictures: Option<EvictPictures> = runtime
        .clone()
        .map(|rt| Arc::new(move || helm_chats::pictures::evict(&rt)) as EvictPictures);
    let svc = Arc::new(SchedulesService {
        db: db.clone(),
        zone: Arc::new(timing::LocalZone),
        events: events.clone(),
        clock: services.get::<helm_chats::clock::Clock>(),
        gates: services.get::<helm_chats::seams::ProjectGates>(),
        source_pick,
        evict_pictures,
    });
    services.insert(svc.clone());
    match runtime {
        Some(rt) => {
            scheduler::recover(&db);
            scheduler::start(svc, (*rt).clone());
        }
        None => log::warn!("schedules: no chat runtime, so nothing will fire"),
    }
}

#[cfg(test)]
mod tests;
