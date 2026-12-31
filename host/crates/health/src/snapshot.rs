//! The Health snapshot: every source read on its own thread with its own time limit, so one that
//! hangs or is slow never holds the answer — it gets its own "Could not look" row. The reads are
//! the ones the Health place made before the rows moved here, each from the crate that owns it.

use crate::rows::{hub_rows, model_rows, schedule_rows, service_rows, tool_rows};
use crate::{HealthGroup, HealthSnapshot, Look, Scrub};
use helm_core::credentials::CredentialStore;
use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_hosttools::{ToolCtx, ToolError, ToolSpec};
use helm_ipc::{ApiError, OpCtx, OpRegistry, Services};
use helm_localmodels::service::LocalService;
use helm_mcp::config::McpStore;
use helm_mcp::google::active_profile;
use helm_mcp::presets::presets as all_presets;
use helm_mcp::status::McpStatusStore;
use helm_platform::Platform;
use helm_relay::client::LineHandle;
use helm_relay::config;
use helm_relay::people;
use helm_relay::sink;
use helm_relay::speaker_sink;
use helm_relay::voice_sink;
use helm_schedules::scheduler::SchedulesService;
use helm_schedules::store;
use helm_schedules::ScheduleState;
use serde_json::{json, Value};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a source may take before its row says it could not be looked at. The services look
/// runs a probe with a limit of its own (half a minute); this leaves it room to answer first.
const QUICK: Duration = Duration::from_secs(10);
const SERVICES: Duration = Duration::from_secs(35);

const TOO_LONG: &str = "The look took too long.";
const COULD_NOT_FINISH: &str = "The look could not finish.";

/// One source's read, started on its own thread of its own.
struct Pending<T> {
    rx: Receiver<Result<T, String>>,
}

fn spawn<T, F>(services: &Arc<Services>, f: F) -> Pending<T>
where
    T: Send + 'static,
    F: FnOnce(&Services) -> Result<T, String> + Send + 'static,
{
    let services = services.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f(&services));
    });
    Pending { rx }
}

/// The read's value, or why it could not be had: the source's own reason, or that it took too
/// long, or that it could not finish at all.
fn collect<T>(p: Pending<T>, start: Instant, limit: Duration) -> Look<T> {
    let left = limit.saturating_sub(start.elapsed());
    match p.rx.recv_timeout(left) {
        Ok(Ok(v)) => Look::Value(v),
        Ok(Err(why)) => Look::Why(why),
        Err(RecvTimeoutError::Timeout) => Look::Why(TOO_LONG.to_owned()),
        Err(RecvTimeoutError::Disconnected) => Look::Why(COULD_NOT_FINISH.to_owned()),
    }
}

/// The database, the profile folder and the home profile the channel reads act on — as a channel
/// op resolves them, so the snapshot reads the same files the settings pane does.
fn channel_inputs(s: &Services) -> Result<(Arc<Database>, std::path::PathBuf, String), String> {
    let profile = s.need::<Profile>().map_err(|e| e.message)?;
    let db = s.need::<Database>().map_err(|e| e.message)?;
    people::migrate(&profile.dir, &db);
    let pid = db
        .snapshot(|tx| helm_profiles::store::home(tx))
        .map_err(|e| e.to_string())?
        .map(|p| p.id)
        .ok_or_else(|| "Helm has no home profile yet.".to_owned())?;
    Ok((db, profile.dir.clone(), pid))
}

