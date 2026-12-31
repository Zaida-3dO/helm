//! What chats have. `app_logins` lists, turns off and removes (each with a notice and Undo) and
//! asks for an Approve card to turn one on. The two worker-only tools hand out a sign-in and take
//! its result: the sealed ticket goes to the chat's worker as a line on its stdin
//! ([`TICKET_LINE`]) and never in a tool's answer, which is written to a file the chat can read.

use crate::ops::shown;
use crate::service::{Logins, CHANGED, OUTCOMES};
use crate::store::{self, Login};
use helm_consent::store::{self as consent, NewRequest};
use helm_consent::{AllowKind, AllowKinds, Applier, ApplyJob, Canonical};
use helm_core::db::Database;
use helm_hosttools::lines::Broadcaster;
use helm_hosttools::{
    Condition, HostToolRegistry, SettingsExtension, StagedPart, ToolCtx, ToolError, ToolResult,
    ToolSpec,
};
use helm_ipc::AppEvent;
use rusqlite::Transaction;
use serde_json::{json, Value};
use std::sync::Arc;

/// The tool chats have.
pub const TOOL: &str = "app_logins";
/// The worker's tool that asks for a sign-in.
pub const TICKET_TOOL: &str = "app_login_ticket";
/// The worker's tool that says how it ended.
pub const RESULT_TOOL: &str = "app_login_result";
/// The worker line that carries the ticket.
pub const TICKET_LINE: &str = "mcp_login_ticket";
/// The consent kind of turning a login on.
pub const KIND: &str = "saved_login_on";
/// The change-ring key that carries Undo for turning off and removing.
pub const KEY: &str = "savedLogins";

fn text<'a>(a: &'a Value, k: &str) -> &'a str {
    a.get(k).and_then(Value::as_str).unwrap_or("")
}

fn refused(why: impl Into<String>) -> ToolError {
    ToolError::refused(format!("[Helm] {}", why.into()))
}

fn logins(ctx: &ToolCtx) -> Result<Arc<Logins>, ToolError> {
    ctx.services
        .get::<Logins>()
        .ok_or_else(|| refused("Saved logins are not available here."))
}

/// A login's state as the change ring keeps it.
fn state(l: &Login) -> Value {
    json!({"id": l.id, "label": l.label, "on": l.enabled, "removed": l.removed_at.is_some()})
}

fn named(logins: &Logins, label: &str) -> Result<Login, ToolError> {
    logins
        .db
        .snapshot(|tx| store::by_label(tx, label))
        .map_err(|e: rusqlite::Error| refused(e.to_string()))?
        .ok_or_else(|| {
            refused("There is no saved login by that name. app_logins with action list shows them.")
        })
}

fn file_card(ctx: &ToolCtx, login: &Login, reason: &str) -> ToolResult {
    let (Some(db), Some(kinds)) = (
        ctx.services.get::<Database>(),
        ctx.services.get::<AllowKinds>(),
    ) else {
        return Err(refused("Approve cards are not available here."));
    };
    let reason = if reason.trim().is_empty() {
        "A chat asked to use this saved login again."
    } else {
        reason
    };
    let target = json!({ "id": login.id });
    let r = consent::request(
        &db,
        &kinds,
        NewRequest {
            chat_id: &ctx.caller_chat_id,
            kind: KIND,
            target: &target,
            reason,
            evidence: "",
            grant_minutes: None,
            tool_use_id: ctx.tool_call_id.as_deref(),
        },
        helm_core::now_ms(),
    )
    .map_err(|r| refused(r.0))?;
    ctx.events
        .emit(AppEvent::new("consent").with("chatId", ctx.caller_chat_id.clone()));
    if let Some(w) = ctx.services.get::<helm_consent::ConsentWake>() {
        w.0.notify_one();
    }
    Ok(json!({
        "requestId": r.id,
        "state": "pending",
        "note": "The user sees an Approve card; the outcome reaches you as a note.",
    }))
}

