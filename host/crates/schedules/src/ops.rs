//! The schedules `api` ops.
//!
//! | op | class | args to result |
//! |---|---|---|
//! | `schedule_list` | blocking | `{includeInactive?}` to [`ScheduleList`] (schedules newest first, the templates, the host clock) |
//! | `schedule_runs` | blocking | `{scheduleId}` to [`RunList`] (the newest 20 receipts) |
//! | `schedule_create` | maintenance | `{requestId, title, message, timing, kind?, destination?, chatId?, projectId?, createdByChat?, madeInChat?, template?}` to [`Schedule`]; repeating a request id returns the saved schedule |
//! | `schedule_update` | maintenance | `{scheduleId, revision, title?, message?, timing?, kind?, destination?, chatId?, projectId?, paused?, madeInChat?}` to [`Schedule`] |
//! | `schedule_cancel` | maintenance | `{scheduleId, revision}` to [`Schedule`] |
//! | `schedule_end` | maintenance | `{scheduleId, reason?}` to [`Schedule`]; finishes the schedule (the agent's own call) |
//! | `schedule_reopen` | maintenance | `{scheduleId, revision}` to [`Reopened`]; Undo of an ending |
//!
//! `schedule_create` and `schedule_update` also take the ways a schedule ends by itself: `endAt`,
//! `maxRuns`, `endScript` (a check program) and `endWords` (a condition in words); on update, null clears one.
//! Both also take `models` (`[{model, effort?}]`, the models a new-chat schedule opens on; an empty
//! list on update clears it), `muted` (its new chats start muted) and `script` (the program of a `script` schedule; null clears it).
//!
//! | `reminder_list` | blocking | `{}` to [`ReminderList`] (reminders that came due and are not dismissed) |
//! | `reminder_dismiss` | maintenance | `{reminderId?}` (all of them when absent) to `{dismissed}` |
//!
//! Every change emits the `schedules` event; the pane re-reads on it.

use crate::scheduler::SchedulesService;
use crate::store::{self, NewSchedule, Update};
use crate::templates;
use crate::types::*;
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListArgs {
    #[serde(default)]
    include_inactive: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunsArgs {
    schedule_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateArgs {
    request_id: String,
    title: String,
    message: String,
    /// What the schedule does and why. The schedule tools require it; the op takes one made
    /// before the field (or a ready-made one) without.
    #[serde(default)]
    description: Option<String>,
    timing: Timing,
    #[serde(default)]
    kind: ScheduleKind,
    #[serde(default)]
    destination: Destination,
    #[serde(default)]
    chat_id: String,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    board_id: Option<String>,
    #[serde(default)]
    created_by_chat: Option<String>,
    /// The chat whose agent is making the schedule; absent from the window.
    #[serde(default)]
    made_in_chat: Option<String>,
    #[serde(default)]
    models: Vec<ModelChoice>,
    #[serde(default)]
    muted: bool,
    #[serde(default)]
    script: Option<String>,
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    end_at: Option<i64>,
    #[serde(default)]
    max_runs: Option<u32>,
    #[serde(default)]
    end_script: Option<String>,
    #[serde(default)]
    end_words: Option<String>,
}

/// A field where absent leaves the value, null clears it and a value sets it.
fn set_or_clear<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateArgs {
    schedule_id: String,
    revision: i64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    message: Option<String>,
    /// `None` leaves it, null or an empty text takes it away, a value sets it.
    #[serde(default, deserialize_with = "set_or_clear")]
    description: Option<Option<String>>,
    #[serde(default)]
    timing: Option<Timing>,
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(default)]
    kind: Option<ScheduleKind>,
    #[serde(default)]
    destination: Option<Destination>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default, deserialize_with = "set_or_clear")]
    board_id: Option<Option<String>>,
    #[serde(default)]
    created_by_chat: Option<String>,
    /// The chat whose agent is making the change; absent from the window.
    #[serde(default)]
    made_in_chat: Option<String>,
    #[serde(default)]
    paused: Option<bool>,
    #[serde(default)]
    models: Option<Vec<ModelChoice>>,
    #[serde(default)]
    muted: Option<bool>,
    #[serde(default, deserialize_with = "set_or_clear")]
    script: Option<Option<String>>,
    #[serde(default, deserialize_with = "set_or_clear")]
    end_at: Option<Option<i64>>,
    #[serde(default, deserialize_with = "set_or_clear")]
    max_runs: Option<Option<u32>>,
    #[serde(default, deserialize_with = "set_or_clear")]
    end_script: Option<Option<String>>,
    #[serde(default, deserialize_with = "set_or_clear")]
    end_words: Option<Option<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EndArgs {
    schedule_id: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DismissArgs {
    #[serde(default)]
    reminder_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CancelArgs {
    schedule_id: String,
    revision: i64,
}

fn parse<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T, ApiError> {
    serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))
}

fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("schedule_list", OpClass::Blocking, list)
        .blocking("schedule_runs", OpClass::Blocking, runs)
        .blocking("schedule_create", OpClass::Maintenance, create)
        .blocking("schedule_update", OpClass::Maintenance, update)
        .blocking("schedule_cancel", OpClass::Maintenance, cancel)
        .blocking("schedule_end", OpClass::Maintenance, end)
        .blocking("schedule_reopen", OpClass::Maintenance, reopen)
        .blocking("reminder_list", OpClass::Blocking, reminder_list)
        .blocking("reminder_dismiss", OpClass::Maintenance, reminder_dismiss);
}

fn list(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ListArgs = parse(args)?;
    let svc = ctx.services.need::<SchedulesService>()?;
    let schedules = svc.db.snapshot(|tx| store::list(tx, a.include_inactive))?;
    to_value(&ScheduleList {
        schedules,
        templates: templates::templates(),
        now: helm_core::now_ms(),
    })
}

fn runs(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: RunsArgs = parse(args)?;
    let svc = ctx.services.need::<SchedulesService>()?;
    let runs = svc.db.snapshot(|tx| store::runs(tx, &a.schedule_id))?;
    to_value(&RunList { runs })
}

/// A schedule that starts new chats is refused up front for a closed project, or for a board that
/// takes no chats, as it would be when it fires. `board` is the one the schedule ends up with;
/// `picked` says that this very change names it.
fn refuse_closed_project(
    svc: &SchedulesService,
    project: Option<&str>,
    board: Option<&str>,
    picked: bool,
) -> Result<(), ApiError> {
    let (unusable, closed) = svc
        .db
        .snapshot(|tx| {
            let unusable = match board.filter(|_| picked) {
                Some(b) => !crate::scheduler::board_open(svc, tx, b)?,
                None => false,
            };
            let closed = match project {
                Some(p) => crate::scheduler::closed_without_board(svc, tx, p, board)?,
                None => false,
            };
            Ok::<_, rusqlite::Error>((unusable, closed))
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;
    if unusable {
        return Err(ApiError::bad_args(
            "No chat can be shown there: boardId is a board project's id, and the project must be open.",
        ));
    }
    if closed {
        return Err(ApiError::new("refused", helm_chats::seams::CLOSED_PROJECT));
    }
    Ok(())
}

/// A board id as sent: a blank one is none.
fn board_arg(b: Option<String>) -> Option<String> {
    b.map(|b| b.trim().to_owned()).filter(|b| !b.is_empty())
}

fn create(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: CreateArgs = parse(args)?;
    if let Some(t) = &a.template {
        if templates::by_id(t).is_none() {
            return Err(ApiError::bad_args("That template does not exist."));
        }
    }
    let svc = ctx.services.need::<SchedulesService>()?;
    let board_id = board_arg(a.board_id);
    refuse_closed_project(&svc, a.project_id.as_deref(), board_id.as_deref(), true)?;
    let now = helm_core::now_ms();
    let s = svc.db.write(|tx| {
        let unasked = match &a.made_in_chat {
            Some(chat) => !store::person_asked(tx, chat)?,
            None => false,
        };
        store::create(
            tx,
            svc.zone.as_ref(),
            now,
            NewSchedule {
                request_id: a.request_id,
                definition: Definition {
                    title: a.title,
                    message: a.message,
                    description: a.description,
                    timing: a.timing,
                    kind: a.kind,
                    destination: a.destination,
                    chat_id: a.chat_id,
                    project_id: a.project_id,
                    board_id,
                    created_by_chat: a.created_by_chat,
                    unasked,
                    models: a.models,
                    muted: a.muted,
                    script: a.script,
                    template: a.template,
                    end_at: a.end_at,
                    max_runs: a.max_runs,
                    end_script: a.end_script,
                    end_words: a.end_words,
                },
            },
        )
    })?;
    svc.changed();
    to_value(&s)
}

fn update(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: UpdateArgs = parse(args)?;
    let svc = ctx.services.need::<SchedulesService>()?;
    let board_id = a.board_id.map(board_arg);
    let stored = svc.db.snapshot(|tx| store::board_of(tx, &a.schedule_id))?;
    // The editor sends the project along with every change: only another one is a choice.
    let chosen = board_id.as_ref().is_some_and(|b| *b != stored);
    let board = board_id.clone().unwrap_or(stored);
    refuse_closed_project(&svc, a.project_id.as_deref(), board.as_deref(), chosen)?;
    let now = helm_core::now_ms();
    // What it sends, where and how often: the things a person asks for.
    let rewrites = a.message.is_some()
        || a.timing.is_some()
        || a.chat_id.is_some()
        || a.kind.is_some()
        || a.destination.is_some()
        || a.project_id.is_some();
    let s = svc.db.write(|tx| {
        let unasked = match &a.made_in_chat {
            Some(chat) if rewrites => Some(!store::person_asked(tx, chat)?),
            Some(_) => None,
            // A person who saves its words in the window has asked for them.
            None => a.message.is_some().then_some(false),
        };
        store::update(
            tx,
            svc.zone.as_ref(),
            now,
            &a.schedule_id,
            a.revision,
            Update {
                title: a.title,
                message: a.message,
                description: a.description,
                timing: a.timing,
                chat_id: a.chat_id,
                kind: a.kind,
                destination: a.destination,
                project_id: a.project_id,
                board_id,
                created_by_chat: a.created_by_chat,
                unasked,
                paused: a.paused,
                models: a.models,
                muted: a.muted,
                script: a.script,
                end_at: a.end_at,
                max_runs: a.max_runs,
                end_script: a.end_script,
                end_words: a.end_words,
            },
        )
    })?;
    svc.changed();
    to_value(&s)
}

fn cancel(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: CancelArgs = parse(args)?;
    let svc = ctx.services.need::<SchedulesService>()?;
    let s = svc
        .db
        .write(|tx| store::cancel(tx, &a.schedule_id, a.revision))?;
    svc.changed();
    to_value(&s)
}

fn end(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: EndArgs = parse(args)?;
    let svc = ctx.services.need::<SchedulesService>()?;
    let now = helm_core::now_ms();
    let s = svc
        .db
        .write(|tx| store::end(tx, &a.schedule_id, a.reason.as_deref(), now))?;
    svc.changed();
    to_value(&s)
}

fn reopen(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: CancelArgs = parse(args)?;
    let svc = ctx.services.need::<SchedulesService>()?;
    let now = helm_core::now_ms();
    let out = svc
        .db
        .write(|tx| store::reopen(tx, svc.zone.as_ref(), now, &a.schedule_id, a.revision))?;
    svc.changed();
    to_value(&out)
}

fn reminder_list(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    parse::<NoArgs>(args)?;
    let svc = ctx.services.need::<SchedulesService>()?;
    let reminders = svc.db.snapshot(store::reminders)?;
    to_value(&ReminderList { reminders })
}

fn reminder_dismiss(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: DismissArgs = parse(args)?;
    let svc = ctx.services.need::<SchedulesService>()?;
    let n = svc
        .db
        .write(|tx| store::dismiss_reminders(tx, a.reminder_id.as_deref()))?;
    if n > 0 {
        svc.changed();
    }
    Ok(serde_json::json!({"dismissed": n}))
}