/// The whole Health place: when it was looked at, and the groups in order (the background services
/// first). Every read is its own; a source that could not be had says so in its own row. The
/// [`Scrub`] decides whether a reason that did not come from Helm goes out as it came or as the
/// fixed sentence.
pub fn snapshot(services: &Arc<Services>, scrub: Scrub) -> HealthSnapshot {
    let now = helm_core::now_ms();
    let start = Instant::now();

    // The hub line: the saved connection, what it could not be read for, and the last refusal.
    let connection = spawn(services, |s| {
        let profile = s.need::<Profile>().map_err(|e| e.message)?;
        let platform = s.need::<Platform>().map_err(|e| e.message)?;
        let creds = CredentialStore::new(
            &profile.path("credentials"),
            &profile.hash,
            platform.keychain.clone(),
        );
        let (cfg, problem) = config::effective_checked(&creds);
        let state = s
            .get::<LineHandle>()
            .map(|h| h.state().as_str())
            .unwrap_or("offline");
        let mut v = config::view(&cfg, state);
        if let Some(p) = problem {
            v.config_problem = p.reason().to_owned();
        }
        if let Some(h) = s.get::<LineHandle>() {
            v.line_refusal = h.last_refusal();
        }
        Ok(v)
    });
    let telegram = spawn(services, move |s| {
        let (db, dir, pid) = channel_inputs(s)?;
        Ok(sink::telegram_view(&db, &dir, &pid, now))
    });
    let voice = spawn(services, move |s| {
        let (db, dir, pid) = channel_inputs(s)?;
        Ok(voice_sink::voice_view(&db, &dir, &pid, now))
    });
    let speaker = spawn(services, move |s| {
        let (db, dir, pid) = channel_inputs(s)?;
        Ok(speaker_sink::speaker_view(&db, &dir, &pid))
    });
    let models = spawn(services, |s| {
        let local = s.need::<LocalService>().map_err(|e| e.message)?;
        Ok(local.view().servers)
    });
    let servers = spawn(services, |s| {
        let store = s.need::<McpStore>().map_err(|e| e.message)?;
        Ok(store.snapshot().map_err(|e| e.to_string())?.servers)
    });
    let statuses = spawn(services, |s| {
        let st = s.need::<McpStatusStore>().map_err(|e| e.message)?;
        // What the active profile's chats last said; with no profiles, the newest of any.
        let active = s.get::<Database>().and_then(|db| active_profile(&db));
        Ok(match active {
            Some(p) => st.list_for(&p),
            None => st.list(),
        })
    });
    let presets = spawn(services, |_| Ok(all_presets()));
    let schedules = spawn(services, |s| {
        let svc = s.need::<SchedulesService>().map_err(|e| e.message)?;
        svc.db
            .snapshot(|tx| store::list(tx, false))
            .map_err(|e: helm_schedules::store::SErr| ApiError::from(e).message)
    });
    // The runs of the active schedules: what failed, or what the person has to answer.
    let runs = spawn(services, |s| {
        let svc = s.need::<SchedulesService>().map_err(|e| e.message)?;
        svc.db
            .snapshot(|tx| {
                let schedules = store::list(tx, false)?;
                let mut out = Vec::new();
                for s in schedules
                    .iter()
                    .filter(|x| x.state == ScheduleState::Active)
                {
                    out.extend(store::runs(tx, &s.id)?);
                }
                Ok(out)
            })
            .map_err(|e: helm_schedules::store::SErr| ApiError::from(e).message)
    });
    let services_look = spawn(services, |s| {
        let profile = s.need::<Profile>().map_err(|e| e.message)?;
        Ok(helm_services::status(&profile.dir))
    });

    let (
        connection,
        telegram,
        voice,
        speaker,
        models,
        servers,
        statuses,
        presets,
        schedules,
        runs,
        services_look,
    ) = (
        collect(connection, start, QUICK),
        collect(telegram, start, QUICK),
        collect(voice, start, QUICK),
        collect(speaker, start, QUICK),
        collect(models, start, QUICK),
        collect(servers, start, QUICK),
        collect(statuses, start, QUICK),
        collect(presets, start, QUICK),
        collect(schedules, start, QUICK),
        collect(runs, start, QUICK),
        collect(services_look, start, SERVICES),
    );

    HealthSnapshot {
        checked_at: now,
        groups: vec![
            HealthGroup {
                id: "services".into(),
                label: "Services on this PC".into(),
                rows: service_rows(services_look, scrub),
            },
            HealthGroup {
                id: "hub".into(),
                label: "The hub".into(),
                rows: hub_rows(connection, telegram, voice, speaker, scrub),
            },
            HealthGroup {
                id: "models".into(),
                label: "Local models".into(),
                rows: model_rows(models, scrub),
            },
            HealthGroup {
                id: "tools".into(),
                label: "Tool servers".into(),
                rows: tool_rows(servers, statuses, presets, scrub),
            },
            HealthGroup {
                id: "schedules".into(),
                label: "Schedules".into(),
                rows: schedule_rows(schedules, runs, now, scrub),
            },
        ],
    }
}

/// The `health_get` op: the snapshot as the Health place draws it, on the user's own PC, with the
/// words as they came.
fn health_get(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let snap = snapshot(&ctx.services, Scrub::Keep);
    serde_json::to_value(snap).map_err(|e| ApiError::internal(e.to_string()))
}

fn obj(properties: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required })
}

/// The `app_health` tool: the same rows, for a reader outside the window. Read-only: it starts
/// nothing, wakes no model and asks no server the Health page would not ask. A reason that did not
/// come from Helm is replaced by the fixed sentence, so nothing private leaves the PC.
fn app_health(ctx: &ToolCtx, _args: Value) -> Result<Value, ToolError> {
    let snap = snapshot(&ctx.services, Scrub::Fixed);
    serde_json::to_value(snap).map_err(|e| ToolError::maybe(e.to_string()))
}

pub fn register_ops(reg: &mut OpRegistry) {
    // Heavy like the services look it carries: one of the two inspection permits.
    reg.blocking("health_get", helm_ipc::OpClass::Heavy, health_get);
}

pub fn register_host_tools(r: &mut helm_hosttools::HostToolRegistry) {
    r.blocking(
        ToolSpec::read(
            "app_health",
            "The Health page's rows, made on this PC and read-only: the hub line and its channels, \
             the local model servers, the tool servers, the schedules and this PC's background \
             services, each saying what is wrong and what to do. A source that could not be read \
             says so in its own row; a reason that did not come from Helm is not shown. It starts \
             nothing and wakes no model.",
            obj(json!({}), &[]),
        )
        .guidelines(
            "No arguments. The answer is {checkedAt, groups: [{id, label, rows: [{id, icon, title, \
             sub, meta, tone, off, pane}]}]}; the background services are the first group. Times \
             are Unix milliseconds, so write them in your own clock. A row's `meta` is the state \
             word and `tone` its colour; `pane` names the Settings pane that fixes it.",
        ),
        app_health,
    );
}
