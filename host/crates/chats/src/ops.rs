//! The chat `api` ops.
//!
//! | op | class | args → result |
//! |---|---|---|
//! | `chat_create` | maintenance | [`ChatCreateArgs`] → [`ChatRecord`] (optional `projectId`: that exact folder project, or a board to show it under; optional `boardId`; with neither board, the board over its folder or the default board; optional `profileId`: whose new-chat defaults apply, the acting profile's when unset) |
//! | `chat_list` | blocking | `{}` → `ChatRecord[]` |
//! | `chat_get` | blocking | [`ChatIdArgs`] → [`ChatGetResult`] |
//! | `transcript_page` | heavy | [`TranscriptPageArgs`] → [`TranscriptPage`] |
//! | `chat_find` | heavy | [`ChatFindArgs`] → [`ChatFindResult`] (find in chat over the whole history, one step) |
//! | `stack_find` | heavy | [`StackFindArgs`] → [`StackFindResult`] (find across a chat's whole roll-over stack, newest session first) |
//! | `chat_send` | maintenance | [`ChatSendArgs`] → [`ChatSendResult`] |
//! | `chat_stop` | async | [`ChatStopArgs`] → [`ChatStopResult`] |
//! | `chat_stop_no_resend` | async | [`ChatStopArgs`] → [`ChatStopResult`] |
//! | `submission_action` | maintenance | [`SubmissionActionArgs`] → [`SubmissionActionResult`] |
//! | `interaction_answer` | async | [`InteractionAnswerArgs`] → `null` |
//! | `draft_save` | blocking | [`DraftSaveArgs`] → [`DraftSaveResult`] |
//! | `chat_set_model` | maintenance | [`ChatSetModelArgs`] → `ChatRecord` |
//! | `chat_set_fast_mode` | maintenance | [`ChatSetFastModeArgs`] → `ChatRecord` — the chat's own fast-mode pick (`on: null` follows the new-chat default again); reaches the agent at the chat's next worker start |
//! | `chat_set_rollover` | maintenance | [`crate::types::ChatSetRolloverArgs`] → `ChatRecord` — the chat's own roll-over size (`tokens: null` follows the usual one again, 0 is never), held within what the chat can have |
//! | `chat_set_end_check` | maintenance | [`crate::types::ChatSetEndCheckArgs`] → `ChatRecord` — the chat's own end-of-turn check command (`command: null` clears it) |
//! | `chat_start_sizes` | blocking | `{}` → `StartSize[]` — how big new chats start per kind of model, by part ([`crate::startsize`]) |
//! | `chat_set_sidebar_state` | maintenance | [`ChatSetSidebarStateArgs`] → `ChatRecord` — store the chat's whole open-item state (cards opened, row expanded); last write wins, and it does not touch `updated_at` |
//! | `chat_set_folder` | maintenance | `{chatId, cwd}` → `{chatId, cwd, projectId}` — move a chat on no board to work in another folder (one on a board runs in the board's folder: `chat_organize` moves it); a chat whose worker is running is refused |
//! | `model_catalogue` | blocking | [`ModelCatalogueArgs`] → [`ModelCatalogue`] |
//! | `tool_stop` | async | [`ToolStopArgs`] → [`ToolStopResult`] |
//! | `chat_compact` | maintenance | [`ChatIdArgs`] → `null` |
//! | `chat_warm` | blocking | [`ChatIdArgs`] → `null` |
//! | `chat_summarize` | blocking | [`ChatIdArgs`] → [`ChatSummary`] (the hover card's two-sentence summary; [`crate::summary`]) |
//! | `chat_roll_over` | async | [`ChatIdArgs`] → `{started}` (see [`crate::rollover`]) |
//! | `chat_stack` | blocking | [`ChatIdArgs`] → [`ChatStack`] (the roll-over stack: every session and the newest) |
//! | `attention_get` | blocking | `{}` → [`AttentionSummary`] |
//! | `build_queue_list` | blocking | `{}` → `BuildQueueEntry[]` (features to run one after another; `build_queue_add`/`_move`/`_pause`/`_resume`/`_remove` change it — see [`crate::buildqueue`]) |
//!
//! Argument parsing is strict (an unknown field is `bad_args`). Ops that touch a running chat go
//! through the [`ChatRuntime`] service. A call that names a chat running on another device never
//! reaches these handlers: the dispatcher asks [`crate::remote::Routes`] first.

use crate::actor::Cmd;
use crate::clock::Clock;
use crate::runtime::ChatRuntime;
use crate::types::*;
use crate::{catalogue, send_behavior, store, submit};
use helm_core::db::Database;
use helm_core::plan_limits::Who;
use helm_core::profile::Profile;
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use rusqlite::OptionalExtension;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// `chat_set_end_check`: the command the chat's job declares as its own check, which the worker
/// runs at the end of every turn and sends the turn back once when it fails; `null` clears it.
/// Like the roll-over size, it is a setting and not activity, so `updated_at` stays as it is.
pub(crate) fn chat_set_end_check(
    rt: &ChatRuntime,
    a: ChatSetEndCheckArgs,
) -> Result<ChatRecord, ApiError> {
    let command = crate::end_check::clean(a.command.as_deref()).map_err(ApiError::bad_args)?;
    rt.db()
        .write(|tx| crate::end_check::set(tx, &a.chat_id, command))
        .map_err(|e| ApiError::internal(e.to_string()))?;
    rt.sh.events.emit(
        ChatEvent::Refresh {
            chat_id: a.chat_id.clone(),
        }
        .to_app_event(),
    );
    submit::emit_chat(rt, &a.chat_id).ok_or_else(not_found)
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("chat_create", OpClass::Blocking, chat_create_op)
        .blocking("chat_list", OpClass::Blocking, chat_list)
        .blocking("chat_get", OpClass::Blocking, chat_get)
        .blocking("transcript_page", OpClass::Heavy, transcript_page)
        .blocking("chat_find", OpClass::Heavy, chat_find)
        .blocking("stack_find", OpClass::Heavy, stack_find)
        .blocking("chat_send", OpClass::Maintenance, chat_send)
        .async_op("chat_stop", chat_stop)
        .async_op("chat_stop_no_resend", chat_stop_no_resend)
        .blocking("submission_action", OpClass::Maintenance, submission_action)
        .async_op("interaction_answer", interaction_answer)
        .blocking("draft_save", OpClass::Blocking, draft_save)
        .blocking("chat_set_model", OpClass::Maintenance, chat_set_model)
        .blocking(
            "chat_set_fast_mode",
            OpClass::Maintenance,
            chat_set_fast_mode,
        )
        .blocking("chat_set_rollover", OpClass::Maintenance, |ctx, args| {
            to_value(&crate::autoroll::chat_set_rollover(
                &runtime(ctx)?,
                parse_args(args)?,
            )?)
        })
        .blocking("chat_set_end_check", OpClass::Maintenance, |ctx, args| {
            to_value(&chat_set_end_check(&runtime(ctx)?, parse_args(args)?)?)
        })
        .blocking("chat_start_sizes", OpClass::Blocking, |ctx, _| {
            let now = helm_core::now_ms();
            let sizes = runtime(ctx)?
                .db()
                .snapshot(|tx| crate::startsize::report(tx, now));
            to_value(&sizes.map_err(|e| ApiError::internal(e.to_string()))?)
        })
        .blocking(
            "chat_set_sidebar_state",
            OpClass::Maintenance,
            |ctx, args| {
                to_value(&submit::chat_set_sidebar_state(
                    &runtime(ctx)?,
                    parse_args(args)?,
                )?)
            },
        )
        .blocking("chat_set_folder", OpClass::Maintenance, chat_set_folder)
        // The composer's permission-mode picker.
        .blocking(
            "chat_set_permission_mode",
            OpClass::Maintenance,
            |ctx, args| {
                to_value(&submit::chat_set_permission_mode(
                    &runtime(ctx)?,
                    parse_args(args)?,
                )?)
            },
        )
        .blocking("model_catalogue", OpClass::Blocking, model_catalogue)
        .async_op("tool_stop", tool_stop)
        .blocking("chat_compact", OpClass::Maintenance, chat_compact)
        .blocking("chat_warm", OpClass::Blocking, chat_warm)
        .blocking("attention_get", OpClass::Blocking, attention_get)
        .blocking("chat_stack", OpClass::Blocking, chat_stack)
        .blocking("palettes", OpClass::Blocking, crate::palettes::op)
        .blocking("queue_list", OpClass::Blocking, queue_list)
        .blocking("queue_action", OpClass::Maintenance, queue_action)
        .blocking("build_queue_list", OpClass::Blocking, build_queue_list)
        .blocking("build_queue_add", OpClass::Maintenance, build_queue_add)
        .blocking("build_queue_move", OpClass::Maintenance, build_queue_move)
        .blocking("build_queue_pause", OpClass::Maintenance, build_queue_pause)
        .blocking(
            "build_queue_resume",
            OpClass::Maintenance,
            build_queue_resume,
        )
        .blocking(
            "build_queue_remove",
            OpClass::Maintenance,
            build_queue_remove,
        )
        .blocking("chat_retry_now", OpClass::Maintenance, chat_retry_now)
        .blocking("failures_list", OpClass::Blocking, failures_list)
        .blocking("chat_rename", OpClass::Maintenance, chat_rename)
        .blocking("chat_summarize", OpClass::Blocking, chat_summarize)
        .async_op("title_suggest", title_suggest)
        .blocking("skills_list", OpClass::Blocking, skills_list)
        .async_op("autocomplete_suggest", autocomplete_suggest);
    crate::manage::register(reg);
    crate::message_images::register(reg);
    crate::shown_images::register(reg); // shown_image_*, option_board_*
    crate::pictures::register(reg); // picture_count_get/set, picture_pick_reference, picture_variations
    crate::output_save::register(reg); // message_output_save
    crate::rollover::register(reg); // chat_roll_over
    crate::attachments::register(reg); // attachment_ref
    crate::runtime_settings::register_ops(reg); // Settings → Runtime
    crate::checkpoint::register(reg); // checkpoint_info
}

