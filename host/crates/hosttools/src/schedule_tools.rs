//! The schedule tools: list, create, update and cancel, as thin wrappers over the schedules
//! crate's own ops, so an agent's schedule is checked by exactly the rules the Settings editor
//! uses (name and message length, a description saying what it does and why, the timing limits,
//! an existing unarchived chat, at most 256).
//!
//! - Writes run only when the user explicitly asked, like the other mutating tools.
//! - The agent never quotes a revision: the tool reads the current one and the op still refuses a
//!   change that raced with another.
//! - A create carries a request id taken from the tool call, so a retried call returns the saved
//!   schedule instead of making a second one.
//! - A schedule can end itself: at an end time, after a number of runs, when a condition in words
//!   is met (the chat that did the run decides and calls the end tool), or when a check program
//!   exits with 0.
//! - A schedule can run a program instead of a prompt, and start its chat only when the program
//!   says there is something to do. Either program makes Helm start something, so a chat never sets
//!   one directly: the answer names the exact app_stage_settings call and the user approves it on
//!   one card. A schedule whose own program is not approved yet waits, and says so.
//! - A prompt repeated every hour or two is mostly a model looking at nothing new. The answer to
//!   one names the ways that look for free, and it is saved with a reason (see [`polls`]).
//! - The prompt a schedule sends later is framed as not typed by the user, and goes in as a
//!   schedule-origin send (see the schedules crate); it cannot spend the user's consent.

use crate::registry::{screen_label, HostToolRegistry, ToolCtx, ToolError, ToolResult};
use crate::spec::ToolSpec;
use serde_json::{json, Map, Value};

const EXPLICIT: &str = " Act only when the user explicitly asked; report what changed.";

const SCRIPT: &str = "For kind script: a program and its arguments, run with no shell in the chat's or project's folder, 10 minutes at most. Exit code 0: nothing to do. 10: the message is sent with what it printed. Anything else: it is broken, and the message is sent once saying so (with no message, the user gets one note). It is not saved here: the answer is the app_stage_settings call that asks the user to approve it, and the schedule waits until then.";

fn models_schema(about: &str) -> Value {
    json!({
        "type": "array",
        "description": about,
        "items": {
            "type": ["string", "object"],
            "description": "A model id (sonnet, local/<server>/<model>), or {model, effort}."
        }
    })
}

fn timing_schema() -> Value {
    json!({
        "type": "object",
        "description": "When it fires. once: {kind:'once', at} where at is an ISO 8601 time with an offset (2026-11-02T09:00:00+00:00) or Unix milliseconds, or {kind:'once', inSeconds} for a delay from now. interval: {kind:'interval', seconds (60 to a year), startAt?}; for every N days at a fixed time use seconds = N * 86400 and startAt = the first run, and it keeps that local time across clock changes. weekly: {kind:'weekly', hour, minute, days} in the user's local time, days 0 = Monday to 6 = Sunday. monthly: {kind:'monthly', hour, minute, days} in the user's local time, days 1 to 31 of the month; in a month without that day it runs on the last day.",
        "properties": {
            "kind": {"type": "string", "enum": ["once", "interval", "weekly", "monthly"]},
            "at": {"type": ["string", "integer"]},
            "inSeconds": {"type": "integer", "minimum": 1},
            "seconds": {"type": "integer", "minimum": 60},
            "startAt": {"type": ["string", "integer"]},
            "hour": {"type": "integer", "minimum": 0, "maximum": 23},
            "minute": {"type": "integer", "minimum": 0, "maximum": 59},
            "days": {"type": "array", "items": {"type": "integer", "minimum": 0, "maximum": 31}}
        },
        "required": ["kind"],
        "additionalProperties": false
    })
}

/// The fields that make a schedule end by itself, as the schedule ops take them. `clearable` is
/// true for an update, where null removes one.
fn end_fields(a: &Value, clearable: bool) -> Result<Map<String, Value>, ToolError> {
    let mut out = Map::new();
    let keep_null = |k: &str, out: &mut Map<String, Value>| {
        if clearable {
            out.insert(k.into(), Value::Null);
        }
    };
    match a.get("endAt") {
        None => {}
        Some(Value::Null) => keep_null("endAt", &mut out),
        Some(v) => {
            out.insert("endAt".into(), json!(instant(v, "endAt")?));
        }
    }
    match a.get("maxRuns") {
        None => {}
        Some(Value::Null) => keep_null("maxRuns", &mut out),
        Some(v) => {
            let n = v
                .as_u64()
                .filter(|n| *n >= 1)
                .ok_or_else(|| refuse("maxRuns must be a whole number of 1 or more."))?;
            out.insert("maxRuns".into(), json!(n));
        }
    }
    match a.get("endWords") {
        None => {}
        Some(Value::Null) => keep_null("endWords", &mut out),
        Some(Value::String(w)) => {
            screen_label("The end condition", w)?;
            out.insert("endWords".into(), json!(w));
        }
        Some(_) => return Err(refuse("endWords must be text.")),
    }
    // Removing a program is a chat's own to do; setting one is staged (see `stage_programs`).
    for k in PROGRAMS {
        if clearable && a.get(k) == Some(&Value::Null) {
            out.insert(k.into(), Value::Null);
        }
    }
    Ok(out)
}

