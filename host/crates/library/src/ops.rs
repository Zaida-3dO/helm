//! The Library's window ops: `library_status`, `library_list`, `library_albums`, `library_item`
//! and `library_seen`.
//!
//! All of them read the mirror, never the hub: the list a window shows is the mirror's, and the
//! hub is only asked about its own status (and remembered knobs). The default view is decided
//! here, machine-side: a list naming no one shows Shared items plus this person's own personal
//! ones; naming a person (`me`, `any` or a name) shows that person's.

use crate::{store, sync};
use helm_ipc::{ApiError, OpClass, OpCtx};
use serde_json::{json, Value};

pub fn register_ops(reg: &mut helm_ipc::OpRegistry) {
    reg.blocking("library_status", OpClass::Blocking, status)
        .blocking("library_list", OpClass::Blocking, list)
        .blocking("library_albums", OpClass::Blocking, albums)
        .blocking("library_item", OpClass::Blocking, item)
        .blocking("library_seen", OpClass::Maintenance, seen);
}

/// The Library service, or a plain refusal for a Helm without one.
fn library(ctx: &OpCtx) -> Result<std::sync::Arc<sync::Library>, ApiError> {
    ctx.services
        .get::<sync::Library>()
        .ok_or_else(|| ApiError::new("refused", "The Library is not available on this Helm."))
}

/// `library_status {}`: whether the household library can be reached, and the hub's own numbers.
pub(crate) fn status(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let seq = store::seq(&db);
    let unseen = store::unseen(&db);
    let Some(lib) = ctx.services.get::<sync::Library>() else {
        return Ok(json!({
            "configured": false, "reachable": false, "peerAccess": false,
            "seq": seq, "unseen": unseen,
        }));
    };
    let mut out = json!({
        "configured": lib.configured(),
        "reachable": false,
        "peerAccess": false,
        "seq": seq,
        "unseen": unseen,
    });
    match lib.status() {
        Ok(v) => {
            out["configured"] = json!(true);
            out["reachable"] = json!(true);
            out["peerAccess"] = json!(true);
            for key in ["inboxDays", "maxItemBytes", "quotaBytes", "usedBytes"] {
                if let Some(x) = v.get(key) {
                    out[key] = x.clone();
                }
            }
            // The expiry marks need the hub's inbox-days knob; remember it for the mirror.
            if let Some(days) = v.get("inboxDays").and_then(Value::as_i64) {
                store::set_inbox_days(&db, days);
            }
        }
        Err(e) => {
            // The hub answered (a refusal): it is reachable, but this computer's token does not
            // reach the household's library.
            out["reachable"] = json!(e.status().is_some());
        }
    }
    Ok(out)
}

/// `library_list {album?, query?, person?, kind?, since?, limit?, cursor?}`: one page of items,
/// newest first.
pub(crate) fn list(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let view = view_for(ctx, &lib, &args)?;
    let limit = args
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(50)
        .clamp(1, 100);
    let offset = args
        .get("cursor")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let q = store::ListQuery {
        album: args.get("album").and_then(Value::as_str),
        query: args.get("query").and_then(Value::as_str),
        kind: args.get("kind").and_then(Value::as_str),
        since: args.get("since").and_then(Value::as_str),
        limit,
        offset,
    };
    let page = store::list(&db, &view, &q).map_err(internal)?;
    Ok(json!({ "items": page.items, "cursor": page.cursor }))
}

/// `library_albums {person?}`: the albums a view shows, each with its live item count.
pub(crate) fn albums(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let view = view_for(ctx, &lib, &args)?;
    let albums = store::albums(&db, &view).map_err(internal)?;
    Ok(json!({ "albums": albums }))
}

/// `library_item {id}`: one item as the mirror holds it.
pub(crate) fn item(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let lib = library(ctx)?;
    let id = args
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_args("Expected id."))?;
    let me = own_person(ctx, &lib);
    match store::one(&db, id, me).map_err(internal)? {
        Some(item) => Ok(json!({ "item": item })),
        None => Err(ApiError::new(
            "not_found",
            "That item is no longer in the Library.",
        )),
    }
}

/// `library_seen {}`: the Library was opened; the unseen count goes back to nothing.
pub(crate) fn seen(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    if let Some(lib) = ctx.services.get::<sync::Library>() {
        lib.seen();
    } else if let Some(db) = ctx.services.get::<helm_core::db::Database>() {
        store::mark_seen(&db);
    }
    Ok(json!({}))
}

fn internal(e: rusqlite::Error) -> ApiError {
    ApiError::internal(e.to_string())
}

/// The view a `person` argument asks for: none shows Shared plus this person's own, `me` shows
/// this person's, `any` shows everyone's, and a name shows that person's. A name nobody is
/// linked to shows nothing (an empty list), not everything.
fn view_for(ctx: &OpCtx, lib: &sync::Library, args: &Value) -> Result<store::View, ApiError> {
    let me = own_person(ctx, lib);
    match args
        .get("person")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => Ok(store::View::Default(me)),
        Some("me") => Ok(store::View::Person(me.unwrap_or(i64::MIN))),
        Some("any") => Ok(store::View::All),
        Some(name) => Ok(store::View::Person(
            person_by_name(ctx, name).unwrap_or(i64::MIN),
        )),
    }
}

/// This PC's person on the hub: the saved link first, the home profile's person after it.
fn own_person(ctx: &OpCtx, lib: &sync::Library) -> Option<i64> {
    if let Ok(p) = lib.person().parse::<i64>() {
        if p > 0 {
            return Some(p);
        }
    }
    let db = ctx.services.get::<helm_core::db::Database>()?;
    db.snapshot(|tx| helm_profiles::store::home(tx))
        .ok()
        .flatten()
        .and_then(|p| p.hub_person_id)
        .and_then(|s| s.parse().ok())
}

/// The hub person a named profile belongs to, by name (case aside), if it is linked to one.
fn person_by_name(ctx: &OpCtx, name: &str) -> Option<i64> {
    let db = ctx.services.get::<helm_core::db::Database>()?;
    db.snapshot(|tx| -> rusqlite::Result<Option<i64>> {
        let profiles = helm_profiles::store::list(tx)?;
        Ok(profiles
            .into_iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .and_then(|p| p.hub_person_id)
            .and_then(|s| s.parse().ok()))
    })
    .ok()
    .flatten()
}
