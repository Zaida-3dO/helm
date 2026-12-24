//! The `api` ops for Settings > Local models.
//!
//! | Op | Class | Args | Result |
//! |---|---|---|---|
//! | `local_models_state` | blocking | none | `LocalModelsState` |
//! | `local_models_save` | maintenance | `{servers?, ollamaContext?, keepAliveMinutes?, strataNeedGb?, speechReserveGb?, tools?, compareWith?, games?, gameLiftMinutes?, restartTask?, pauseFile?}` | `LocalModelsState` |
//! | `local_server_key_set` | maintenance | `{serverId, key}` | `LocalModelsState` |
//! | `local_server_key_forget` | maintenance | `{serverId}` | `LocalModelsState` |
//! | `local_server_test` | blocking | `{serverId}` | `TestResult` |
//! | `local_models_refresh` | blocking | none | `RefreshResult` |
//! | `local_models_check` | blocking | none | `RefreshResult`: every server asked again, none started |
//! | `local_lock_state` | blocking | none | `LockView` |
//! | `local_unload` | blocking | none | `LockView` with `working` true; refused when local models are already unloaded |
//! | `local_reload` | blocking | none | `LockView` |
//! | `local_hold_set` | blocking | `{reason, hours?}` | `LockView` with the hold in it |
//! | `local_hold_clear` | blocking | none | `LockView` |
//!
//! No op returns a key: the state only says whether one is set. Test, refresh, check and unload
//! are the only ops that contact a server, and they do so only when called. A refresh may start a
//! server that is set to start when needed; a check never does, so the model picker can run one
//! each time its Local section opens. An unload stores the lock and
//! returns at once; the unloading runs off the op, and the `local_lock` event says when it is done.

use crate::hold::{ClearArgs, HoldArgs};
use crate::service::LocalService;
use crate::settings::Changes;
use crate::types::{KeyArgs, RefreshResult, ServerIdArgs};
use helm_chats::local::LocalModels;
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;

fn svc(ctx: &OpCtx) -> Result<Arc<LocalService>, ApiError> {
    ctx.services.need::<LocalService>()
}

fn parse<T: DeserializeOwned>(args: Value, op: &str) -> Result<T, ApiError> {
    serde_json::from_value(args)
        .map_err(|e| ApiError::bad_args(format!("{op} was given arguments it does not take: {e}")))
}

fn to_value<T: Serialize>(v: &T) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
}

fn refused(message: String) -> ApiError {
    ApiError::new("refused", message)
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("local_models_state", OpClass::Blocking, |ctx, _| {
        to_value(&svc(ctx)?.view())
    })
    .blocking("local_models_save", OpClass::Maintenance, |ctx, args| {
        let changes: Changes = parse(args, "local_models_save")?;
        to_value(&svc(ctx)?.save(&changes).map_err(refused)?)
    })
    .blocking("local_server_key_set", OpClass::Maintenance, |ctx, args| {
        // A bad argument must not echo the key back in its message.
        let a: KeyArgs = serde_json::from_value(args).map_err(|_| {
            ApiError::bad_args("local_server_key_set takes {serverId, key}, both text.")
        })?;
        let s = svc(ctx)?;
        s.set_key(&a.server_id, &a.key).map_err(refused)?;
        to_value(&s.view())
    })
    .blocking(
        "local_server_key_forget",
        OpClass::Maintenance,
        |ctx, args| {
            let a: ServerIdArgs = parse(args, "local_server_key_forget")?;
            let s = svc(ctx)?;
            s.forget_key(&a.server_id).map_err(refused)?;
            to_value(&s.view())
        },
    )
    .blocking("local_server_test", OpClass::Blocking, |ctx, args| {
        let a: ServerIdArgs = parse(args, "local_server_test")?;
        to_value(&svc(ctx)?.test(&a.server_id).map_err(refused)?)
    })
    .blocking("local_models_refresh", OpClass::Blocking, |ctx, _| {
        let s = svc(ctx)?;
        to_value(&RefreshResult {
            models: s.refresh(),
            notes: s.notes(),
        })
    })
    .blocking("local_models_check", OpClass::Blocking, |ctx, _| {
        // Each enabled server is asked at once, so one that does not answer holds up none of the
        // others; what they said replaces the last-seen list (loaded, windows), as a refresh does.
        let s = svc(ctx)?;
        let st = s.settings();
        std::thread::scope(|sc| {
            for server in st.servers.iter().filter(|x| x.enabled) {
                let (s, st) = (&s, &st);
                sc.spawn(move || s.refresh_one(st, server));
            }
        });
        to_value(&RefreshResult {
            models: LocalModels::catalogue(&*s, false),
            notes: s.server_notes(),
        })
    })
    .blocking("local_lock_state", OpClass::Blocking, |ctx, _| {
        to_value(&svc(ctx)?.lock_view())
    })
    .blocking("local_unload", OpClass::Blocking, |ctx, _| {
        to_value(&svc(ctx)?.unload().map_err(refused)?)
    })
    .blocking("local_reload", OpClass::Blocking, |ctx, _| {
        to_value(&svc(ctx)?.reload())
    })
    .blocking("local_hold_set", OpClass::Blocking, |ctx, args| {
        let a: HoldArgs = parse(args, "local_hold_set")?;
        to_value(
            &svc(ctx)?
                .set_hold(&a.reason, a.hours, a.owner_chat_id)
                .map_err(refused)?,
        )
    })
    .blocking("local_hold_clear", OpClass::Blocking, |ctx, args| {
        // An agent call comes through the tool layer with its own chat id; the app sends none.
        let a: ClearArgs = parse(args, "local_hold_clear")?;
        to_value(
            &svc(ctx)?
                .clear_hold(a.by_chat_id.as_deref())
                .map_err(refused)?,
        )
    });
}