/// The fields that name a program Helm would start.
const PROGRAMS: [&str; 2] = ["script", "endScript"];

/// The programs a chat asked for, by field.
fn wanted_programs(a: &Value) -> Result<Map<String, Value>, ToolError> {
    let mut out = Map::new();
    for k in PROGRAMS {
        match a.get(k) {
            None | Some(Value::Null) => {}
            Some(Value::String(c)) if !c.trim().is_empty() => {
                out.insert(k.into(), json!(c.trim()));
            }
            Some(_) => {
                return Err(refuse(format!(
                    "{k} is a program and its arguments, as one line of text (null removes it)."
                )))
            }
        }
    }
    Ok(out)
}

/// What to tell the chat about the programs it asked for: they are not saved; the next call is.
fn stage_programs(id: &str, programs: Map<String, Value>) -> Value {
    json!({
        "saved": false,
        "why": "Helm would start a program, so it is not saved until the user approves it on one card. A schedule of kind script waits until then.",
        "nextCall": {
            "tool": "app_stage_settings",
            "changes": {"schedulePrograms": {id: programs}}
        }
    })
}

/// The list of models as the schedule ops take it: a plain id stands for `{model}`.
fn models(a: &Value) -> Result<Option<Value>, ToolError> {
    let Some(v) = a.get("models").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let list = v
        .as_array()
        .ok_or_else(|| refuse("models is a list of model ids, first choice first."))?;
    let entry = |m: &Value| match m {
        Value::String(id) => json!({ "model": id }),
        other => other.clone(),
    };
    Ok(Some(list.iter().map(entry).collect()))
}

/// A prompt that repeats sooner than this is taken for a poll.
const POLL_SECONDS: u64 = 3 * 3600;
/// So many runs in all are not worth a word.
const FEW_RUNS: u64 = 5;

const WHY_MODEL: &str = "For a prompt that repeats more often than every 3 hours: why each run needs a model, in a few words (each run does real work, or the user asked for exactly this). Without it such a schedule is not saved.";

/// What a chat is told when the schedule it asks for would wake a model over and over to look at
/// something: `None` when it would not, or when it said why. `d` is the schedule as it would be
/// saved, with its timing as the op takes it.
fn polls(d: &Value, why: Option<&str>) -> Option<ToolError> {
    let every = d["timing"]["seconds"].as_u64()?;
    let few = d["maxRuns"].as_u64().is_some_and(|n| n <= FEW_RUNS);
    let free = d["models"].as_array().is_some_and(|m| {
        let local = |m: &Value| {
            m["model"]
                .as_str()
                .is_some_and(|id| id.starts_with("local/"))
        };
        !m.is_empty() && m.iter().all(local)
    });
    let said = why.is_some_and(|w| !w.trim().is_empty());
    if d["kind"].as_str().unwrap_or("prompt") != "prompt"
        || every >= POLL_SECONDS
        || few
        || free
        || said
    {
        return None;
    }
    Some(refuse(format!(
        "Not saved: this would wake a model about {} times a day, and most of those runs find \
         nothing new. To wait for a chat, a process, a file or a pull request, call app_wait_for: \
         Helm watches it and wakes you once. To look for something, use kind: \"script\": a \
         program looks for free, and the message is sent only when it finds something. If a model \
         has to look, use destination: \"newChat\" with models that are all local, or run it \
         less often. If every run does real work, or the user asked for exactly this, call this \
         again with whyModel saying so.",
        86_400 / every.max(1)
    )))
}

fn refuse(m: impl Into<String>) -> ToolError {
    ToolError::refused(m)
}

/// An instant given as Unix milliseconds or an ISO 8601 time with an offset.
fn instant(v: &Value, what: &str) -> Result<i64, ToolError> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .ok_or_else(|| refuse(format!("{what} must be a whole number of milliseconds."))),
        Value::String(s) => chrono::DateTime::parse_from_rfc3339(s.trim())
            .map(|d| d.timestamp_millis())
            .map_err(|_| {
                refuse(format!(
                    "{what} must be an ISO 8601 time with an offset, such as 2026-11-02T09:00:00+00:00."
                ))
            }),
        _ => Err(refuse(format!("{what} must be a time."))),
    }
}