/// `skills_list`: the commands and skills for the chat's `/` menu: its own worker's list, else a
/// live worker's in the same folder, else the last list reported for that folder; empty only for a
/// folder no worker has reported on.
fn skills_list(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    to_value(&runtime(ctx)?.skills(&a.chat_id))
}

async fn autocomplete_suggest(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: AutocompleteArgs = parse_args(args)?;
    let rt = runtime(&ctx)?;
    to_value(&crate::autocomplete::suggest(&rt, a).await?)
}

fn chat_rename(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatRenameArgs = parse_args(args)?;
    to_value(&crate::titles::rename(
        &runtime(ctx)?,
        &a.chat_id,
        &a.title,
    )?)
}

/// `chat_summarize {chatId}`: what the hover card can show right now, and whether a summary
/// is being made. Answers at once; the model never waits in front of the UI ([`crate::summary`]).
fn chat_summarize(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    to_value(&crate::summary::request(&runtime(ctx)?, &a.chat_id)?)
}

async fn title_suggest(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    let rt = runtime(&ctx)?;
    let found = crate::titles::suggest(&rt, &a.chat_id).await?;
    to_value(&TitleSuggestResult {
        title: found.titles.first().cloned().unwrap_or_default(),
        titles: found.titles,
        message: found.note,
    })
}

/// `chat_stack {chatId}`: the roll-over stack of a chat — every session sharing its stack id,
/// oldest first, and the newest one where the chat carries on. A light read for the UI and the
/// agent tools; a chat no roll over touched answers with a stack of one. See
/// [`crate::rollover::stack_of`].
fn chat_stack(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let stack = db
        .snapshot(|tx| crate::rollover::stack_of(tx, &a.chat_id))
        .map_err(sql)?
        .ok_or_else(not_found)?;
    to_value(&stack)
}

/// `queue_list`: every turn start waiting for capacity (front of the lines first), what each
/// local server carries, and what the Claude plan windows say. See [`crate::queue`].
fn queue_list(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    parse_args::<EmptyArgs>(args)?;
    let rt = runtime(ctx)?;
    to_value(&crate::queue::summary(rt.db(), &rt))
}

/// `queue_action`: one move on one waiting start — `top`, `up`, `down`, `move`, `hold`,
/// `release`, `cancel`, `start_anyway` (let a Claude-held start through the plan windows
/// once), `more_week` (the person lets the chat's piece of work use more of the Claude week) or
/// `resend` (hand over again what a chat holds that nothing is moving) — answering
/// with the fresh summary. `move` takes a `beforeChatId` (or none, for the
/// end of the line). `cancel` gives a waiting send back to its owner (typed text to the draft,
/// as a refusal would); nothing is ever deleted. `pause` and `stop` work on any chat this host
/// runs: a working chat is told to halt at its next boundary (`pause`) or its worker is taken
/// down at once (`stop`); a waiting chat is parked or its wait ended; the acting profile is
/// stamped on the target's transcript.
fn queue_action(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: QueueActionArgs = parse_args(args)?;
    let rt = runtime(ctx)?;
    if a.action == "more_week" {
        return to_value(&crate::queue::more_week(&rt, &a.chat_id, a.week_pct)?.0);
    }
    to_value(&crate::queue::action(
        &rt,
        &a.chat_id,
        &a.action,
        a.before_chat_id.as_deref(),
    )?)
}

/// `build_queue_list`: the features queued to run one after another, front of the line first
/// (removed entries are gone). See [`crate::buildqueue`].
fn build_queue_list(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    parse_args::<EmptyArgs>(args)?;
    let rt = runtime(ctx)?;
    to_value(&crate::buildqueue::list(rt.db()))
}

/// `build_queue_add`: join the back of the line. A title and either a brief or a board item to
/// work on are needed; the project (a folder project, or a board with a folder) and model are
/// optional. Answers with the fresh list.
fn build_queue_add(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: BuildQueueAddArgs = parse_args(args)?;
    let rt = runtime(ctx)?;
    let clean = |v: Option<String>| -> Option<String> {
        v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    };
    let title = a.title.trim().to_owned();
    if title.is_empty() {
        return Err(ApiError::bad_args("The entry needs a title."));
    }
    if title.len() > 512 {
        return Err(ApiError::bad_args("title is at most 512 bytes."));
    }
    let brief = clean(a.brief);
    let item = clean(a.item_id);
    if brief.is_none() && item.is_none() {
        return Err(ApiError::bad_args(
            "Give the entry a brief or a board item to work on.",
        ));
    }
    let profile = crate::buildqueue::active_profile(rt.db());
    crate::buildqueue::add(
        rt.db(),
        &profile,
        &title,
        brief.as_deref(),
        item.as_deref(),
        clean(a.project_id).as_deref(),
        clean(a.model).as_deref(),
    )
    .map_err(sql)?;
    crate::buildqueue::publish(&rt);
    to_value(&crate::buildqueue::list(rt.db()))
}

/// `build_queue_move`: stand an entry just before another (`beforeId` none is the back of the
/// line). Answers with the fresh list.
fn build_queue_move(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: BuildQueueMoveArgs = parse_args(args)?;
    let rt = runtime(ctx)?;
    if !crate::buildqueue::move_entry(rt.db(), &a.id, a.before_id.as_deref()).map_err(sql)? {
        return Err(ApiError::new(
            "refused",
            "That entry, or the one it was dropped beside, is no longer in the queue.",
        ));
    }
    crate::buildqueue::publish(&rt);
    to_value(&crate::buildqueue::list(rt.db()))
}

