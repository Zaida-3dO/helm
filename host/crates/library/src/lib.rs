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
//! | [`fetch`] | an item's bytes to this PC: originals, previews and readable copies, fetched when a window needs one, verified, cached under the profile and kept under a cap |
//! | [`arrival`] | what happens when new items of this computer's people arrive: fetched ahead of any window, announced, or sent as one note to a chat |
//! | `ops` | the window's ops: the mirror's reads, the pictures, the changes with their Undo, and sending items to a chat |
//! | `tools` | this crate's host tools: the actions of the merged tool `app_library` |
//!
//! A personal item is a default view, never a permission: a list naming no one shows Shared items
//! plus this person's own; naming a person shows theirs.

pub mod arrival;
pub mod fetch;
pub mod ops;
pub mod store;
pub mod sync;
pub mod tools;

#[cfg(test)]
mod tests;

pub use sync::{Library, Page, SyncHook};
pub use tools::LIBRARY_ADDENDUM;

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

/// This crate's host tools: the actions of the merged tool `app_library` ([`tools`]).
pub fn register_host_tools(r: &mut helm_hosttools::HostToolRegistry) {
    tools::register(r);
}

/// Start the mirror: the fetch and arrival layers plug into its sync, and the sync wakes when
/// the line comes up or the hub announces a change, and every ten minutes besides.
pub fn start(handle: &tokio::runtime::Handle, ctx: &helm_ipc::OpCtx) {
    // The arrival layer plugs into the mirror's sync: purged items leave this PC with it, new
    // arrivals are fetched ahead of any window, and the arrival notice goes out. Without a
    // profile there is nowhere to put files, and the mirror simply mirrors.
    if let (Some(lib), Some(db)) = (
        ctx.services.get::<Library>(),
        ctx.services.get::<helm_core::db::Database>(),
    ) {
        let fetch = ctx
            .services
            .get::<helm_core::profile::Profile>()
            .map(|profile| fetch::Fetch::new(db.clone(), lib.hub(), profile));
        let hook = arrival::Arrival::new(
            db,
            lib.hub(),
            ctx.events.clone(),
            fetch,
            ctx.services.get::<helm_chats::ChatRuntime>(),
        );
        lib.set_hook(hook);
    }
    sync::start(handle, ctx);
}
