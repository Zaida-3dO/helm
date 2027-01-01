//! The Spanish layer: chat text shown as simple Spanish, pitched just above what the reader
//! already knows, so an evening of reading chats is also practice. The agents never
//! see any of it: the messages, the session log, search and memories stay as they are, and the
//! Spanish lives only in side tables beside them. What the reader types in Spanish stays as typed
//! in the chat and reaches the agent in English. Messages are translated by a local model, with a
//! small offline engine to stand in; what is looked up in a chat, or typed into it, goes to that
//! chat's own model.
//!
//! | Module | What |
//! |---|---|
//! | [`lexicon`] | the bundled word list: word forms to dictionary forms with a rank and a short gloss, language detection |
//! | [`learner`] | which words the reader knows and how well (strength that fades), the level that follows, what a rendering is pitched with, imports, and the Progress page's numbers |
//! | [`settings`] | the person's record, the chat's switch, the window maths, "is it on now", and the service that wakes when that changes |
//! | [`settings_key`] | the `spanish` and `spanishChat` settings keys chats change themselves |
//! | [`ops`] | the window-only `es_*` ops for the learner and the settings |
//! | `render` | the rendering part: protecting code and links, the translator, the cache and the queue |
//! | `bindings` | the TypeScript for the shapes the interface reads |

pub mod bindings;
pub mod learner;
pub mod lexicon;
mod ops;
pub mod render;
pub mod settings;
pub mod settings_key;
mod tools;

#[cfg(test)]
mod tests;

pub use render::{PhoneKind, PhoneOut};
pub use settings::Spanish;

use helm_ipc::{EventSink, OpRegistry, Services};
use std::sync::Arc;

pub fn register_ops(reg: &mut OpRegistry) {
    ops::register_ops(reg);
    render::register_ops(reg);
}

/// The lesson votes, for the scheduled review that reads them and improves the guidance.
pub fn register_host_tools(r: &mut helm_hosttools::HostToolRegistry) {
    tools::register_host_tools(r);
}

pub fn register_migrations(reg: &mut helm_core::db::MigrationRegistry) {
    reg.initializer("spanish", learner::schema::init);
    render::register_migrations(reg);
}

/// The shared [`Spanish`] service. Needs the database. Starting it removes old events and
/// starts the one timer; the word list is not read until something needs it.
pub fn register_services(services: &mut Services, events: &Arc<dyn EventSink>) {
    let Some(db) = services.get::<helm_core::db::Database>() else {
        return;
    };
    let spanish = Spanish::new(db, events.clone());
    spanish.start();
    services.insert(spanish);
    render::register_services(services, events);
}

/// The `spanish` and `spanishChat` settings keys. Call after [`register_services`].
pub fn settings_extensions(services: &Services) -> Vec<Arc<dyn helm_hosttools::SettingsExtension>> {
    settings_key::settings_extensions(services)
}
