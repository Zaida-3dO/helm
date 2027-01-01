//! Pay-as-you-go models: text through OpenRouter, clips and pictures through fal.ai.
//!
//! | module | what |
//! |---|---|
//! | [`keys`] | the two sealed keys |
//! | [`store`] | the settings record, the spend ledger and the media runs |
//! | [`budget`] | the monthly limit: the one place that decides whether a request may be sent |
//! | [`openrouter`] | the list of text models with their prices |
//! | [`relay`] | the server on this computer a chat's requests go through |
//! | [`router`] | puts the paid models beside the local ones for the chats |
//! | [`fal`], [`media`], [`runs`] | fal.ai's queue; what can be made and its price; the runs |
//! | `tool`, `ext`, `ops` | `app_make_media`, the `payAsYouGo` setting, Settings > Pay as you go |
//!
//! **What may spend.** A text answer is sent only by a chat a person put on such a model, or by one
//! chats were allowed to (`chatsMayUse`). A clip or picture is made only after the person said yes
//! to a card that lists each one with its price. Both hold their price against the monthly limit
//! before anything is sent, and nothing that costs money is ever sent a second time by itself.
//!
//! **The keys** are typed in Settings, sealed in the credential store and read only to build a
//! request's header. No op, tool answer, event, log line or error carries one.
//!
//! Ops (the renderer only): `paid_get`, `paid_save`, `paid_set_key`, `paid_forget_key`,
//! `paid_test`, `paid_models_search`, `paid_run_get`, `paid_run_stop`. The `paid` event says
//! something changed; with a `chatId` it was about that chat's work.

pub mod bindings;
pub mod budget;
mod ext;
pub mod fal;
pub mod keys;
pub mod media;
pub mod net;
pub mod openrouter;
mod ops;
pub mod relay;
pub mod router;
pub mod runs;
pub mod service;
pub mod store;
#[cfg(test)]
mod tests;
mod tool;
pub mod types;

pub use ext::{settings_extension, KEY as SETTING_KEY};
pub use ops::register_ops;
pub use runs::register_allow_kinds;
pub use service::{register_services, start, Paid};
pub use tool::register_host_tools;

/// The event that says something here changed.
pub const EVENT: &str = "paid";

pub fn register_migrations(reg: &mut helm_core::db::MigrationRegistry) {
    reg.initializer("paid", store::init);
}
