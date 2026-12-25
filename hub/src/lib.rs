//! Helm hub: the always-on service on the home server: shared memory, the relay
//! lines to each person's Helm, Helm's Telegram bot, the phone's voice line, the speaker line and the Remote page. See
//! `hub/README.md`.

pub mod admin;
pub mod alerts;
pub mod apptools;
pub mod auth;
pub mod devices;
pub mod embed;
pub mod heal;
pub mod images;
pub mod import;
pub mod index;
pub mod knowledge;
pub mod launcher;
pub mod library;
pub mod library_http;
pub mod lines;
pub mod mcp;
pub mod peer;
pub mod rank;
pub mod registry;
pub mod relay;
pub mod remote;
pub mod secrets;
pub mod server;
pub mod share;
pub mod speaker;
pub mod speaker_http;
pub mod store;
pub mod stt;
pub mod telegram;
pub mod tgapi;
pub mod tgformat;
pub mod tggroups;
pub mod voice;
pub mod voice_http;
pub mod wake;
pub mod watchdog;
pub mod when;
pub mod who;
