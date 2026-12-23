//! The household library: the hub's shelf of pictures and files, mirrored on this PC.
//!
//! The phone's share sheet uploads to the hub; every computer keeps a copy of the list (the
//! mirror) so its windows answer without the hub, and the hub is asked only about its own numbers
//! and for the changes it announces. The hub is reached only through the relay's plain-http
//! client, so its token never leaves that crate.
//!
//! | Module | What |
//! |---|---|
//! | [`store`] | the mirror's tables and queries: applying a changes page, the list with its filters and default view, the albums, one item |
//! | [`sync`] | the mirror's sync: pages from the hub applied one transaction at a time, `library_changed {seq}` after each, and the hook the fetch and arrival layers plug into |
//! | `ops` | `library_status`, `library_list`, `library_albums`, `library_item`, `library_seen` |
//! | `tools` | this crate's host tools (none yet) |
//!
//! A personal item is a default view, never a permission: a list naming no one shows Shared items
//! plus this person's own; naming a person shows theirs.

pub mod ops;
pub mod store;
pub mod sync;
pub mod tools;

#[cfg(test)]
mod tests;

pub use sync::{Library, Page, SyncHook};

use helm_core::db::MigrationRegistry;
use helm_ipc::{EventSink, OpRegistry, Services};
use std::sync::Arc;

/// The mirror's tables ([`store`]), registered with the app's migrations.
pub fn register_migrations(reg: &mut MigrationRegistry) {
    reg.initializer("library-mirror", store::init);
}

/// The mirror and its sync, as a service. Registered after the relay's services, which put the
/// hub client in place; with no hub client the mirror stays unsynced and the windows say so.
pub fn register_services(services: &mut Services, events: &Arc<dyn EventSink>) {
    let (Some(db), Some(hub)) = (
        services.get::<helm_core::db::Database>(),
        services.get::<helm_relay::hub_http::HubHttp>(),
    ) else {
        log::warn!("library: no database or hub client; the mirror stays unsynced");
        return;
    };
    services.insert(sync::Library::new(db, hub, events.clone()));
}

pub fn register_ops(reg: &mut OpRegistry) {
    ops::register_ops(reg);
}

/// This crate's host tools: none yet ([`tools`]).
pub fn register_host_tools(r: &mut helm_hosttools::HostToolRegistry) {
    tools::register(r);
}

/// Start the sync: wake it when the line comes up or the hub announces a change, and every ten
/// minutes besides.
pub fn start(handle: &tokio::runtime::Handle, ctx: &helm_ipc::OpCtx) {
    sync::start(handle, ctx);
}