/// `build_queue_pause`: stop tracking an entry for a while. Its place and its started chat are
/// kept; the queue neither settles it nor resumes it by itself.
fn build_queue_pause(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: BuildQueueIdArgs = parse_args(args)?;
    let rt = runtime(ctx)?;
    match crate::buildqueue::pause(&rt, &a.id).map_err(sql)? {
        None => return Err(ApiError::new("refused", "No such entry in the queue.")),
        Some(ref state) if state == crate::buildqueue::PAUSED => {}
        Some(ref other) => {
            return Err(ApiError::new(
                "refused",
                format!("That entry is {other}; it cannot be paused."),
            ))
        }
    }
    crate::buildqueue::publish(&rt);
    to_value(&crate::buildqueue::list(rt.db()))
}

/// `build_queue_resume`: take a paused entry back. One that had started a chat is tracked again;
/// one that never started waits in line again.
fn build_queue_resume(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: BuildQueueIdArgs = parse_args(args)?;
    let rt = runtime(ctx)?;
    match crate::buildqueue::resume(&rt, &a.id).map_err(sql)? {
        Some(ref state)
            if state == crate::buildqueue::RUNNING || state == crate::buildqueue::WAITING => {}
        Some(ref other) => {
            return Err(ApiError::new(
                "refused",
                format!("That entry is {other}; it is not paused."),
            ))
        }
        None => return Err(ApiError::new("refused", "No such entry in the queue.")),
    }
    crate::buildqueue::publish(&rt);
    to_value(&crate::buildqueue::list(rt.db()))
}

/// `build_queue_remove`: stop tracking an entry for good. A chat it already started keeps
/// running; stopping that is done from the chat itself.
fn build_queue_remove(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: BuildQueueIdArgs = parse_args(args)?;
    let rt = runtime(ctx)?;
    if !crate::buildqueue::remove(&rt, &a.id, helm_core::now_ms()).map_err(sql)? {
        return Err(ApiError::new("refused", "No such entry in the queue."));
    }
    crate::buildqueue::publish(&rt);
    to_value(&crate::buildqueue::list(rt.db()))
}

/// `chat_retry_now {chatId}` → `{scheduled}`: try this chat's pending outage retry at once
/// instead of after its wait (a chat Helm stopped retrying gets one more try). Refused, in plain
/// words, when Helm is not carrying the chat on by itself.
fn chat_retry_now(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    let scheduled = crate::recovery::retry_now(&runtime(ctx)?, &a.chat_id)?;
    Ok(serde_json::json!({ "scheduled": scheduled }))
}

/// `failures_list {}` → `{failures}`: the latest failed turns and starts, and what became of them.
fn failures_list(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    db.snapshot(crate::recovery::list).map_err(sql)
}

/// `attention_get`: the summary as it stands. Without a runtime (tests) it is
/// computed from the database alone.
fn attention_get(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    parse_args::<EmptyArgs>(args)?;
    if let Some(rt) = ctx.services.get::<ChatRuntime>() {
        return to_value(&rt.attention().map_err(sql)?);
    }
    let db = ctx.services.need::<Database>()?;
    let rev = ctx.services.need::<Clock>()?.current();
    to_value(
        &db.snapshot(|tx| crate::attention::compute(tx, &Default::default(), rev))
            .map_err(sql)?,
    )
}

/// `{}` or `null`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

/// Parse op arguments strictly; `null` counts as `{}`.
pub fn parse_args<T: DeserializeOwned>(args: Value) -> Result<T, ApiError> {
    let args = if args.is_null() {
        Value::Object(Default::default())
    } else {
        args
    };
    serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))
}

pub(crate) fn runtime(ctx: &OpCtx) -> Result<ChatRuntime, ApiError> {
    Ok((*ctx.services.need::<ChatRuntime>()?).clone())
}

fn chat_send(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatSendArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let archived_project = db
        .snapshot(|tx| {
            let p: Option<String> = rusqlite::OptionalExtension::optional(tx.query_row(
                "SELECT project_id FROM chats WHERE id = ?1",
                [&a.chat_id],
                |r| r.get(0),
            ))?;
            match p {
                Some(p) => crate::manage::project_archived(ctx, tx, &p),
                None => Ok(false),
            }
        })
        .map_err(sql)?;
    if archived_project {
        return Err(ApiError::new(
            "refused",
            "This chat's project is archived; your message is kept in the draft.",
        ));
    }
    let builder = ctx.services.get::<crate::seams::SendContext>();
    to_value(&submit::chat_send(&runtime(ctx)?, a, builder.as_deref())?)
}

async fn chat_stop(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatStopArgs = parse_args(args)?;
    let rt = runtime(&ctx)?;
    // A picture chat has no worker: its picture lane stops instead.
    if let Some(status) = crate::pictures::stop(&rt, &a.chat_id, true) {
        return to_value(&ChatStopResult { status });
    }
    let status = rt
        .ask(
            &a.chat_id,
            |reply| Cmd::Stop { reply },
            // The actor force-closes the worker at its stop deadline and always answers by then;
            // the extra window only waits for the app's own task scheduling on a busy machine.
            // A shorter grace turned a Stop on a loaded PC into a spurious timeout error.
            rt.limits().stop + std::time::Duration::from_secs(30),
        )
        .await?;
    to_value(&ChatStopResult { status })
}

/// `chat_stop_no_resend`: as `chat_stop`, but what Claude had not read is not sent again. For
/// callers that stop a chat on their own account (a roll over).
async fn chat_stop_no_resend(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatStopArgs = parse_args(args)?;
    let rt = runtime(&ctx)?;
    if let Some(status) = crate::pictures::stop(&rt, &a.chat_id, false) {
        return to_value(&ChatStopResult { status });
    }
    let status = rt
        .ask(
            &a.chat_id,
            |reply| Cmd::StopNoResend { reply },
            // As in `chat_stop`: the actor always answers by its stop deadline; the grace only
            // absorbs the app's own task scheduling on a loaded machine.
            rt.limits().stop + std::time::Duration::from_secs(30),
        )
        .await?;
    to_value(&ChatStopResult { status })
}

fn submission_action(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: SubmissionActionArgs = parse_args(args)?;
    to_value(&submit::submission_action(&runtime(ctx)?, a)?)
}

async fn interaction_answer(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: InteractionAnswerArgs = parse_args(args)?;
    let rt = runtime(&ctx)?;
    let mut m = serde_json::Map::new();
    m.insert("id".into(), Value::String(a.request_id));
    if let Some(v) = a.value {
        m.insert("value".into(), Value::String(v));
    }
    if let Some(v) = a.confirmed {
        m.insert("confirmed".into(), Value::Bool(v));
    }
    if let Some(v) = a.cancelled {
        m.insert("cancelled".into(), Value::Bool(v));
    }
    if let Some(v) = a.goto {
        m.insert("goto".into(), Value::from(v));
    }
    rt.command(&a.chat_id, Cmd::Answer(m))?;
    Ok(Value::Null)
}

fn chat_set_model(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatSetModelArgs = parse_args(args)?;
    to_value(&submit::chat_set_model(&runtime(ctx)?, a)?)
}

