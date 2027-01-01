//! The Spanish layer as two keys of `app_get_settings` and `app_update_settings`:
//!
//! - `spanish`: each person's own record (on or off, the window, dialect, level, strictness,
//!   long replies, phone, model).
//! - `spanishChat`: one chat's own switch (`follow`, `on` or `off`).
//!
//! A chat changes both itself, with the Undo notice: nothing here hands anything over or
//! changes what chats may decide.

use crate::learner::types::{EsChatMode, EsSettings};
use crate::learner::viewer_of;
use crate::settings::{self, Spanish};
use helm_hosttools::{JsonKey, SettingsExtension, StagedPart};
use helm_ipc::Services;
use serde_json::{json, Value};
use std::sync::Arc;

pub const KEY: &str = "spanish";
pub const CHAT_KEY: &str = "spanishChat";

const NONE: &[StagedPart] = &[];

/// The extensions to register: the person's record and the chat's switch.
pub fn settings_extensions(services: &Services) -> Vec<Arc<dyn SettingsExtension>> {
    let svc = services.get::<Spanish>();
    let for_person = svc.clone();
    let person = JsonKey::new(
        KEY,
        "es_settings",
        json!({
            "type": "object",
            "merge": true,
            "about": "Settings > Spanish, for the person who owns the chat: enabled (true or false), everyChat (true: every chat follows the window; false: nothing turns on by itself, only chats set to \"on\"), window ({from, to} as HH:MM local times, may cross midnight; null: all day), offUntil (a time in milliseconds when the layer is back on, null: not paused), dialect (\"es-ES\" or \"es-419\"), level (\"auto\" or \"A1\" to \"C1\"), strictness (\"gentle\", \"normal\" or \"stretch\"), longReplies (\"summary\" or \"full\"), phone (true or false: the phone shows Spanish too), model (a local model id, null: automatic), lessonModel (the local model that makes the lessons, null: automatic) and offline (true: a small translator on the processor gives the quick first answer to a lookup, and stands in for messages while no local model can be asked; its files, 54 MB, are downloaded once from Mozilla, and it sends no text). The layer shows chat text as simple Spanish for reading, made by a local model; a word looked up, and what the person types in Spanish, goes to the chat's own model (in a pay-as-you-go chat, to a local one). What is typed in the app reaches the agents in English, or as typed when that fails. Send only the fields to change; null restores the defaults.",
            "default": settings::to_value(&EsSettings::default()),
        }),
        || settings::to_value(&EsSettings::default()),
        |tx, who| {
            let id = who.map(str::to_owned).unwrap_or_else(|| viewer_of(tx));
            Ok(settings::to_value(&settings::load(tx, &id)))
        },
        |tx, who, v| {
            let s = settings::parse_strict(v)?;
            let id = who.map(str::to_owned).unwrap_or_else(|| viewer_of(tx));
            settings::save(tx, &id, &s).map_err(|e| e.to_string())?;
            Ok(settings::to_value(&s))
        },
    )
    .per_person()
    .staged(NONE)
    .after_commit(move || {
        if let Some(s) = &for_person {
            s.settings_changed();
        }
    })
    .extension();

    let for_chat = svc;
    let chat = JsonKey::new(
        CHAT_KEY,
        "es_chat",
        json!({
            "type": "string",
            "options": ["follow", "on", "off"],
            "default": "follow",
            "about": "Whether this chat shows as simple Spanish for reading: \"follow\" (the person's own setting, with its window), \"on\" (always, whatever the window) or \"off\" (never). The agents never see the Spanish: what the person types in it in the app reaches them in English.",
        }),
        || json!(EsChatMode::Follow.as_str()),
        |tx, who| {
            let chat = who.ok_or("The Spanish switch belongs to a chat.")?;
            Ok(json!(settings::chat_mode(tx, chat).as_str()))
        },
        |tx, who, v| {
            let chat = who.ok_or("The Spanish switch belongs to a chat.")?;
            let mode = v
                .as_str()
                .and_then(EsChatMode::parse)
                .ok_or("spanishChat is \"follow\", \"on\" or \"off\".")?;
            settings::set_chat_mode(tx, chat, mode)?;
            Ok(Value::String(mode.as_str().to_owned()))
        },
    )
    .per_chat()
    .staged(NONE)
    .after_commit(move || {
        if let Some(s) = &for_chat {
            s.settings_changed();
        }
    })
    .extension();
    vec![person, chat]
}
