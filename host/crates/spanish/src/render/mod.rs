//! Rendering: the Spanish for a message, kept beside it and never in the chat itself.
//!
//! | Module | What |
//! |---|---|
//! | [`types`] | the shapes the interface reads |
//! | [`schema`] | the cache tables (renderings, selections, phone messages) |
//! | [`protect`] | taking code, paths and links out of a text and putting them back byte for byte |
//! | [`plan`] | which messages are shown in Spanish, in which mode, and the text that goes to the translator |
//! | [`check`] | the self-check of a rendering against the reader's level |
//! | [`queue`] | the line of jobs for the models |
//! | [`translator`] | the seam to the translate helper, and how a job finds its model: a local one, or that of the chat |
//! | [`offline`] | the files of the offline translator, which answers a card first and stands in when no model can be asked |
//! | `service` | the renderer: answers asks from the cache, runs the jobs, scores what the reader wrote |
//! | [`phone`] | the hooks the relay line calls for the phone, and what it carries back |
//! | [`speech`] | the word card's speaker: the voice service on this computer, and nothing else |
//! | [`lesson`] | the "Learn more" lesson: the grammar guide, the parts, the blocks and their checks |
//!
//! Nothing here changes a chat row, a session log or an agent's context: a rendering lives only in
//! the tables of [`schema`]. Messages are translated on this computer, by a local model server or the
//! offline engine; what is looked up in a chat, and what is typed into it, by that chat's own model.

pub mod check;
pub mod lesson;
pub mod offline;
mod ops;
pub mod phone;
pub mod plan;
pub mod protect;
pub mod queue;
pub mod schema;
mod service;
mod speech;
pub mod translator;
pub mod types;

#[cfg(test)]
mod tests;

pub use phone::{PhoneKind, PhoneOut};
pub use service::{Config, RenderOpts, Renderer};

use crate::settings::Spanish;
use helm_ipc::{EventSink, OpRegistry, Services};
use std::sync::Arc;

pub fn register_ops(reg: &mut OpRegistry) {
    ops::register_ops(reg);
}

pub fn register_migrations(reg: &mut helm_core::db::MigrationRegistry) {
    reg.initializer("spanish-render", schema::init);
}

/// The renderer, on the Spanish service. Needs the Spanish service (registered just before);
/// takes the chat runtime when there is one. Starts no work: the line of jobs starts with the
/// first message that asks.
pub fn register_services(services: &mut Services, _events: &Arc<dyn EventSink>) {
    let Some(spanish) = services.get::<Spanish>() else {
        return;
    };
    let profile = services.get::<helm_core::profile::Profile>();
    let translator = translator::choose(
        services
            .get::<helm_chats::ChatRuntime>()
            .map(|r| (*r).clone()),
        profile.as_ref().map(|p| p.dir.as_path()),
    );
    let renderer = Renderer::new(
        spanish.db().clone(),
        spanish.events().clone(),
        spanish.learner.clone(),
        spanish.zone().clone(),
        translator,
    );
    // The extra lesson guidance lives in the reader's profile folder, where an agent may change
    // it without a release.
    if let Some(profile) = profile {
        renderer.set_guidance_dir(profile.dir.clone());
    }
    renderer.install(&spanish);
    services.insert(renderer);
}