fn chat_set_fast_mode(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatSetFastModeArgs = parse_args(args)?;
    to_value(&submit::chat_set_fast_mode(&runtime(ctx)?, a)?)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetFolderArgs {
    chat_id: String,
    cwd: String,
}

/// `chat_set_folder`: move a chat to work in another folder. A chat's working folder is its
/// folder project; moving one re-points the chat at the folder project for the new path, making
/// that project when nothing has worked there yet. The board it is shown on (`chat_organize`) is
/// left alone. Only for a chat on no board (one on a board runs in the board's folder). A chat whose worker
/// is running is refused — the move must not change the ground under a live Claude Code session;
/// its next start reads the new folder.
fn chat_set_folder(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: SetFolderArgs = parse_args(args)?;
    let cwd = a.cwd.trim();
    let path = std::path::Path::new(cwd);
    if cwd.is_empty() || !path.is_absolute() {
        return Err(ApiError::bad_args("The folder must be an absolute path."));
    }
    if !path.is_dir() {
        return Err(ApiError::bad_args("That folder does not exist."));
    }
    if let Some(rt) = ctx.services.get::<ChatRuntime>() {
        if rt.busy_chats().iter().any(|c| c == &a.chat_id) {
            return Err(ApiError::conflict(
                "That chat is working: stop it before moving its folder.",
            ));
        }
    }
    let ties = ctx.services.get::<crate::moving::Ties>();
    if let Some(why) = ties.and_then(|t| t.0.keeps_folder(&a.chat_id)) {
        return Err(ApiError::conflict(why));
    }
    let db = ctx.services.need::<Database>()?;
    let follow = crate::follow::Follow::of(&ctx.services);
    let on_project = db
        .snapshot(|tx| follow.board_of(tx, &a.chat_id))
        .map_err(sql)?;
    if on_project.is_some() {
        return Err(ApiError::conflict(
            "A chat's folder comes from its project. Move the chat to another project instead.",
        ));
    }
    let project = db
        .write(|tx| {
            let known: Option<String> = tx
                .query_row(
                    "SELECT project_id FROM chats WHERE id = ?1",
                    [&a.chat_id],
                    |r| r.get(0),
                )
                .optional()?;
            if known.is_none() {
                return Ok(None);
            }
            let now = helm_core::now_ms();
            let pid = store::upsert_folder_project(tx, cwd, now)?;
            tx.execute(
                "UPDATE chats SET project_id = ?2, updated_at = ?3 WHERE id = ?1",
                rusqlite::params![a.chat_id, pid, now],
            )?;
            Ok(Some(pid))
        })
        .map_err(sql)?
        .ok_or_else(not_found)?;
    let mut e = helm_ipc::AppEvent::new("sidebar");
    e.fields
        .insert("chatIds".into(), serde_json::json!([a.chat_id]));
    ctx.events.emit(e);
    let chat = crate::manage::changed(ctx, &a.chat_id)?;
    Ok(serde_json::json!({ "chatId": chat.id, "cwd": chat.cwd, "projectId": project }))
}

async fn tool_stop(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ToolStopArgs = parse_args(args)?;
    let rt = runtime(&ctx)?;
    let caps = rt
        .live_thread(&a.chat_id)
        .map(|t| t.capabilities)
        .unwrap_or_default();
    if !caps.stop_tool {
        return Err(ApiError::new(
            "unsupported",
            "This chat cannot stop a single tool call.",
        ));
    }
    let r = rt
        .ask(
            &a.chat_id,
            |reply| Cmd::ToolStop {
                tool_call_id: a.tool_call_id.clone(),
                reply,
            },
            std::time::Duration::from_secs(15),
        )
        .await?;
    match r {
        Ok(stopped) => to_value(&ToolStopResult { stopped }),
        Err(e) => Err(ApiError::new("refused", e)),
    }
}

/// A local chat's first keystroke warms its model for the turn the message will open. Silent
/// best effort: the actor itself decides whether a warm-up fits. Nothing answers, nothing opens.
fn chat_warm(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    if let Some(rt) = ctx.services.get::<ChatRuntime>() {
        rt.warm(&a.chat_id);
    }
    Ok(Value::Null)
}

fn chat_compact(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    let rt = runtime(ctx)?;
    let r = rt.handle().block_on(rt.ask(
        &a.chat_id,
        |reply| Cmd::Compact { reply },
        std::time::Duration::from_secs(30),
    ))?;
    r.map_err(|e| ApiError::new("refused", e))?;
    Ok(Value::Null)
}

pub(crate) fn sql(e: rusqlite::Error) -> ApiError {
    ApiError::internal(e.to_string())
}

fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
}

pub(crate) fn not_found() -> ApiError {
    ApiError::new("not_found", "That chat does not exist.")
}

/// A model id that names a local model must be well formed and, once the servers are installed,
/// name a server that is set up; a pay-as-you-go one needs its service's key. A picture model must
/// be listed in the image settings while image generation is on.
pub(crate) fn check_local_model(ctx: &OpCtx, model: Option<&str>) -> Result<(), ApiError> {
    let (provider, _) = crate::local::columns(model).map_err(ApiError::bad_args)?;
    if model.is_some_and(crate::local::is_picture_model) {
        return crate::pictures::check_model(Some(&ctx.services), model)
            .map_err(ApiError::bad_args);
    }
    let Some(server) = provider else {
        return Ok(());
    };
    let seam = ctx
        .services
        .get::<ChatRuntime>()
        .and_then(|rt| rt.local_models());
    if seam.is_some_and(|l| !l.knows(&server)) {
        return Err(ApiError::bad_args(crate::paid::not_set_up(&server)));
    }
    Ok(())
}

/// A local model a new chat names must still be on its server: one the server's last list no
/// longer names is refused, so no chat is made that could only fail (or, on a server that loads a
/// model by name, fetch one).
fn check_still_installed(ctx: &OpCtx, model: Option<&str>) -> Result<(), ApiError> {
    let Some((server, name)) = model.and_then(crate::local::split) else {
        return Ok(());
    };
    let seam = ctx
        .services
        .get::<ChatRuntime>()
        .and_then(|rt| rt.local_models());
    if seam.is_some_and(|l| l.missing(server, name)) {
        if !crate::local::on_card(server) {
            return Err(ApiError::bad_args(format!(
                "{name} is not offered as a pay-as-you-go model any more. Pick another model."
            )));
        }
        return Err(ApiError::bad_args(format!(
            "{name} is not installed on the {server} server any more. Pick another model."
        )));
    }
    Ok(())
}

/// Whether a default model can be used for a new chat: a Claude model always, a local one when its
/// server is set up and switched on and still lists it. An image model never: a chat that names no
/// model must not turn into a picture chat. A pay-as-you-go one never either: nothing costs money
/// unless it was picked for that chat.
fn default_usable(ctx: &OpCtx, model: &str) -> bool {
    if model.starts_with(crate::local::PICTURE_PREFIX)
        || model.starts_with(crate::local::PAID_PREFIX)
    {
        return false;
    }
    if !model.starts_with(crate::local::PREFIX) {
        return true;
    }
    let Some((server, name)) = crate::local::split(model) else {
        return false;
    };
    ctx.services
        .get::<ChatRuntime>()
        .and_then(|rt| rt.local_models())
        .is_none_or(|l| l.available(server) && !l.missing(server, name))
}

/// The model (and the effort its list entry gives, when it gives one) a new chat of `source` opens
/// on, when the local servers are installed and the source's list picks one. Blocking: it may ask
/// the source's servers which model they hold.
fn source_pick(
    ctx: &OpCtx,
    source: ChatSource,
    owner: Option<&str>,
) -> Option<(String, Option<String>)> {
    ctx.services
        .get::<ChatRuntime>()
        .and_then(|rt| crate::local::new_chat_pick(&rt, source, Who::Person, owner))
}

/// The refusal that asks for a project's folder; the UI opens its folder dialog on it.
pub fn needs_folder(project: &str) -> ApiError {
    ApiError::new(
        "needs_folder",
        format!("Choose a folder for {project} on this PC first."),
    )
}

/// Why `chat_create` made nothing.
enum CreateRefusal {
    Archived,
    Closed,
    /// The folder project the chat would be shown under is closed (the folder's name).
    ClosedFolder(String),
    NoProject,
    OtherFolder,
    NotABoard,
    NeedsFolder(String),
    BoardArchived,
    BoardStale,
}

/// The `chat_create` op. The source pick may ask the local model servers what they hold (a short
/// read each), so it is made first, holding nothing; the rest runs under the app-wide maintenance
/// lock, as it would for any op that changes chats, so no network read ever holds that lock up.
fn chat_create_op(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatCreateArgs = parse_args(args)?;
    let picked = pick_for(ctx, &a);
    let lock = ctx
        .services
        .get::<ChatRuntime>()
        .and_then(|rt| rt.sh.host.get().map(|h| h.tools.maintenance()));
    let _guard = lock.as_ref().map(|l| l.blocking_lock());
    create_with_pick(ctx, a, picked, true)
}