/// The agent's timing as the schedules op takes it.
fn timing(v: &Value) -> Result<Value, ToolError> {
    let o = v
        .as_object()
        .ok_or_else(|| refuse("timing must be an object."))?;
    let mut out = Map::new();
    let kind = o.get("kind").and_then(Value::as_str).unwrap_or_default();
    out.insert("kind".into(), json!(kind));
    match kind {
        "once" => {
            let at = match (o.get("at"), o.get("inSeconds").and_then(Value::as_i64)) {
                (Some(at), None) => instant(at, "at")?,
                (None, Some(s)) if s > 0 => s
                    .checked_mul(1000)
                    .and_then(|ms| helm_core::now_ms().checked_add(ms))
                    .ok_or_else(|| refuse("inSeconds is too large."))?,
                _ => return Err(refuse("A one-time timing needs either at or inSeconds.")),
            };
            out.insert("at".into(), json!(at));
        }
        "interval" => {
            let s = o
                .get("seconds")
                .and_then(Value::as_u64)
                .ok_or_else(|| refuse("An interval needs seconds."))?;
            out.insert("seconds".into(), json!(s));
            if let Some(start) = o.get("startAt").filter(|v| !v.is_null()) {
                out.insert("startAt".into(), json!(instant(start, "startAt")?));
            }
        }
        "weekly" | "monthly" => {
            for k in ["hour", "minute", "days"] {
                out.insert(
                    k.into(),
                    o.get(k)
                        .cloned()
                        .ok_or_else(|| refuse(format!("A {kind} timing needs {k}.")))?,
                );
            }
        }
        _ => {
            return Err(refuse(
                "timing.kind must be once, interval, weekly or monthly.",
            ))
        }
    }
    Ok(Value::Object(out))
}

fn iso(ms: i64) -> Value {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| json!(d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)))
        .unwrap_or(Value::Null)
}

/// One schedule as the agent reads it.
fn summary(s: &Value) -> Value {
    let d = &s["definition"];
    let mut out = json!({
        "id": s["id"],
        "title": d["title"],
        "message": d["message"],
        "timing": d["timing"],
        "kind": d["kind"],
        "destination": d["destination"],
        "chatId": d["chatId"],
        "projectId": d["projectId"],
        "chatTitle": s["chatTitle"],
        "state": s["state"],
        "revision": s["revision"],
    });
    if d["kind"] == "script" && d["script"].is_null() && s["state"] == "active" {
        out["waitingFor"] =
            json!("its program, which the user approves once it is staged with app_stage_settings (schedulePrograms)");
    }
    for (k, from) in [
        ("models", &d["models"]),
        ("muted", &d["muted"]),
        ("boardId", &d["boardId"]),
        ("script", &d["script"]),
        ("endAt", &d["endAt"]),
        ("maxRuns", &d["maxRuns"]),
        ("endWords", &d["endWords"]),
        ("endScript", &d["endScript"]),
        ("endedReason", &s["endedReason"]),
        ("runCount", &s["runCount"]),
    ] {
        if !from.is_null() {
            out[k] = from.clone();
        }
    }
    if let Some(ms) = d["endAt"].as_i64() {
        out["endAtUtc"] = iso(ms);
    }
    if let Some(ms) = s["nextRunAt"].as_i64() {
        out["nextRunAt"] = json!(ms);
        out["nextRunAtUtc"] = iso(ms);
    }
    // What it is for, read back: a schedule made with one answers with it, as the tools promise.
    if !d["description"].is_null() {
        out["description"] = d["description"].clone();
    }
    out
}

async fn find(ctx: &ToolCtx, id: &str) -> Result<Value, ToolError> {
    let all = ctx
        .op("schedule_list", json!({"includeInactive": true}))
        .await?;
    all["schedules"]
        .as_array()
        .and_then(|l| l.iter().find(|s| s["id"] == id))
        .cloned()
        .ok_or_else(|| refuse("There is no schedule with that id. List schedules first."))
}

