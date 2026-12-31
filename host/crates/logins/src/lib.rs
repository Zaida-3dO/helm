//! Saved website logins. The user puts a password in once, in Settings; chats can then have the
//! built-in browser sign in with it without ever holding it.
//!
//! | Module | Holds |
//! |---|---|
//! | [`secret`] | the password type: wiped on drop, prints without its text |
//! | [`site`] | the exact origins a site's login may be typed into |
//! | [`store`] | the tables, the hourly count and the pause rules |
//! | [`service`] | saving, listing, removing with a day's undo, and handing out a sign-in |
//! | [`ticket`] | the sealed one-time ticket the browser helper opens |
//! | [`import`] | logins shared as a link: held, read, and saved or not from a card |
//! | [`ops`] | Settings > Passwords |
//! | [`tools`] | the `app_logins` tool, the two worker-only tools, the turn-on card and Undo |

pub mod import;
pub mod ops;
pub mod secret;
pub mod service;
pub mod site;
pub mod store;
pub mod ticket;
pub mod tools;

use helm_chats::ChatRuntime;
use helm_core::credentials::CredentialStore;
use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_ipc::{EventSink, ScrubArgs, Services};
use helm_platform::Platform;
use service::Logins;
use std::sync::Arc;
use std::time::Duration;

pub use ops::register_ops;
pub use tools::{register_allow_kinds, register_host_tools, settings_extension};

pub fn register_migrations(reg: &mut helm_core::db::MigrationRegistry) {
    reg.initializer("saved-logins", store::init);
}

/// The [`Logins`] service. Register it after the MCP one: saving a login adds its site to the
/// browser server's list.
pub fn register_services(services: &mut Services, events: &Arc<dyn EventSink>) {
    let (Some(db), Some(profile), Some(platform)) = (
        services.get::<Database>(),
        services.get::<Profile>(),
        services.get::<Platform>(),
    ) else {
        log::warn!("saved logins: no database, profile or platform");
        return;
    };
    let creds = CredentialStore::new(
        &profile.path("credentials"),
        &profile.hash,
        platform.keychain.clone(),
    );
    let logins = Arc::new(Logins::new(
        db,
        creds,
        events.clone(),
        services.get::<helm_mcp::McpStore>(),
    ));
    logins.forget_orphans(&profile.path("credentials"));
    // A password removed a day ago goes even if nobody opens the list again.
    let weak = Arc::downgrade(&logins);
    std::thread::spawn(move || {
        while let Some(logins) = weak.upgrade() {
            if let Err(e) = logins.purge(helm_core::now_ms()) {
                log::warn!("{}", e.message);
            }
            drop(logins);
            std::thread::sleep(Duration::from_secs(60 * 60));
        }
    });
    // Links taken out of messages are kept here, and no window op sees one.
    if let Some(rt) = services.get::<ChatRuntime>() {
        rt.set_link_keeper(logins.clone());
        services.insert(Arc::new(ScrubArgs(Arc::new(helm_chats::links::Scrub))));
    }
    services.insert(logins);
}

#[cfg(test)]
mod tests;
