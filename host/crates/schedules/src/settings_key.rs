//! The check programs of schedules as the `scheduleEndScripts` key of `app_get_settings`,
//! `app_update_settings` and `app_stage_settings`.
//!
//! The value maps a schedule's id to the program Helm runs to see whether the schedule is done. A
//! chat clears or removes one itself, with the Undo notice; setting or changing one makes Helm start
//! a program, so a chat stages that and the user approves it on one card.

use crate::{check, store};
use helm_hosttools::{JsonKey, SettingsExtension, StagedPart};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub const KEY: &str = "scheduleEndScripts";

/// A move to a program that is not the one already there.
fn sets_program(before: &Value, after: &Value) -> bool {
    after.as_str().is_some_and(|c| !c.is_empty()) && before != after
}

const STAGED: &[StagedPart] = &[StagedPart::loosening(
    "*",
    "Helm would run this program each time the schedule checks if it is done, so you approve it.",
    sets_program,
)];

fn load(tx: &rusqlite::Transaction<'_>) -> Result<Value, String> {
    let mut out = Map::new();
    for (id, script) in store::end_scripts(tx).map_err(|e| format!("{e:?}"))? {
        out.insert(id, Value::String(script));
    }
    Ok(Value::Object(out))
}

/// Store a whole new map: every schedule named with a program gets it, every other schedule that
/// had one loses it.
fn save(tx: &rusqlite::Transaction<'_>, wanted: &Value) -> Result<Value, String> {
    let wanted = wanted
        .as_object()
        .ok_or("scheduleEndScripts is an object of {scheduleId: program}, or null.")?;
    for (id, v) in wanted {
        match v {
            Value::Null => {}
            Value::String(c) => {
                if let Some(p) = check::problem(c) {
                    return Err(p);
                }
                if c.trim().is_empty() {
                    return Err("A check program cannot be empty: send null to remove it.".into());
                }
            }
            _ => {
                return Err(format!(
                    "The program for {id} must be text, or null to remove it."
                ))
            }
        }
    }
    for (id, _) in store::end_scripts(tx).map_err(|e| format!("{e:?}"))? {
        if !matches!(wanted.get(&id), Some(Value::String(_))) {
            store::set_end_script(tx, &id, None).map_err(|e| format!("{e:?}"))?;
        }
    }
    for (id, v) in wanted {
        if let Value::String(c) = v {
            store::set_end_script(tx, id, Some(c.trim())).map_err(|e| match e {
                store::SErr::Api(a) => a.message,
                other => format!("{other:?}"),
            })?;
        }
    }
    load(tx)
}

/// The extension to register as a [`helm_hosttools::SettingsExtensions`] entry.
pub fn settings_extension() -> Arc<dyn SettingsExtension> {
    let about = json!({
        "type": "object",
        "merge": true,
        "about": "The check programs of schedules, as {scheduleId: program}. Helm runs a schedule's program before each due run and after each run; when it exits with code 0 the schedule finishes. A program is a real program and its arguments (not a .cmd or .bat script) and gets 30 seconds. Removing one (null) is yours to do; setting or changing one makes Helm start a program, so you stage it with app_stage_settings and the user approves. Send only the schedules to change.",
        "default": {},
    });
    JsonKey::new(
        KEY,
        "schedules",
        about,
        || json!({}),
        |tx, _| load(tx),
        |tx, _, v| save(tx, v),
    )
    .staged(STAGED)
    .extension()
}
