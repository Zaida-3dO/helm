//! The `api` ops of Settings > Passwords. No op returns a password, and all of them answer only a
//! Helm window: host tools cannot run them ([`helm_ipc::OpRegistry::window_only`]).
//!
//! | Op | Arguments | Answer |
//! |---|---|---|
//! | `logins_list` | | `{logins}` |
//! | `logins_save` | `{site, username, password}` | `{login, note?}` |
//! | `logins_set_enabled` | `{id, enabled}` | `{}` |
//! | `logins_delete` | `{id}` | `{}` |
//! | `logins_undo` | `{id}` | `{}` |

use crate::secret::Password;
use crate::service::Logins;
use crate::store::Login;
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use serde_json::{json, Value};
use std::sync::Arc;

pub const SAVE: &str = "logins_save";

/// A login as the window and a chat see it.
pub(crate) fn shown(l: &Login) -> Value {
    json!({
        "id": l.id,
        "label": l.label,
        "site": l.site,
        "username": l.username,
        "enabled": l.enabled,
        "paused": l.paused,
        "lastUsed": l.last_used,
    })
}

fn logins(ctx: &OpCtx) -> Result<Arc<Logins>, ApiError> {
    ctx.services.need::<Logins>()
}

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_args(format!("{key} is needed.")))
}

fn list(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let all = logins(ctx)?.list(helm_core::now_ms())?;
    Ok(json!({ "logins": all.iter().map(shown).collect::<Vec<_>>() }))
}

fn save(ctx: &OpCtx, mut args: Value) -> Result<Value, ApiError> {
    // Read by hand: a decoder's own error would quote what it could not read.
    let password = match args.as_object_mut().and_then(|o| o.remove("password")) {
        Some(Value::String(s)) => Password::new(s).map_err(ApiError::bad_args)?,
        _ => return Err(ApiError::bad_args("Type the password.")),
    };
    let (login, note) = logins(ctx)?.save(
        text(&args, "site")?,
        text(&args, "username")?,
        &password,
        helm_core::now_ms(),
    )?;
    Ok(json!({ "login": shown(&login), "note": note }))
}

fn set_enabled(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let on = args
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_args("enabled is needed."))?;
    logins(ctx)?.set_enabled(text(&args, "id")?, on)?;
    Ok(json!({}))
}

fn delete(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    logins(ctx)?.remove(text(&args, "id")?, helm_core::now_ms())?;
    Ok(json!({}))
}

fn undo(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    logins(ctx)?.undo_remove(text(&args, "id")?, helm_core::now_ms())?;
    Ok(json!({}))
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("logins_list", OpClass::Blocking, list)
        .blocking(SAVE, OpClass::Maintenance, save)
        .blocking("logins_set_enabled", OpClass::Maintenance, set_enabled)
        .blocking("logins_delete", OpClass::Maintenance, delete)
        .blocking("logins_undo", OpClass::Maintenance, undo);
    for op in [
        "logins_list",
        SAVE,
        "logins_set_enabled",
        "logins_delete",
        "logins_undo",
    ] {
        reg.window_only(op);
    }
}