fn manage(ctx: &ToolCtx, a: Value) -> ToolResult {
    let logins = logins(ctx)?;
    let now = helm_core::now_ms();
    let action = text(&a, "action");
    if action == "list" {
        let all = logins.list(now).map_err(|e| refused(e.message))?;
        let rows: Vec<Value> = all
            .iter()
            .map(|l| {
                let mut row = shown(l);
                row.as_object_mut().map(|o| o.remove("id"));
                row
            })
            .collect();
        return Ok(json!({ "logins": rows }));
    }
    if !["turn_off", "remove", "turn_on"].contains(&action) {
        return Err(refused("action is list, turn_off, remove or turn_on."));
    }
    let login = named(&logins, text(&a, "login"))?;
    if action == "turn_on" {
        if login.enabled && login.paused.is_none() {
            return Err(refused(format!("{} is already on.", login.label)));
        }
        return file_card(ctx, &login, text(&a, "reason"));
    }
    if action == "turn_off" && !login.enabled {
        return Err(refused(format!("{} is already off.", login.label)));
    }
    let before = state(&login);
    let done = if action == "remove" {
        logins.remove(&login.id, now)
    } else {
        logins.set_enabled(&login.id, false)
    };
    done.map_err(|e| refused(e.message))?;
    let after = logins
        .db
        .snapshot(|tx| store::by_id(tx, &login.id))
        .map_err(|e: rusqlite::Error| ToolError::maybe(e.to_string()))?
        .map(|l| state(&l))
        .unwrap_or(Value::Null);
    let told = helm_hosttools::settings::record_external_change(ctx, KEY, before, after).is_ok();
    Ok(json!({
        "done": action,
        "login": login.label,
        "undo": told,
        "note": if action == "remove" { "The user can undo this for a day." } else { "The user can undo this." },
    }))
}

/// The server the worker names must be an enabled built-in browser Helm runs itself: only that
/// one holds the key a ticket is sealed with.
fn ticket(ctx: &ToolCtx, a: Value) -> ToolResult {
    let logins = logins(ctx)?;
    let server_id = text(&a, "serverId").to_owned();
    helm_mcp::owner_step::ticket_server(ctx, &server_id)?;
    let lease = text(&a, "leaseKey").to_owned();
    if !(1..=200).contains(&lease.chars().count()) || lease.chars().any(char::is_control) {
        return Err(refused("The sign-in names no tab."));
    }
    let key = helm_mcp::owner_step::grant_key().ok_or_else(|| {
        refused("Helm could not make a key this time it started, so no saved login can be used.")
    })?;
    let workers = ctx
        .services
        .get::<Broadcaster>()
        .ok_or_else(|| refused("The chat could not be reached."))?;
    let issued = logins
        .issue(
            &ctx.caller_chat_id,
            &lease,
            text(&a, "login"),
            key,
            helm_core::now_ms(),
        )
        .map_err(refused)?;
    let line = json!({
        "type": TICKET_LINE,
        "ticketId": issued.id,
        "serverId": server_id,
        "leaseKey": lease,
        "ticket": issued.ticket,
    });
    if !workers.0.send_to_worker(&ctx.caller_chat_id, &line) {
        logins.withdraw(&issued.id);
        return Err(refused(
            "The chat is not running, so nothing was signed in.",
        ));
    }
    Ok(json!({ "delivered": true, "ticketId": issued.id }))
}

fn result(ctx: &ToolCtx, a: Value) -> ToolResult {
    logins(ctx)?
        .result(
            &ctx.caller_chat_id,
            text(&a, "ticketId"),
            text(&a, "outcome"),
            helm_core::now_ms(),
        )
        .map_err(refused)?;
    Ok(json!({ "received": true }))
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.blocking(
        ToolSpec::write(
            TOOL,
            "The website logins the user saved in Helm (Settings > Passwords). You never see a password: to sign in, call the browser's browser_sign_in with action \"saved_login\" and login set to the label. list: label, site, username, whether it is on, last used. turn_off and remove are done at once, with Undo for the user. turn_on shows the user an Approve card. To add one, app_stage_settings {\"credentials\": {\"for\": \"passwords\", \"site\": ..., \"username\": ...}} opens the page where they type it.",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "turn_off", "remove", "turn_on"]},
                    "login": {"type": "string", "maxLength": 300, "description": "The login's label, from list."},
                    "reason": {"type": "string", "maxLength": 1000, "description": "For turn_on: why, for the user's card."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
        manage,
    );
    r.blocking(
        ToolSpec::write(
            TICKET_TOOL,
            "Worker-only: asks for one sign-in with a saved login. Chats and agents never see this tool.",
            json!({
                "type": "object",
                "properties": {
                    "serverId": {"type": "string"},
                    "leaseKey": {"type": "string"},
                    "login": {"type": "string", "maxLength": 300}
                },
                "required": ["serverId", "leaseKey", "login"],
                "additionalProperties": false
            }),
        )
        .when(Condition::Worker),
        ticket,
    );
    r.blocking(
        ToolSpec::write(
            RESULT_TOOL,
            "Worker-only: says how a sign-in with a saved login ended. Chats and agents never see this tool.",
            json!({
                "type": "object",
                "properties": {
                    "ticketId": {"type": "string", "maxLength": 64},
                    "outcome": {"type": "string", "enum": OUTCOMES}
                },
                "required": ["ticketId", "outcome"],
                "additionalProperties": false
            }),
        )
        .when(Condition::Worker),
        result,
    );
}