/// What a chat that names no model opens on from its source's list (an unset source is the app's):
/// the first entry already loaded on the graphics card, else the first installed or startable.
/// Blocking. Nothing when a model is named.
fn pick_for(ctx: &OpCtx, a: &ChatCreateArgs) -> Option<(String, Option<String>)> {
    if a.model.is_some() {
        return None;
    }
    let owner = a.profile_id.as_deref().map(str::trim);
    source_pick(
        ctx,
        a.source.unwrap_or_default(),
        owner.filter(|p| !p.is_empty()),
    )
}

/// Make a chat, for callers inside the host that hold no lock of their own to worry about.
pub(crate) fn chat_create(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatCreateArgs = parse_args(args)?;
    let picked = pick_for(ctx, &a);
    create_with_pick(ctx, a, picked, true)
}

/// [`chat_create`] for a chat that carries on another: the host named its board, so one with no
/// folder keeps the folder asked for instead of being refused.
pub(crate) fn chat_create_carried(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatCreateArgs = parse_args(args)?;
    let picked = pick_for(ctx, &a);
    create_with_pick(ctx, a, picked, false)
}

/// The model as a new chat should open on it now: a Claude version that is no longer offered
/// becomes its family's newest, and the window is told so once per version.
fn offered_now(ctx: &OpCtx, model: String) -> String {
    let Some(profile) = ctx.services.get::<Profile>() else {
        return model;
    };
    let dir = profile.path("");
    let now = catalogue::current_id(&dir, &model);
    if let Some(text) = catalogue::retired_notice(&dir, &model, &now) {
        ctx.events
            .emit(helm_ipc::AppEvent::new("runtime_notice").with("text", text));
    }
    now
}

/// The local model as a new chat should open on it now: one that has gone becomes the one that
/// stands in for it, and the window is told so once.
fn still_there(ctx: &OpCtx, model: String) -> String {
    static TOLD: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let Some((server, name)) = crate::local::split(&model) else {
        return model;
    };
    let to = ctx
        .services
        .get::<ChatRuntime>()
        .and_then(|rt| rt.local_models())
        .and_then(|l| l.stand_in(server, name, false));
    let Some(to) = to else { return model };
    if TOLD.lock().unwrap().insert(model.clone()) {
        let new = crate::local::split(&to).map_or(to.as_str(), |(_, n)| n);
        let text = format!("{name} is no longer available, so new chats set to it open on {new}.");
        ctx.events
            .emit(helm_ipc::AppEvent::new("runtime_notice").with("text", text));
    }
    to
}

