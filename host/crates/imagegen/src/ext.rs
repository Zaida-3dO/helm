//! `imageGeneration`: the image generation settings as a key chats read and change themselves
//! through `app_get_settings` and `app_update_settings`, with the usual notice and Undo.
//!
//! Nothing in it sends anything off this machine: the address must be on this PC and a workflow
//! file only feeds that ComfyUI. ComfyUI's program, when set, is started only on demand, for a
//! picture chat whose ComfyUI does not answer, and never by itself. A chat changes the rest of the
//! key itself; the program and its launch words are staged with `app_stage_settings` for the user
//! to approve, because Helm starts that program and the words decide what it runs.

use crate::settings::{self, Settings};
use helm_hosttools::{SettingsExtension, StagedPart};
use helm_ipc::AppEvent;
use rusqlite::Transaction;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

pub const KEY: &str = "imageGeneration";
/// The event that tells Settings > Image generation to read again.
pub const EVENT: &str = "image_gen";

/// What Helm starts: the program, and the words it starts with (with an interpreter as the
/// program, the words alone decide what code runs).
const STAGED: &[StagedPart] = &[
    StagedPart::new("program", "Helm starts this program, so you approve it."),
    StagedPart::new(
        "args",
        "These words decide what that program runs, so you approve them.",
    ),
];

struct ImageGenKey {
    private: Vec<PathBuf>,
}

/// The extension to register as a [`helm_hosttools::SettingsExtensions`] entry, keeping pictures
/// out of Helm's default profile folder.
pub fn settings_extension() -> Arc<dyn SettingsExtension> {
    settings_extension_with(settings::private_roots(&[]))
}

/// The same, keeping pictures out of the given folders too (the running profile's).
pub fn settings_extension_with(private: Vec<PathBuf>) -> Arc<dyn SettingsExtension> {
    Arc::new(ImageGenKey { private })
}

fn sql(e: rusqlite::Error) -> String {
    format!("The image generation settings could not be saved: {e}")
}

impl SettingsExtension for ImageGenKey {
    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        STAGED
    }

    fn keys(&self) -> Vec<&'static str> {
        vec![KEY]
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == KEY).then(|| {
            json!({
                "type": "object",
                "merge": true,
                "default": Settings::default().to_json(),
                "about": "Settings > Image generation: picture chats (a chat whose model is image/<modelId>) turn each message into pictures with ComfyUI on this PC. enabled switches it on. baseUrl is ComfyUI's address (http on 127.0.0.1, localhost or [::1] with a port). program is the full path of the program that runs ComfyUI (an .exe on Windows, no scripts; empty: Helm never starts it); when set, Helm starts it for a picture chat if ComfyUI does not answer, and stops only the one it started. args are the words that program starts with, on one line, passed as given (it starts in its own folder, so name files by their full path). A change to program or args is staged with app_stage_settings and the user approves it; the other fields you change yourself. outputFolder is where pictures are saved (empty: Pictures\\Helm in the user's home folder; no network share, link or synced folder). needGb is the graphics memory a picture needs, 0 to 48 (0 skips the check). freeAfter asks ComfyUI to unload its models after each picture. models lists the image models, [{id, name, bestFor, workflow, editWorkflow?, steps?}]: bestFor is the one line (up to 80 characters) the model picker shows under the model, saying what it is best for, and every model needs one; id ming is the built-in Ming-Image 0.2 with an empty workflow and an edit workflow of its own; any other has the path of a ComfyUI workflow saved with Export (API), using {{prompt}}, {{negative}}, {{width}}, {{height}}, {{seed}}, {{steps}} and {{prefix}} where the values go. editWorkflow is optional: the path of a second such workflow that starts from a picture, with {{image}} where the picture goes (a Load Image node's image) and {{denoise}} for how much of it is redrawn (0 to 1); a picture chat uses it when a round builds on an earlier picture or one the person attached (without it, such a round is made from the words alone, reusing the picture's seed). defaultModel is the model a picture chat names when it names none. Send only the fields to change; models is replaced whole.",
            })
        })
    }

    fn read(&self, tx: &Transaction<'_>, _key: &str) -> Value {
        settings::load(tx).to_json()
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        if key != KEY {
            return Err(format!("{key} is not an image generation setting."));
        }
        let before = settings::load(tx);
        let after = settings::apply_patch(&before, value, &self.private)?;
        settings::save(tx, &after).map_err(sql)?;
        Ok((before.to_json(), after.to_json()))
    }

    fn restore(&self, tx: &Transaction<'_>, _key: &str, value: &Value) -> Result<(), String> {
        let s = settings::parse_strict(value, &self.private)?;
        settings::save(tx, &s).map_err(sql)
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new(EVENT)
    }

    fn details(&self, _tx: &Transaction<'_>, _key: &str) -> Option<Value> {
        Some(json!({
            "defaultOutputFolder": settings::default_output_folder().to_string_lossy(),
            "note": "With program empty Helm does not start ComfyUI: it must already be running at baseUrl. A picture chat unloads the loaded local text model before it makes pictures, and says so in the chat.",
        }))
    }
}