// ---- the turn-on card ---------------------------------------------------------------------

fn canonical(tx: &Transaction<'_>, _chat: &str, t: &Value) -> Result<Canonical, String> {
    let l = store::by_id(tx, text(t, "id"))
        .map_err(|e| e.to_string())?
        .filter(|l| l.removed_at.is_none())
        .ok_or("That login is no longer saved.")?;
    let mut details = vec![
        "Chats could then have your browser sign in with the saved password. They never see it."
            .to_owned(),
    ];
    match l.paused.as_deref() {
        Some(store::WRONG_PASSWORD) => details.push(
            "It is paused because the site said the password was wrong: trying again could lock the account.".to_owned(),
        ),
        Some(_) => details.push("It is paused because two sign-ins in a row did not work.".to_owned()),
        None => {}
    }
    Ok(Canonical {
        target: json!({ "id": l.id }),
        summary: format!("Let chats sign in to {} as {}", l.label, l.username),
        fixed_form: String::new(),
        details,
    })
}

struct TurnOn;

impl Applier for TurnOn {
    fn staged_with(&self) -> &'static str {
        "app_logins with action turn_on"
    }

    fn apply(&self, job: &ApplyJob<'_>) -> String {
        let Some(logins) = job.services.get::<Logins>() else {
            return "Not done: saved logins are not available.".into();
        };
        match logins.set_enabled(text(job.target, "id"), true) {
            Ok(()) => "Done. The saved login is on.".into(),
            Err(e) => format!("Not done: {}", e.message),
        }
    }
}

pub fn register_allow_kinds(k: &mut AllowKinds) {
    k.register_applying(
        AllowKind {
            id: KIND,
            label: "Let chats use a saved login",
            accepts_words: false,
            canonical,
        },
        Arc::new(TurnOn),
    );
}

// ---- undo ---------------------------------------------------------------------------------

/// Carries Undo for what `app_logins` changed; not a setting a chat reads or writes.
pub fn settings_extension() -> Arc<dyn SettingsExtension> {
    Arc::new(Undo)
}

struct Undo;

impl SettingsExtension for Undo {
    fn keys(&self) -> Vec<&'static str> {
        vec![KEY]
    }

    fn listed(&self, _key: &str) -> bool {
        false
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == KEY).then(|| {
            json!({"type": "object", "default": {}, "about": "The saved logins: use app_logins."})
        })
    }

    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        &[]
    }

    fn read(&self, _tx: &Transaction<'_>, _key: &str) -> Value {
        json!({})
    }

    fn apply(
        &self,
        _tx: &Transaction<'_>,
        _key: &str,
        _value: &Value,
    ) -> Result<(Value, Value), String> {
        Err("Saved logins are changed with app_logins.".into())
    }

    fn unchanged_since(&self, tx: &Transaction<'_>, _key: &str, after: &Value) -> Option<bool> {
        let now = store::by_id(tx, text(after, "id")).ok().flatten();
        Some(now.is_some_and(|l| state(&l) == *after))
    }

    fn restore(&self, tx: &Transaction<'_>, _key: &str, value: &Value) -> Result<(), String> {
        let id = text(value, "id");
        let on = value.get("on").and_then(Value::as_bool) == Some(true);
        let fail = |e: rusqlite::Error| e.to_string();
        if !store::restore(tx, id).map_err(fail)? {
            return Err("That login is no longer kept.".into());
        }
        // Only the switch goes back: a pause stays, so Undo never retries a refused password.
        tx.execute(
            "UPDATE saved_logins SET enabled = ?2 WHERE id = ?1",
            rusqlite::params![id, on],
        )
        .map_err(fail)?;
        Ok(())
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new(CHANGED)
    }
}