/// Make a chat with its source's pick already made (see [`pick_for`]).
fn create_with_pick(
    ctx: &OpCtx,
    a: ChatCreateArgs,
    picked: Option<(String, Option<String>)>,
    chosen: bool,
) -> Result<Value, ApiError> {
    let cwd = a.cwd.trim();
    let path = std::path::Path::new(cwd);
    if cwd.is_empty() || !path.is_absolute() {
        return Err(ApiError::bad_args("The folder must be an absolute path."));
    }
    if !path.is_dir() {
        return Err(ApiError::bad_args("That folder does not exist."));
    }
    if let Some(e) = a.effort.as_deref() {
        if !catalogue::is_effort(e) {
            return Err(ApiError::bad_args(
                "Effort must be low, medium, high, xhigh or max.",
            ));
        }
    }
    let db = ctx.services.need::<Database>()?;
    // An unset model and effort come from Settings → Runtime's defaults: those of the profile the
    // chat is made for, the one named, else the one acting.
    let owner = a
        .profile_id
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let (default_model, default_effort) = db
        .snapshot(|tx| {
            let who = owner
                .map(str::to_owned)
                .or_else(|| helm_core::prefs::acting_profile(tx));
            Ok::<_, rusqlite::Error>(crate::runtime_settings::new_chat_defaults_for(
                tx,
                who.as_deref(),
            ))
        })
        .map_err(sql)?;
    // A chat that names no model opens on the model its source's list picks (made by the caller,
    // before any lock). An explicitly named model wins and is checked as before.
    let source = a.source.unwrap_or_default();
    let mut model = a
        .model
        .clone()
        .or_else(|| picked.as_ref().map(|(m, _)| m.clone()))
        .or(default_model);
    // A local model whose server is gone or switched off, or that its server no longer lists, is
    // replaced by the one that stands in for it. With none, a chat that asked for no particular
    // model starts on Claude's own default instead of being refused. The same guard covers the
    // pick.
    model = model.map(|m| still_there(ctx, m));
    if a.model.is_none() && model.as_deref().is_some_and(|m| !default_usable(ctx, m)) {
        model = None;
    }
    // The list's effort applies when the chat opens on the picked model itself, not on a fallback.
    let picked_effort = match &picked {
        Some((m, e)) if model.as_deref() == Some(m.as_str()) => e.clone(),
        _ => None,
    };
    let effort = picked_effort.or(a.effort).unwrap_or(default_effort);
    // A saved choice of a Claude version that is no longer offered opens on its family's newest.
    let model = model.map(|m| offered_now(ctx, m));
    check_local_model(ctx, model.as_deref())?;
    check_still_installed(ctx, model.as_deref())?;
    // An automatic source that opens on a local text model needs the graphics card: a ComfyUI
    // Helm started gives it up once the pictures being made are done. One the user started stays.
    if source != ChatSource::App && model.as_deref().is_some_and(crate::local::on_card_model) {
        if let Some(p) = crate::pictures::seam_of(&ctx.services) {
            crate::pictures::evict_with(&p);
        }
    }
    let clock = ctx.services.need::<Clock>()?;
    let boards = store::Boards::of(&ctx.services);
    let follow = crate::follow::Follow::of(&ctx.services);
    let id = db
        .write(|tx| {
            let now = helm_core::now_ms();
            // A board named as the project means "show it there"; the chat runs in `cwd`.
            let mut board = a.board_id.clone();
            // A chat on a project runs in that project's folder.
            let named = match (&board, a.project_id.as_deref()) {
                (Some(b), _) => Some(b.clone()),
                (None, Some(p)) if boards.is_board(tx, p)? => Some(p.to_owned()),
                _ => None,
            };
            let target = match &named {
                Some(b) => Some(b.clone()),
                None => boards.home_board(tx, store::folder_project(tx, cwd)?.as_deref())?,
            };
            let target = match target {
                Some(b) => boards.board(tx, &b)?,
                None => None,
            };
            let mut theirs = None;
            if let Some(b) = target.filter(|b| !b.archived && !b.closed && !b.stale) {
                let folder = b
                    .folder_path
                    .zip(b.folder_project_id)
                    .filter(|(path, _)| std::path::Path::new(path).is_dir());
                match folder {
                    Some((path, id)) if follow.keeps(&path, cwd).is_none() => {
                        theirs = Some(id);
                    }
                    Some(_) => {}
                    // Helm's own folders (a channel's, a phone's) never wait for one.
                    None if chosen
                        && named.is_some()
                        && crate::follow::below(&follow.root, cwd).is_none() =>
                    {
                        return Ok(Err(CreateRefusal::NeedsFolder(b.name)));
                    }
                    None => {}
                }
                if named.is_some() || theirs.is_some() {
                    board = Some(b.id);
                }
            }
            let asked = a.project_id.as_deref().filter(|_| theirs.is_none());
            if let Some(id) = &theirs {
                // A folder that is a project's is in use again.
                let _ = tx.execute(
                    "UPDATE project_local SET archived = 0, closed = 0 WHERE project_id = ?1",
                    [id],
                );
            }
            let project = match asked {
                _ if theirs.is_some() => theirs.clone().unwrap_or_default(),
                // The exact project the new-chat page chose.
                Some(p) => match store::project_fit(tx, p, cwd)? {
                    store::ProjectFit::Fits => p.to_owned(),
                    store::ProjectFit::NotFound => return Ok(Err(CreateRefusal::NoProject)),
                    store::ProjectFit::NoFolder if boards.is_board(tx, p)? => {
                        if board.is_none() {
                            board = Some(p.to_owned());
                        }
                        store::upsert_folder_project(tx, cwd, now)?
                    }
                    store::ProjectFit::NoFolder | store::ProjectFit::OtherFolder => {
                        return Ok(Err(CreateRefusal::OtherFolder))
                    }
                },
                None => store::upsert_folder_project(tx, cwd, now)?,
            };
            if crate::manage::project_archived(ctx, tx, &project)? {
                return Ok(Err(CreateRefusal::Archived));
            }
            // Only the project the chat is shown on must be open: a closed folder project can
            // still be where a chat on an open board runs.
            let board = match board {
                Some(b) => match boards.board(tx, &b)? {
                    None => return Ok(Err(CreateRefusal::NotABoard)),
                    Some(s) if s.archived => return Ok(Err(CreateRefusal::BoardArchived)),
                    Some(s) if s.closed => return Ok(Err(CreateRefusal::Closed)),
                    Some(s) if s.stale => return Ok(Err(CreateRefusal::BoardStale)),
                    Some(_) => Some(b),
                },
                // Nobody named a board: the board over this folder, else the default board.
                None => boards.home_board(tx, Some(&project))?,
            };
            if board.is_none() && crate::manage::project_closed(ctx, tx, &project)? {
                let name = tx
                    .query_row("SELECT name FROM projects WHERE id = ?1", [&project], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()?
                    .unwrap_or_default();
                return Ok(Err(CreateRefusal::ClosedFolder(name)));
            }
            let id = store::create_chat_in(tx, &project, model.as_deref(), Some(&effort), now)?;
            if theirs.is_some() {
                crate::follow::record_channel(tx, &follow.root, &id, cwd)?;
            }
            if let Some(b) = &board {
                boards.put_on_board(tx, &id, b)?;
            }
            Ok(Ok(id))
        })
        .map_err(sql)?
        .map_err(|r| match r {
            CreateRefusal::Archived => ApiError::new(
                "refused",
                "This folder's project is archived; restore it to start new chats.",
            ),
            CreateRefusal::Closed => ApiError::new("refused", crate::seams::CLOSED_PROJECT),
            CreateRefusal::ClosedFolder(name) => ApiError::new(
                "refused",
                format!("The folder project '{name}' is closed. Reopen it in Settings → Projects."),
            ),
            CreateRefusal::NoProject => ApiError::new("not_found", "That project does not exist."),
            CreateRefusal::NeedsFolder(name) => needs_folder(&name),
            CreateRefusal::OtherFolder => {
                ApiError::bad_args("That project is not a folder project over this folder.")
            }
            CreateRefusal::NotABoard => ApiError::bad_args(
                "Pick a board; folders are where chats run, not where they are shown.",
            ),
            CreateRefusal::BoardArchived => ApiError::new(
                "refused",
                "That board is archived; restore it to start new chats.",
            ),
            CreateRefusal::BoardStale => {
                ApiError::new("refused", "That board is no longer on Agent Standup.")
            }
        })?;
    // Only a chat the user starts from the new-chat page takes the mode they last picked.
    if a.start_in_last_mode == Some(true) {
        crate::runtime_settings::start_in_default_mode(&db, &id);
    }
    let rev = clock.next();
    let chat = db
        .snapshot(|tx| store::get_chat(tx, &id, rev))
        .map_err(sql)?
        .ok_or_else(not_found)?;
    ctx.events.emit(
        ChatEvent::Chat {
            chat: Box::new(chat.clone()),
        }
        .to_app_event(),
    );
    to_value(&chat)
}

fn chat_list(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    parse_args::<EmptyArgs>(args)?;
    let db = ctx.services.need::<Database>()?;
    let rev = ctx.services.need::<Clock>()?.current();
    to_value(&db.snapshot(|tx| store::list_chats(tx, rev)).map_err(sql)?)
}

/// The thread state as stored: what a chat with no live worker shows.
pub fn stored_thread(
    tx: &rusqlite::Transaction<'_>,
    chat: &ChatRecord,
    revision: i64,
) -> rusqlite::Result<ThreadState> {
    let sb = send_behavior::resolve(helm_core::prefs::read(tx, "sendBehavior").as_ref());
    Ok(ThreadState {
        chat_id: chat.id.clone(),
        status: chat.status,
        // With no worker yet, the mode the next one starts in, if one was picked or carried over.
        permission_mode: crate::submit::picked_mode(&chat.id),
        interactions: Vec::new(),
        live_tools: Vec::new(),
        background_tasks: Vec::new(),
        subagents: Vec::new(),
        subagents_running: 0,
        compacting: None,
        loading: None,
        stop_check: None,
        capabilities: Capabilities::default(),
        send_behavior: sb,
        revision,
    })
}

fn chat_get(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatIdArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let rev = ctx.services.need::<Clock>()?.current();
    let out = db
        .snapshot(|tx| {
            let Some(chat) = store::get_chat(tx, &a.chat_id, rev)? else {
                return Ok(None);
            };
            let thread = stored_thread(tx, &chat, rev)?;
            Ok::<_, rusqlite::Error>(Some(ChatGetResult { chat, thread }))
        })
        .map_err(sql)?
        .ok_or_else(not_found)?;
    let mut out = out;
    // A chat with an actor shows its live thread (interactions, tools, capabilities).
    if let Some(rt) = ctx.services.get::<ChatRuntime>() {
        if let Some(mut live) = rt.live_thread(&a.chat_id) {
            live.revision = rev;
            live.status = out.chat.status;
            out.thread = live;
        }
    }
    to_value(&out)
}

fn transcript_page(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: TranscriptPageArgs = parse_args(args)?;
    let set = [a.before.is_some(), a.after.is_some(), a.around.is_some()]
        .iter()
        .filter(|b| **b)
        .count();
    if set > 1 {
        return Err(ApiError::bad_args(
            "Give at most one of before, after and around.",
        ));
    }
    let db = ctx.services.need::<Database>()?;
    let rev = ctx.services.need::<Clock>()?.current();
    let page = db
        .snapshot(|tx| store::transcript_page(tx, &a, rev))
        .map_err(sql)?
        .ok_or_else(not_found)?;
    to_value(&page)
}

fn chat_find(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatFindArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let out = db
        .snapshot(|tx| store::find_step(tx, &a))
        .map_err(sql)?
        .ok_or_else(not_found)?;
    to_value(&out)
}

fn stack_find(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: StackFindArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let out = db
        .snapshot(|tx| store::stack_find(tx, &a))
        .map_err(sql)?
        .ok_or_else(not_found)?;
    to_value(&out)
}

fn draft_save(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: DraftSaveArgs = parse_args(args)?;
    if a.text.len() > store::MAX_SUBMISSION_BYTES {
        return Err(ApiError::bad_args("The draft is larger than 2 MB."));
    }
    let db = ctx.services.need::<Database>()?;
    let clock = ctx.services.need::<Clock>()?;
    let outcome = db
        .write(|tx| store::save_draft(tx, &a.chat_id, &a.text, a.revision, helm_core::now_ms()))
        .map_err(sql)?;
    match outcome {
        store::DraftOutcome::Saved(revision) => {
            if let Some(rt) = ctx
                .services
                .get::<ChatRuntime>()
                .filter(|_| !a.text.trim().is_empty())
            {
                rt.prewarm(&a.chat_id); // typing starts the worker
            }
            let rev = clock.next();
            if let Some(chat) = db
                .snapshot(|tx| store::get_chat(tx, &a.chat_id, rev))
                .map_err(sql)?
            {
                ctx.events.emit(
                    ChatEvent::Chat {
                        chat: Box::new(chat),
                    }
                    .to_app_event(),
                );
            }
            to_value(&DraftSaveResult { revision })
        }
        store::DraftOutcome::Stale { stored } => Err(ApiError::new(
            "stale",
            format!("A newer draft is already saved (revision {stored})."),
        )),
        store::DraftOutcome::NotFound => Err(not_found()),
    }
}

fn model_catalogue(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ModelCatalogueArgs = parse_args(args)?;
    let profile = ctx.services.need::<Profile>()?;
    if a.refresh == Some(true) {
        // Re-read from a live worker's get_state when one runs.
        if let Some(rt) = ctx.services.get::<ChatRuntime>() {
            rt.handle().block_on(rt.refresh_catalogue());
        }
    }
    let mut cat = catalogue::load(&profile.path(""));
    // Local models as last seen; `refresh` asks the servers. Nothing else ever does, so the
    // servers are never contacted just because the catalogue was read.
    if let Some(local) = ctx
        .services
        .get::<ChatRuntime>()
        .and_then(|rt| rt.local_models())
    {
        cat.local = local.catalogue(a.refresh == Some(true));
        cat.off_servers = local.off_servers();
        cat.paid = local.paid_catalogue();
    }
    // The image models for the picker's Pictures section, each with whether ComfyUI answers.
    if let Some(p) = crate::pictures::seam_of(&ctx.services) {
        cat.images = p.catalogue();
    }
    // What a new chat starts with is Settings → Runtime's default for the person asking: the
    // effort, the model (for the picker's filled star; never a picture model) and the last effort
    // that person picked for each model.
    if let Some(db) = ctx.services.get::<Database>() {
        let named = a
            .profile_id
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned);
        if let Ok((model, effort, last)) = db.snapshot(|tx| {
            let who = named.or_else(|| helm_core::prefs::acting_profile(tx));
            let (model, effort) =
                crate::runtime_settings::new_chat_defaults_for(tx, who.as_deref());
            Ok::<_, rusqlite::Error>((
                model,
                effort,
                helm_core::prefs::model_efforts(tx, who.as_deref()),
            ))
        }) {
            cat.default_effort = effort;
            cat.default_model = model
                .filter(|m| {
                    !m.starts_with(crate::local::PICTURE_PREFIX)
                        && !m.starts_with(crate::local::PAID_PREFIX)
                })
                .map(|m| offered_now(ctx, m));
            cat.last_efforts = last;
        }
    }
    to_value(&cat)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use helm_ipc::{Caller, Dispatcher, RecordingSink, Services};
    use serde_json::json;
    use std::sync::Arc;

    pub struct Harness {
        pub _dir: tempfile::TempDir,
        pub api: Dispatcher,
        pub sink: Arc<RecordingSink>,
        pub work: std::path::PathBuf,
        pub db: Arc<Database>,
    }

    pub fn harness() -> Harness {
        harness_with(|_| {})
    }

    pub fn harness_with(extra: impl FnOnce(&mut Services)) -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::open(&dir.path().join("prof")).unwrap();
        let reg = crate::schema::tests::registry();
        let db = Arc::new(Database::open(&profile.db_path(), &reg).unwrap());
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let mut s = Services::new();
        s.insert(Arc::new(profile));
        s.insert(db.clone());
        s.insert(Arc::new(Clock::new(0)));
        extra(&mut s);
        let sink = Arc::new(RecordingSink::default());
        let mut ops = OpRegistry::new();
        register_ops(&mut ops);
        let ctx = OpCtx {
            services: Arc::new(s),
            events: sink.clone(),
        };
        Harness {
            _dir: dir,
            api: Dispatcher::new(ops, ctx, false),
            sink,
            work,
            db,
        }
    }

    pub fn main() -> Caller {
        Caller {
            window_label: "main".into(),
            url: "http://tauri.localhost/".into(),
        }
    }

    #[test]
    fn every_contract_op_is_registered_in_its_class() {
        let mut reg = OpRegistry::new();
        register_ops(&mut reg);
        let expected = [
            ("chat_create", OpClass::Blocking),
            ("chat_list", OpClass::Blocking),
            ("chat_get", OpClass::Blocking),
            ("transcript_page", OpClass::Heavy),
            ("chat_find", OpClass::Heavy),
            ("stack_find", OpClass::Heavy),
            ("chat_send", OpClass::Maintenance),
            ("chat_stop", OpClass::Async),
            ("chat_stop_no_resend", OpClass::Async),
            ("submission_action", OpClass::Maintenance),
            ("interaction_answer", OpClass::Async),
            ("draft_save", OpClass::Blocking),
            ("palettes", OpClass::Blocking),
            ("chat_set_model", OpClass::Maintenance),
            ("chat_set_fast_mode", OpClass::Maintenance),
            ("chat_set_rollover", OpClass::Maintenance),
            ("chat_set_end_check", OpClass::Maintenance),
            ("chat_start_sizes", OpClass::Blocking),
            ("chat_set_sidebar_state", OpClass::Maintenance),
            ("chat_set_folder", OpClass::Maintenance),
            ("chat_set_permission_mode", OpClass::Maintenance),
            ("model_catalogue", OpClass::Blocking),
            ("tool_stop", OpClass::Async),
            ("chat_compact", OpClass::Maintenance),
            ("chat_warm", OpClass::Blocking),
            ("chat_roll_over", OpClass::Async),
            ("attention_get", OpClass::Blocking),
            ("chat_stack", OpClass::Blocking),
            ("chat_rename", OpClass::Maintenance),
            ("title_suggest", OpClass::Async),
            ("skills_list", OpClass::Blocking),
            ("autocomplete_suggest", OpClass::Async),
            ("chat_archive", OpClass::Maintenance),
            ("chat_restore", OpClass::Maintenance),
            ("chat_delete", OpClass::Maintenance),
            ("unread_mark", OpClass::Maintenance),
            ("unread_clear", OpClass::Maintenance),
            ("completion_ack", OpClass::Maintenance),
            ("chat_fork", OpClass::Maintenance),
            ("message_edit_open", OpClass::Blocking),
            ("message_resend", OpClass::Maintenance),
            ("attachment_put", OpClass::Maintenance),
            ("attachment_get", OpClass::Blocking),
            ("local_image_get", OpClass::Blocking),
            ("attachment_ref", OpClass::Maintenance),
            ("attachment_text_put", OpClass::Maintenance),
            ("attachment_list", OpClass::Blocking),
            ("attachment_recover", OpClass::Maintenance),
            ("attachment_discard", OpClass::Maintenance),
            ("message_output_save", OpClass::Blocking),
            ("side_chat_resolve", OpClass::Maintenance),
            ("chat_mute", OpClass::Maintenance),
            ("chat_set_tags", OpClass::Maintenance),
            ("triage_retry", OpClass::Maintenance),
            ("attention_address", OpClass::Maintenance),
            ("attention_snooze", OpClass::Maintenance),
            ("chat_discard_untouched", OpClass::Maintenance),
            // Settings → Runtime.
            ("runtime_status", OpClass::Blocking),
            ("runtime_settings_get", OpClass::Blocking),
            ("runtime_settings_save", OpClass::Maintenance),
            // Shown pictures and option boards.
            ("shown_images_add", OpClass::Blocking),
            ("option_board_create", OpClass::Blocking),
            ("shown_gallery_get", OpClass::Blocking),
            ("shown_image_get", OpClass::Blocking),
            ("shown_image_thumb", OpClass::Blocking),
            ("option_board_state", OpClass::Blocking),
            ("option_board_answer", OpClass::Blocking),
            // A picture chat's count of pictures per message, and what its next round starts from.
            ("picture_count_get", OpClass::Blocking),
            ("picture_count_set", OpClass::Maintenance),
            ("picture_pick_reference", OpClass::Maintenance),
            ("picture_variations", OpClass::Maintenance),
            // Going back to before a message.
            ("checkpoint_info", OpClass::Blocking),
            // The capacity queue: who waits, and moving one start.
            ("queue_list", OpClass::Blocking),
            ("queue_action", OpClass::Maintenance),
            // The build queue: features to run one after another.
            ("build_queue_list", OpClass::Blocking),
            ("build_queue_add", OpClass::Maintenance),
            ("build_queue_move", OpClass::Maintenance),
            ("build_queue_pause", OpClass::Maintenance),
            ("build_queue_resume", OpClass::Maintenance),
            ("build_queue_remove", OpClass::Maintenance),
            // A failed turn's retry, now.
            ("chat_retry_now", OpClass::Maintenance),
            ("failures_list", OpClass::Blocking),
            // The hover card's on-demand summary.
            ("chat_summarize", OpClass::Blocking),
        ];
        for (name, class) in expected {
            assert_eq!(reg.class_of(name), Some(class), "{name}");
        }
        assert_eq!(reg.names().count(), expected.len());
    }

    /// With `projectId` the chat lands in that exact project, even when another
    /// project shares the folder; a project over another folder, or none, is refused.
    #[tokio::test]
    async fn create_in_a_named_project() {
        let h = harness();
        let cwd = h.work.to_string_lossy().into_owned();
        let first: ChatRecord = serde_json::from_value(
            h.api
                .call(&main(), "chat_create", json!({"cwd": cwd}))
                .await
                .unwrap(),
        )
        .unwrap();
        h.db.write(|tx| {
            tx.execute(
                "INSERT INTO projects(id, kind, name, path, created_at) VALUES ('second', 'folder', 'Second', ?1, 2)",
                [&cwd],
            )
        })
        .unwrap();
        let named: ChatRecord = serde_json::from_value(
            h.api
                .call(
                    &main(),
                    "chat_create",
                    json!({"cwd": cwd, "projectId": "second", "model": "opus"}),
                )
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(named.project_id, "second");
        assert_eq!(named.model.as_deref(), Some("opus"));
        let plain: ChatRecord = serde_json::from_value(
            h.api
                .call(&main(), "chat_create", json!({"cwd": cwd}))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            plain.project_id, first.project_id,
            "no projectId: the folder's own"
        );
        let other = h.work.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let e = h
            .api
            .call(
                &main(),
                "chat_create",
                json!({"cwd": other.to_string_lossy(), "projectId": "second"}),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code, "bad_args");
        let e = h
            .api
            .call(
                &main(),
                "chat_create",
                json!({"cwd": cwd, "projectId": "nope"}),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code, "not_found");
        let n: i64 =
            h.db.snapshot(|tx| tx.query_row("SELECT count(*) FROM chats", [], |r| r.get(0)))
                .unwrap();
        assert_eq!(n, 3, "refusals make nothing");
    }

    /// `chat_set_folder`: the chat's folder project follows the new path (made when missing),
    /// an existing folder reuses its project, and a relative, missing or unknown-chat call is
    /// refused without touching the chat.
    #[tokio::test]
    async fn set_folder_moves_the_chat_to_its_folder_project() {
        let h = harness();
        let chat: ChatRecord = serde_json::from_value(
            h.api
                .call(
                    &main(),
                    "chat_create",
                    json!({"cwd": h.work.to_string_lossy()}),
                )
                .await
                .unwrap(),
        )
        .unwrap();
        let other = h.work.join("moved");
        std::fs::create_dir_all(&other).unwrap();
        let out = h
            .api
            .call(
                &main(),
                "chat_set_folder",
                json!({"chatId": chat.id, "cwd": other.to_string_lossy()}),
            )
            .await
            .unwrap();
        assert_eq!(out["cwd"], other.to_string_lossy().to_string());
        assert_ne!(out["projectId"], chat.project_id, "a new folder project");
        let cwd_of = |h: &Harness| -> String {
            h.db
                .snapshot(|tx| {
                    tx.query_row(
                        "SELECT p.path FROM chats c JOIN projects p ON p.id = c.project_id WHERE c.id = ?1",
                        [&chat.id],
                        |r| r.get(0),
                    )
                })
                .unwrap()
        };
        assert_eq!(cwd_of(&h), other.to_string_lossy().to_string());
        // Moving to a folder that already has a project reuses that project.
        let second = h
            .api
            .call(
                &main(),
                "chat_create",
                json!({"cwd": other.to_string_lossy()}),
            )
            .await
            .unwrap();
        let back = h
            .api
            .call(
                &main(),
                "chat_set_folder",
                json!({"chatId": chat.id, "cwd": other.to_string_lossy()}),
            )
            .await
            .unwrap();
        assert_eq!(
            back["projectId"],
            second["projectId"].as_str().unwrap(),
            "the same project"
        );
        // Refusals: relative, missing, and an unknown chat; the chat keeps its folder.
        for args in [
            json!({"chatId": chat.id, "cwd": "sub"}),
            json!({"chatId": chat.id, "cwd": h.work.join("gone").to_string_lossy()}),
            json!({"chatId": "nope", "cwd": other.to_string_lossy()}),
        ] {
            let e = h
                .api
                .call(&main(), "chat_set_folder", args.clone())
                .await
                .unwrap_err();
            assert!(
                matches!(e.code.as_str(), "bad_args" | "not_found"),
                "{args}: {e:?}"
            );
        }
        assert_eq!(
            cwd_of(&h),
            other.to_string_lossy().to_string(),
            "still moved"
        );
    }

    #[tokio::test]
    async fn create_get_list_and_page_a_chat() {
        let h = harness();
        let bad = h
            .api
            .call(&main(), "chat_create", json!({"cwd": "relative/path"}))
            .await
            .unwrap_err();
        assert_eq!(bad.code, "bad_args");
        let chat: ChatRecord = serde_json::from_value(
            h.api
                .call(
                    &main(),
                    "chat_create",
                    json!({"cwd": h.work.to_string_lossy()}),
                )
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(chat.status, ChatStatus::Idle);
        assert_eq!(
            chat.effort.as_deref(),
            Some("xhigh"),
            "new chats default to xhigh"
        );
        assert_eq!(h.sink.kinds(), ["chat"]);
        let got: ChatGetResult = serde_json::from_value(
            h.api
                .call(&main(), "chat_get", json!({"chatId": chat.id}))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(got.thread.send_behavior, send_behavior::HOME_DEFAULTS);
        assert!(got.chat.revision >= chat.revision);
        let list = h.api.call(&main(), "chat_list", json!({})).await.unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        let page: TranscriptPage = serde_json::from_value(
            h.api
                .call(&main(), "transcript_page", json!({"chatId": chat.id}))
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(page.messages.is_empty() && !page.has_older);
        let missing = h
            .api
            .call(&main(), "chat_get", json!({"chatId": "nope"}))
            .await
            .unwrap_err();
        assert_eq!(missing.code, "not_found");
    }

    #[tokio::test]
    async fn stale_drafts_are_refused_with_code_stale() {
        let h = harness();
        let chat = h
            .api
            .call(
                &main(),
                "chat_create",
                json!({"cwd": h.work.to_string_lossy()}),
            )
            .await
            .unwrap();
        let id = chat["id"].as_str().unwrap();
        let ok = h
            .api
            .call(
                &main(),
                "draft_save",
                json!({"chatId": id, "text": "hi", "revision": 50}),
            )
            .await
            .unwrap();
        assert_eq!(ok["revision"], 50);
        let stale = h
            .api
            .call(
                &main(),
                "draft_save",
                json!({"chatId": id, "text": "old", "revision": 50}),
            )
            .await
            .unwrap_err();
        assert_eq!(stale.code, "stale");
    }

    #[tokio::test]
    async fn the_catalogue_falls_back_with_xhigh() {
        let h = harness();
        let c: ModelCatalogue = serde_json::from_value(
            h.api
                .call(&main(), "model_catalogue", json!({"harness": "claude"}))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(c.source, CatalogueSource::Fallback);
        assert_eq!(c.default_effort, "xhigh");
    }
}
