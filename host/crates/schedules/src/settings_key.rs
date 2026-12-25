//! The programs of schedules as the `schedulePrograms` key of `app_get_settings`,
//! `app_update_settings` and `app_stage_settings`.
//!
//! The value maps a schedule's id to its programs: `script`, the one it runs at its times, and
//! `endScript`, the one that checks whether the schedule is done. A chat clears or removes one
//! itself, with the Undo notice; setting or changing one makes Helm start a program, so a chat
//! stages that and the user approves it on one card.

use crate::store::{self, Programs};
use helm_hosttools::{JsonKey, SettingsExtension, StagedPart};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const KEY: &str = "schedulePrograms";

/// A move to a program that is not the one already there.
fn sets_program(before: &Value, after: &Value) -> bool {
    after.as_str().is_some_and(|c| !c.is_empty()) && before != after
}

const STAGED: &[StagedPart] = &[StagedPart::loosening(
    "*.*",
    "Helm would run this program by itself at the schedule's times, so you approve it.",
    sets_program,
)];

fn load(tx: &rusqlite::Transaction<'_>) -> Result<Value, String> {
    let all = store::programs(tx).map_err(|e| format!("{e:?}"))?;
    serde_json::to_value(all).map_err(|e| e.to_string())
}

/// Store a whole new map: every schedule named gets the programs given for it, and every other
/// schedule loses its own.
fn save(tx: &rusqlite::Transaction<'_>, wanted: &Value) -> Result<Value, String> {
    let mut wanted: BTreeMap<String, Option<Programs>> = serde_json::from_value(wanted.clone())
        .map_err(|e| {
            format!(
                "schedulePrograms is {{scheduleId: {{script, endScript}}}}, each a program or null: {e}."
            )
        })?;
    let empty = |p: &Option<String>| p.as_deref().is_some_and(|c| c.trim().is_empty());
    if wanted
        .values()
        .flatten()
        .any(|p| empty(&p.script) || empty(&p.end_script))
    {
        return Err("A program cannot be empty: send null to remove it.".into());
    }
    for id in store::programs(tx)
        .map_err(|e| format!("{e:?}"))?
        .into_keys()
    {
        wanted.entry(id).or_default();
    }
    for (id, p) in wanted {
        store::set_programs(tx, &id, p.unwrap_or_default()).map_err(|e| match e {
            store::SErr::Api(a) => a.message,
            other => format!("{other:?}"),
        })?;
    }
    load(tx)
}

/// The extension to register as a [`helm_hosttools::SettingsExtensions`] entry.
pub fn settings_extension() -> Arc<dyn SettingsExtension> {
    let about = json!({
        "type": "object",
        "merge": true,
        "about": "The programs of schedules, as {scheduleId: {script, endScript}}. script is what a schedule of kind script runs at each of its times (10 minutes at most): exit code 0 is nothing to do, 10 sends the schedule's message with what it printed, anything else means it is broken. endScript runs before each due run and after each run (30 seconds at most) and finishes the schedule when it exits with 0. Each is a real program and its arguments, not a .cmd or .bat script. Removing one (null) is yours to do; setting or changing one makes Helm start a program, so you stage it with app_stage_settings and the user approves. Send only the schedules to change.",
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