fn id_arg(a: &Value) -> Result<String, ToolError> {
    a.get("scheduleId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| refuse("scheduleId is required."))
}

async fn list(ctx: ToolCtx, a: Value) -> ToolResult {
    let all = a
        .get("includeInactive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let out = ctx
        .op("schedule_list", json!({"includeInactive": all}))
        .await?;
    let schedules: Vec<Value> = out["schedules"]
        .as_array()
        .map(|l| l.iter().map(summary).collect())
        .unwrap_or_default();
    Ok(json!({"schedules": schedules, "nowUtc": iso(out["now"].as_i64().unwrap_or_default())}))
}

async fn create(ctx: ToolCtx, a: Value) -> ToolResult {
    let str_of = |k: &str| a.get(k).and_then(Value::as_str);
    let title = str_of("title").ok_or_else(|| refuse("title is required."))?;
    let description = str_of("description")
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .ok_or_else(|| refuse("description is required."))?;
    let kind = str_of("kind").unwrap_or("prompt");
    let message = match str_of("message") {
        Some(m) => m,
        None if kind == "script" => "",
        None => return Err(refuse("message is required.")),
    };
    screen_label("The title", title)?;
    screen_label("The description", description)?;
    let t = timing(
        a.get("timing")
            .ok_or_else(|| refuse("timing is required."))?,
    )?;
    let destination = str_of("destination").unwrap_or("chat");
    if !["prompt", "reminder", "script"].contains(&kind)
        || !["chat", "newChat"].contains(&destination)
    {
        return Err(refuse(
            "kind is prompt, reminder or script; destination is chat or newChat.",
        ));
    }
    let programs = wanted_programs(&a)?;
    if (kind == "script") != programs.contains_key("script") {
        return Err(refuse(
            "script is the program of a schedule of kind script: pass both or neither.",
        ));
    }
    let new_chat = kind != "reminder" && destination == "newChat";
    // A prompt goes into the chat named, or this one. A reminder may link a chat to open from it.
    let chat = if new_chat {
        ""
    } else {
        str_of("chatId").unwrap_or(&ctx.caller_chat_id)
    };
    let mut args = json!({
        "requestId": match &ctx.tool_call_id {
            Some(id) => format!("tool:{}:{id}", ctx.caller_chat_id),
            None => format!("tool:{}", uuid::Uuid::new_v4()),
        },
        "title": title, "message": message, "description": description, "timing": t,
        "kind": kind, "destination": destination, "chatId": chat,
        "madeInChat": ctx.caller_chat_id,
    });
    if let Some(p) = str_of("projectId") {
        args["projectId"] = json!(p);
    }
    if let Some(o) = args.as_object_mut() {
        o.extend(end_fields(&a, false)?);
    }
    if let Some(m) = models(&a)? {
        args["models"] = m;
    }
    if let Some(m) = a.get("muted").filter(|v| v.is_boolean()) {
        args["muted"] = m.clone();
    }
    if let Some(b) = str_of("boardId") {
        args["boardId"] = json!(b);
    }
    // A prompt that lands somewhere other than this chat says which chat made it.
    if kind != "reminder" && (new_chat || chat != ctx.caller_chat_id) {
        args["createdByChat"] = json!(ctx.caller_chat_id);
    }
    if let Some(e) = polls(&args, str_of("whyModel")) {
        return Err(e);
    }
    let s = ctx.op("schedule_create", args).await?;
    let mut out = json!({"created": summary(&s)});
    if let (false, Some(id)) = (programs.is_empty(), s["id"].as_str()) {
        out["program"] = stage_programs(id, programs);
    }
    Ok(out)
}

async fn update(ctx: ToolCtx, a: Value) -> ToolResult {
    let id = id_arg(&a)?;
    let current = find(&ctx, &id).await?;
    let mut args = Map::new();
    args.insert("scheduleId".into(), json!(id));
    args.insert("revision".into(), current["revision"].clone());
    if let Some(t) = a.get("title").and_then(Value::as_str) {
        screen_label("The title", t)?;
    }
    // An empty description takes it away; null (or nothing) leaves what is there.
    if let Some(v) = a.get("description").filter(|v| !v.is_null()) {
        let d = v
            .as_str()
            .ok_or_else(|| refuse("description must be text."))?;
        let t = d.trim();
        if !t.is_empty() {
            screen_label("The description", t)?;
        }
        args.insert("description".into(), json!(t));
    }
    for k in [
        "title",
        "message",
        "chatId",
        "paused",
        "kind",
        "destination",
        "projectId",
    ] {
        if let Some(v) = a.get(k).filter(|v| !v.is_null()) {
            args.insert(k.into(), v.clone());
        }
    }
    let elsewhere = a
        .get("chatId")
        .and_then(Value::as_str)
        .is_some_and(|c| c != ctx.caller_chat_id)
        || a.get("destination").and_then(Value::as_str) == Some("newChat");
    if elsewhere && a.get("kind").and_then(Value::as_str) != Some("reminder") {
        args.insert("createdByChat".into(), json!(ctx.caller_chat_id));
    }
    if let Some(t) = a.get("timing").filter(|v| !v.is_null()) {
        args.insert("timing".into(), timing(t)?);
    }
    args.extend(end_fields(&a, true)?);
    if let Some(m) = models(&a)? {
        args.insert("models".into(), m);
    }
    if let Some(m) = a.get("muted").filter(|v| v.is_boolean()) {
        args.insert("muted".into(), m.clone());
    }
    // null (or a blank) goes back to the project over the folder.
    if let Some(b) = a.get("boardId") {
        args.insert("boardId".into(), b.clone());
    }
    let programs = wanted_programs(&a)?;
    if args.len() == 2 {
        // Only a program: nothing to save here, the answer is the call that asks for it.
        if !programs.is_empty() {
            return Ok(
                json!({"unchanged": summary(&current), "program": stage_programs(&id, programs)}),
            );
        }
        return Err(refuse(
            "Nothing to change: pass title, message, description, timing, kind, destination, chatId, projectId, boardId, models, muted, script, paused, endAt, maxRuns, endWords or endScript.",
        ));
    }
    // Only a change that could make it a poll is looked at: one that was saved stays editable.
    if ["timing", "kind", "models", "maxRuns"]
        .iter()
        .any(|k| args.contains_key(*k))
    {
        let mut after = current["definition"].clone();
        if let Some(o) = after.as_object_mut() {
            o.extend(args.clone());
        }
        if let Some(e) = polls(&after, a.get("whyModel").and_then(Value::as_str)) {
            return Err(e);
        }
    }
    args.insert("madeInChat".into(), json!(ctx.caller_chat_id));
    let s = ctx.op("schedule_update", Value::Object(args)).await?;
    let mut out = json!({"updated": summary(&s)});
    if !programs.is_empty() {
        out["program"] = stage_programs(&id, programs);
    }
    Ok(out)
}

async fn cancel(ctx: ToolCtx, a: Value) -> ToolResult {
    let id = id_arg(&a)?;
    let current = find(&ctx, &id).await?;
    let s = ctx
        .op(
            "schedule_cancel",
            json!({"scheduleId": id, "revision": current["revision"]}),
        )
        .await?;
    Ok(json!({"cancelled": summary(&s)}))
}

async fn end(ctx: ToolCtx, a: Value) -> ToolResult {
    let id = id_arg(&a)?;
    let mut args = json!({"scheduleId": id});
    if let Some(r) = a.get("reason").and_then(Value::as_str) {
        screen_label("The reason", r)?;
        args["reason"] = json!(r);
    }
    let s = ctx.op("schedule_end", args).await?;
    Ok(json!({"ended": summary(&s)}))
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.async_tool(
        ToolSpec::read(
            "app_list_schedules",
            "List the user's schedules: active and paused ones, or every one with includeInactive. Each has its id, name, message, timing, destination chat and next run.",
            json!({"type": "object", "properties": {"includeInactive": {"type": "boolean"}}, "additionalProperties": false}),
        )
        .self_locking(),
        list,
    )
    .async_tool(
        ToolSpec::write(
            "app_create_schedule",
            format!(
                "Create a schedule that, once, every so often, or on chosen weekdays or days of the month, sends a saved message into a chat (or into a fresh chat in a project), shows it to the user as a reminder note, or runs a program. It runs only while Helm is open and awake. The chat defaults to this one.{EXPLICIT}"
            ),
            json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "description": "A short name, at most 160 characters."},
                    "description": {"type": "string", "description": "What the schedule does and why, in one or two sentences, at most 200 characters. Required."},
                    "message": {"type": "string", "description": "What to send, at most 8000 bytes. Optional for a script."},
                    "timing": timing_schema(),
                    "kind": {"type": "string", "enum": ["prompt", "reminder", "script"], "description": "prompt (default) sends the message to a chat; reminder shows it to the user as a note in Helm and sends nothing; script runs the program in script and sends the message only when it finds something to do, so checking uses no model."},
                    "script": {"type": "string", "description": SCRIPT},
                    "destination": {"type": "string", "enum": ["chat", "newChat"], "description": "chat (default) sends into chatId; newChat starts a fresh chat in projectId for each run, so a prompt can repeat at most hourly."},
                    "chatId": {"type": "string", "description": "The chat to send into; defaults to this chat. For a reminder, the chat to open from the note."},
                    "projectId": {"type": "string", "description": "The folder project a newChat destination starts its chats in."},
                    "boardId": {"type": "string", "description": "newChat only: the board project its chats are listed under, by id. Default: the one over the folder, else the default project."},
                    "models": models_schema("The models a newChat destination opens on, first choice first (at most 4): each run takes the first that can run then. Default: the user's list for schedules."),
                    "muted": {"type": "boolean", "description": "newChat only: its chats start muted, so they notify nobody."},
                    "endAt": {"type": ["string", "integer"], "description": "When the schedule finishes by itself: an ISO 8601 time with an offset, or Unix milliseconds. A run due after it does not happen."},
                    "maxRuns": {"type": "integer", "minimum": 1, "description": "Finish after this many runs have started."},
                    "endWords": {"type": "string", "description": "A condition in plain words. Each run's chat is told to judge it at the end of its turn and to call the end action when it is met. Not for reminders."},
                    "whyModel": {"type": "string", "description": WHY_MODEL},
                    "endScript": {"type": "string", "description": "A program and its arguments that Helm runs before each due run and after each run; exit code 0 finishes the schedule. Staged for approval, as script is."}
                },
                "required": ["title", "description", "timing"],
                "additionalProperties": false
            }),
        )
        .large()
        .self_locking(),
        create,
    )
    .async_tool(
        ToolSpec::write(
            "app_update_schedule",
            format!(
                "Change a schedule's name, description, message, timing, kind, destination, chat, models or program, or pause (paused: true) or resume (paused: false) it, or change how it ends by itself (endAt, maxRuns, endWords, endScript). A new time on a finished schedule leaves it paused until resumed.{EXPLICIT}"
            ),
            json!({
                "type": "object",
                "properties": {
                    "scheduleId": {"type": "string"},
                    "title": {"type": "string"},
                    "description": {"type": "string", "description": "What the schedule does and why, in one or two sentences, at most 200 characters; an empty one takes it away."},
                    "message": {"type": "string"},
                    "timing": timing_schema(),
                    "kind": {"type": "string", "enum": ["prompt", "reminder", "script"]},
                    "script": {"type": ["string", "null"], "description": "The program of a script schedule. A new one is staged for the user to approve (the answer names the call); null removes it, and the schedule waits for one."},
                    "models": models_schema("The models a newChat destination opens on, first choice first; [] goes back to the user's list for schedules."),
                    "muted": {"type": "boolean", "description": "newChat only: its chats start muted, so they notify nobody."},
                    "destination": {"type": "string", "enum": ["chat", "newChat"]},
                    "chatId": {"type": "string"},
                    "projectId": {"type": "string"},
                    "boardId": {"type": ["string", "null"], "description": "newChat only: the board project its chats are listed under, by id; null goes back to the one over the folder."},
                    "paused": {"type": "boolean"},
                    "endAt": {"type": ["string", "integer", "null"], "description": "When the schedule finishes by itself (ISO 8601 with an offset, or Unix milliseconds); null removes it."},
                    "maxRuns": {"type": ["integer", "null"], "minimum": 1, "description": "Finish after this many runs have started; null removes the limit."},
                    "endWords": {"type": ["string", "null"], "description": "A condition in plain words each run's chat judges; null removes it."},
                    "whyModel": {"type": "string", "description": WHY_MODEL},
                    "endScript": {"type": ["string", "null"], "description": "A program Helm runs to check whether the schedule is done (exit code 0 finishes it). A new one is staged for the user to approve (the answer names the call); null removes it."}
                },
                "required": ["scheduleId"],
                "additionalProperties": false
            }),
        )
        .large()
        .self_locking(),
        update,
    )
    .async_tool(
        ToolSpec::write(
            "app_cancel_schedule",
            format!("Cancel a schedule for good; it cannot be resumed.{EXPLICIT}"),
            json!({
                "type": "object",
                "properties": {"scheduleId": {"type": "string"}},
                "required": ["scheduleId"],
                "additionalProperties": false
            }),
        )
        .self_locking(),
        cancel,
    )
    .async_tool(
        ToolSpec::write(
            "app_end_schedule",
            "Finish a schedule because its end condition has been met (a run's end-condition instruction tells you when). It stops running and the user sees a notice with Undo. Pass a short reason.",
            json!({
                "type": "object",
                "properties": {
                    "scheduleId": {"type": "string"},
                    "reason": {"type": "string", "description": "Why it is done, in a few words."}
                },
                "required": ["scheduleId"],
                "additionalProperties": false
            }),
        )
        .self_locking(),
        end,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{CallOrigin, OpInvoker, ToolHandler};
    use std::sync::{Arc, Mutex};

    /// Answers the schedule ops from one stored schedule and records every call.
    struct Fake(Mutex<Vec<(String, Value)>>);
    impl OpInvoker for Fake {
        fn invoke<'a>(
            &'a self,
            op: &'a str,
            args: Value,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Value, helm_ipc::ApiError>> + Send + 'a>,
        > {
            self.0.lock().unwrap().push((op.to_owned(), args.clone()));
            let sched = json!({
                "id": "s1", "revision": 3, "state": "active", "chatTitle": "Work", "nextRunAt": 1_800_000_000_000i64,
                "definition": {"title": "T", "message": "M", "chatId": "c", "timing": {"kind": "once", "at": 1}}
            });
            let out = match op {
                "schedule_list" => {
                    Ok(json!({"schedules": [sched], "templates": [], "now": 1_800_000_000_000i64}))
                }
                "schedule_create" if args["title"] == "bad" => Err(helm_ipc::ApiError::bad_args(
                    "The name must be 1 to 160 characters.",
                )),
                _ => Ok(sched),
            };
            Box::pin(async move { out })
        }
    }

    async fn call(fake: &Arc<Fake>, name: &str, args: Value) -> ToolResult {
        let mut r = HostToolRegistry::new();
        register_host_tools(&mut r);
        let ToolHandler::Async(f) = r.get(name).unwrap().handler.clone() else {
            panic!()
        };
        f(
            ToolCtx {
                caller_chat_id: "me".into(),
                is_child: false,
                tool_call_id: Some("tc1".into()),
                origin: CallOrigin::Agent,
                services: Arc::new(helm_ipc::Services::new()),
                events: Arc::new(helm_ipc::NullSink),
                ops: Some(fake.clone()),
            },
            args,
        )
        .await
    }

    #[tokio::test]
    async fn the_tools_go_through_the_schedule_ops_with_their_rules() {
        let fake = Arc::new(Fake(Mutex::new(vec![])));
        let last = |f: &Arc<Fake>| f.0.lock().unwrap().last().cloned().unwrap();

        // List: the agent sees ids, timing and a readable next run.
        let l = call(&fake, "app_list_schedules", json!({})).await.unwrap();
        assert_eq!(l["schedules"][0]["id"], "s1");
        assert_eq!(l["schedules"][0]["nextRunAtUtc"], "2027-01-15T08:00:00Z");

        // Create: the chat defaults to the caller, the delay becomes an instant, the request id
        // comes from the tool call so a retry is the same schedule.
        let c = call(
            &fake,
            "app_create_schedule",
            json!({"title": "T", "message": "M", "description": "Does T.", "timing": {"kind": "once", "inSeconds": 60}}),
        )
        .await
        .unwrap();
        assert_eq!(c["created"]["id"], "s1");
        let (op, args) = last(&fake);
        assert_eq!(op, "schedule_create");
        assert_eq!(args["chatId"], "me");
        assert_eq!(args["requestId"], "tool:me:tc1");
        assert_eq!(args["description"], "Does T.");
        assert!(args["timing"]["at"].as_i64().unwrap() > helm_core::now_ms());

        // A schedule with no description is refused, and the refusal names the missing field.
        let e = call(
            &fake,
            "app_create_schedule",
            json!({"title": "T", "message": "M", "timing": {"kind": "once", "inSeconds": 60}}),
        )
        .await
        .unwrap_err();
        assert!(e.public.contains("description") && e.changed == crate::Changed::No);

        // A prompt into another chat, or a fresh one, says which chat made it; a reminder does not.
        let make = |extra: Value| {
            let mut a = json!({"title": "T", "message": "M", "description": "Does T.", "timing": {"kind": "interval", "seconds": 86400}});
            a.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            a
        };
        call(
            &fake,
            "app_create_schedule",
            make(json!({"chatId": "other"})),
        )
        .await
        .unwrap();
        assert_eq!(last(&fake).1["createdByChat"], "me");
        assert_eq!(last(&fake).1["madeInChat"], "me");
        call(
            &fake,
            "app_create_schedule",
            make(json!({"destination": "newChat", "projectId": "p"})),
        )
        .await
        .unwrap();
        let (_, a) = last(&fake);
        assert_eq!(
            (
                a["chatId"].as_str(),
                a["projectId"].as_str(),
                a["createdByChat"].as_str()
            ),
            (Some(""), Some("p"), Some("me"))
        );
        call(
            &fake,
            "app_create_schedule",
            make(json!({"kind": "reminder"})),
        )
        .await
        .unwrap();
        let (_, a) = last(&fake);
        assert_eq!(
            (
                a["kind"].as_str(),
                a["chatId"].as_str(),
                a.get("createdByChat")
            ),
            (Some("reminder"), Some("me"), None)
        );
        assert!(
            call(&fake, "app_create_schedule", make(json!({"kind": "nag"})))
                .await
                .is_err()
        );

        // A delay too large to add to the clock is refused, not wrapped.
        assert!(timing(&json!({"kind": "once", "inSeconds": i64::MAX})).is_err());

        // ISO times, weekly and interval timings pass through in the op's shape.
        assert_eq!(
            timing(&json!({"kind": "once", "at": "2026-11-02T09:00:00+01:00"})).unwrap(),
            json!({"kind": "once", "at": 1_793_606_400_000i64})
        );
        assert_eq!(
            timing(&json!({"kind": "weekly", "hour": 9, "minute": 0, "days": [0, 4]})).unwrap(),
            json!({"kind": "weekly", "hour": 9, "minute": 0, "days": [0, 4]})
        );
        assert_eq!(
            timing(&json!({"kind": "monthly", "hour": 10, "minute": 0, "days": [1, 15]})).unwrap(),
            json!({"kind": "monthly", "hour": 10, "minute": 0, "days": [1, 15]})
        );
        assert_eq!(
            timing(&json!({"kind": "interval", "seconds": 600, "startAt": 5})).unwrap(),
            json!({"kind": "interval", "seconds": 600, "startAt": 5})
        );
        for bad in [
            json!({"kind": "once"}),
            json!({"kind": "once", "at": "tomorrow"}),
            json!({"kind": "weekly", "hour": 9}),
            json!({"kind": "monthly", "hour": 9, "minute": 0}),
            json!({"kind": "yearly"}),
        ] {
            let e = timing(&bad).unwrap_err();
            assert_eq!(e.changed, crate::Changed::No, "{bad}");
        }

        // The op's own refusal reaches the agent, and nothing changed.
        let e = call(
            &fake,
            "app_create_schedule",
            json!({"title": "bad", "message": "M", "description": "Does T.", "timing": {"kind": "interval", "seconds": 86400}}),
        )
        .await
        .unwrap_err();
        assert!(e.public.contains("160 characters") && e.changed == crate::Changed::No);

        // Ways to end: a time, a run limit and words go to the op as given; a check program never
        // does. The answer names the staging call instead, so the user approves it on one card.
        let c = call(
            &fake,
            "app_create_schedule",
            make(json!({
                "endAt": "2026-11-02T09:00:00+01:00", "maxRuns": 3,
                "endWords": "all done", "endScript": "node check.js"
            })),
        )
        .await
        .unwrap();
        let (_, a) = last(&fake);
        assert_eq!(
            (
                a["endAt"].as_i64(),
                a["maxRuns"].as_u64(),
                a["endWords"].as_str()
            ),
            (Some(1_793_606_400_000), Some(3), Some("all done"))
        );
        assert!(
            a.get("endScript").is_none(),
            "a program is not saved through the tool"
        );
        let next = &c["program"]["nextCall"];
        assert_eq!(c["program"]["saved"], false);
        assert_eq!(next["tool"], "app_stage_settings");
        assert_eq!(
            next["changes"]["schedulePrograms"]["s1"],
            json!({"endScript": "node check.js"})
        );
        // A schedule that is a program: the program is staged the same way, with the check on the
        // same card; the message may be left out; models go as ids or with an effort.
        let c = call(
            &fake,
            "app_create_schedule",
            json!({
                "title": "T", "description": "Does T.", "timing": {"kind": "monthly", "hour": 9, "minute": 0, "days": [1]},
                "kind": "script", "script": " python new_mail.py ", "endScript": "node check.js",
                "destination": "newChat", "projectId": "p",
                "models": ["opus", {"model": "local/box/small", "effort": "low"}], "muted": true,
                "boardId": "b"
            }),
        )
        .await
        .unwrap();
        let (_, a) = last(&fake);
        assert!(a.get("script").is_none() && a.get("endScript").is_none());
        assert_eq!(
            (a["kind"].as_str(), a["message"].as_str()),
            (Some("script"), Some(""))
        );
        assert_eq!(a["muted"], json!(true));
        assert_eq!(a["boardId"], json!("b"));
        assert_eq!(
            a["models"],
            json!([{"model": "opus"}, {"model": "local/box/small", "effort": "low"}])
        );
        assert_eq!(
            c["program"]["nextCall"]["changes"]["schedulePrograms"]["s1"],
            json!({"script": "python new_mail.py", "endScript": "node check.js"})
        );
        for bad in [
            json!({"maxRuns": 0}),
            json!({"endWords": 4}),
            json!({"endAt": "soon"}),
            json!({"kind": "script"}),
            json!({"script": "node a.js"}),
            json!({"models": "opus"}),
        ] {
            assert!(call(&fake, "app_create_schedule", make(bad)).await.is_err());
        }
        // An update with only a program saves nothing; null removes an ending, and that is saved.
        // A prompt repeated often is saved only with a reason, or when its runs cost nothing or
        // are few; the answer names the calls that look for free.
        let hourly = json!({"kind": "interval", "seconds": 3600});
        for (extra, saved) in [
            (json!({}), false),
            (json!({"whyModel": " "}), false),
            (
                json!({"destination": "newChat", "projectId": "p", "models": ["local/box/small", "sonnet"]}),
                false,
            ),
            (
                json!({"destination": "newChat", "projectId": "p", "models": ["local/box/small"]}),
                true,
            ),
            (json!({"whyModel": "they asked for an hourly one"}), true),
            (json!({"maxRuns": 5}), true),
            (json!({"kind": "reminder"}), true),
            (
                json!({"timing": {"kind": "interval", "seconds": 10_800}}),
                true,
            ),
        ] {
            let mut a = json!({"timing": hourly});
            a.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            match call(&fake, "app_create_schedule", make(a)).await {
                Ok(_) => assert!(saved, "{extra}"),
                Err(e) => {
                    assert!(!saved, "{extra}: {}", e.public);
                    for way in ["app_wait_for", "\"script\"", "whyModel"] {
                        assert!(e.public.contains(way), "{}", e.public);
                    }
                }
            }
        }
        let change = json!({"scheduleId": "s1", "timing": hourly});
        assert!(call(&fake, "app_update_schedule", change).await.is_err());

        let calls = fake.0.lock().unwrap().len();
        let only = call(
            &fake,
            "app_update_schedule",
            json!({"scheduleId": "s1", "endScript": "node x.js"}),
        )
        .await
        .unwrap();
        assert_eq!(
            only["program"]["nextCall"]["changes"]["schedulePrograms"]["s1"]["endScript"],
            "node x.js"
        );
        assert_eq!(
            fake.0.lock().unwrap().len(),
            calls + 1,
            "only the read of the schedule"
        );
        call(
            &fake,
            "app_update_schedule",
            json!({"scheduleId": "s1", "endAt": null, "maxRuns": null, "endWords": null, "endScript": null}),
        )
        .await
        .unwrap();
        let (op, a) = last(&fake);
        assert_eq!(op, "schedule_update");
        for k in ["endAt", "maxRuns", "endWords", "endScript"] {
            assert!(a.get(k).is_some_and(Value::is_null), "{k} is cleared");
        }
        // The end tool passes the agent's short reason on.
        call(
            &fake,
            "app_end_schedule",
            json!({"scheduleId": "s1", "reason": "all done"}),
        )
        .await
        .unwrap();
        let (op, a) = last(&fake);
        assert_eq!(op, "schedule_end");
        assert_eq!(
            (a["scheduleId"].as_str(), a["reason"].as_str()),
            (Some("s1"), Some("all done"))
        );

        // An update's description goes on trimmed; an empty one goes on as it is, to take it away.
        call(
            &fake,
            "app_update_schedule",
            json!({"scheduleId": "s1", "description": "  Does T.  "}),
        )
        .await
        .unwrap();
        assert_eq!(last(&fake).1["description"], "Does T.");
        call(
            &fake,
            "app_update_schedule",
            json!({"scheduleId": "s1", "description": ""}),
        )
        .await
        .unwrap();
        assert_eq!(last(&fake).1["description"], "");

        // Update and cancel quote the revision they just read; an empty update is refused.
        call(
            &fake,
            "app_update_schedule",
            json!({"scheduleId": "s1", "paused": true}),
        )
        .await
        .unwrap();
        let (op, args) = last(&fake);
        assert_eq!(
            (op.as_str(), args["revision"].as_i64()),
            ("schedule_update", Some(3))
        );
        assert!(
            call(&fake, "app_update_schedule", json!({"scheduleId": "s1"}))
                .await
                .is_err()
        );
        call(&fake, "app_cancel_schedule", json!({"scheduleId": "s1"}))
            .await
            .unwrap();
        let (op, args) = last(&fake);
        assert_eq!(
            (op.as_str(), args["revision"].as_i64()),
            ("schedule_cancel", Some(3))
        );
        let e = call(&fake, "app_cancel_schedule", json!({"scheduleId": "nope"}))
            .await
            .unwrap_err();
        assert!(e.public.contains("no schedule"));
    }
}
