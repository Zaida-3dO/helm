//! The ops behind Settings > Pay as you go and the card of a media run. None of them returns a
//! key, and their errors never carry what was typed.

use crate::fal::{self, Trouble};
use crate::keys::{self, Service};
use crate::openrouter::{self, FRESH_FOR_SEARCH};
use crate::service::Paid;
use crate::store;
use crate::types::{PaidModelsFound, PaidTest};
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

fn paid(ctx: &OpCtx) -> Result<Arc<Paid>, ApiError> {
    ctx.services.need::<Paid>()
}

fn to_value<T: Serialize>(v: &T) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
}

/// Read the arguments; a failure never echoes them (a key may be among them).
fn args<T: for<'de> Deserialize<'de>>(v: Value, shape: &str) -> Result<T, ApiError> {
    serde_json::from_value(v).map_err(|_| ApiError::bad_args(format!("Expected {shape}.")))
}

fn view(paid: &Paid) -> Result<Value, ApiError> {
    to_value(&paid.view().map_err(ApiError::internal)?)
}

fn get(ctx: &OpCtx, _: Value) -> Result<Value, ApiError> {
    view(&*paid(ctx)?)
}

fn save(ctx: &OpCtx, v: Value) -> Result<Value, ApiError> {
    let paid = paid(ctx)?;
    if !v.is_object() {
        return Err(ApiError::bad_args("Expected the fields to change."));
    }
    let saved = paid
        .db
        .write(|tx| {
            Ok::<_, rusqlite::Error>(
                match crate::ext::apply_patch(&store::load(tx), &v, &paid.private) {
                    Ok(after) => store::save(tx, &after).map(|()| None)?,
                    Err(why) => Some(why),
                },
            )
        })
        .map_err(|_| ApiError::internal("The settings could not be saved."))?;
    if let Some(why) = saved {
        return Err(ApiError::bad_args(why));
    }
    paid.changed(None);
    view(&paid)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyArgs {
    service: Service,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceArgs {
    service: Service,
}

const SERVICE: &str = "service (openrouter or fal)";

fn set_key(ctx: &OpCtx, v: Value) -> Result<Value, ApiError> {
    let a: KeyArgs = args(v, "service (openrouter or fal) and key")?;
    let paid = paid(ctx)?;
    keys::set(&paid.creds, a.service, &a.key).map_err(ApiError::bad_args)?;
    paid.changed(None);
    view(&paid)
}

fn forget_key(ctx: &OpCtx, v: Value) -> Result<Value, ApiError> {
    let a: ServiceArgs = args(v, SERVICE)?;
    let paid = paid(ctx)?;
    keys::forget(&paid.creds, a.service).map_err(ApiError::internal)?;
    paid.changed(None);
    view(&paid)
}

/// Ask the service about the saved key. Costs nothing. A refusal is an answer, not an error, so
/// the page can show it beside the button.
fn test(ctx: &OpCtx, v: Value) -> Result<Value, ApiError> {
    let a: ServiceArgs = args(v, SERVICE)?;
    let paid = paid(ctx)?;
    let Some(key) = keys::read(&paid.creds, a.service) else {
        return to_value(&PaidTest {
            ok: false,
            message: format!("No {} key is saved.", a.service.name()),
        });
    };
    let said = match a.service {
        Service::OpenRouter => openrouter::test_key(&paid.bases.openrouter, &key),
        Service::Fal => fal::prices(&paid.bases, &key, &["kling/v4/image-to-video"])
            .map(|_| "The key works.".to_owned())
            .map_err(|t| match t {
                Trouble::Passing(why) | Trouble::Refused(_, why) => why,
            }),
    };
    to_value(&match said {
        Ok(message) => PaidTest { ok: true, message },
        Err(message) => PaidTest { ok: false, message },
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    #[serde(default)]
    refresh: bool,
}

fn search(ctx: &OpCtx, v: Value) -> Result<Value, ApiError> {
    let a: SearchArgs = args(v, "query")?;
    let paid = paid(ctx)?;
    let age = if a.refresh { 0 } else { FRESH_FOR_SEARCH };
    let read = paid.catalogue.refresh(age);
    // A list read earlier still answers; the few known from the start are not a search.
    if let (Err(why), false) = (read, paid.catalogue.was_read()) {
        return Err(ApiError::new("unavailable", why));
    }
    let ready = paid.has_key(Service::OpenRouter);
    to_value(&PaidModelsFound {
        models: paid
            .catalogue
            .search(&a.query)
            .iter()
            .map(|m| m.info(ready))
            .collect(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunArgs {
    chat_id: String,
    run_id: String,
}

fn run_get(ctx: &OpCtx, v: Value) -> Result<Value, ApiError> {
    let a: RunArgs = args(v, "chatId and runId")?;
    let run = paid(ctx)?
        .run_view(&a.chat_id, &a.run_id)
        .map_err(|why| ApiError::new("not_found", why))?;
    to_value(&run)
}

fn run_stop(ctx: &OpCtx, v: Value) -> Result<Value, ApiError> {
    let a: RunArgs = args(v, "chatId and runId")?;
    let run = paid(ctx)?
        .stop_run(&a.chat_id, &a.run_id)
        .map_err(|why| ApiError::new("not_found", why))?;
    to_value(&run)
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("paid_get", OpClass::Blocking, get)
        .blocking("paid_save", OpClass::Maintenance, save)
        .blocking("paid_set_key", OpClass::Maintenance, set_key)
        .blocking("paid_forget_key", OpClass::Maintenance, forget_key)
        .blocking("paid_test", OpClass::Blocking, test)
        .blocking("paid_models_search", OpClass::Blocking, search)
        .blocking("paid_run_get", OpClass::Blocking, run_get)
        .blocking("paid_run_stop", OpClass::Blocking, run_stop);
}
