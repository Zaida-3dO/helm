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

/// One sentence about a schedule's programs moving, by its name: what was set, changed or removed.
/// The change list shows this instead of the whole map before and after.
fn summarize(tx: &rusqlite::Transaction<'_>, before: &Value, after: &Value) -> Option<String> {
    let was = before.as_object()?;
    let now = after.as_object()?;
    let all = store::list(tx, true).ok()?;
    let title = |id: &str| {
        all.iter()
            .find(|s| s.id == id)
            .map(|s| s.definition.title.as_str())
            .unwrap_or("a schedule")
    };
    let mut ids: Vec<&String> = now.keys().collect();
    ids.extend(was.keys().filter(|k| !now.contains_key(*k)));
    ids.sort();
    let mut parts: Vec<String> = Vec::new();
    for id in ids {
        let a = now.get(id);
        let b = was.get(id);
        let name = title(id);
        for (field, was_p, now_p) in [
            (
                "program",
                b.and_then(|v| v.get("script")).filter(|v| !v.is_null()),
                a.and_then(|v| v.get("script")).filter(|v| !v.is_null()),
            ),
            (
                "end check",
                b.and_then(|v| v.get("endScript")).filter(|v| !v.is_null()),
                a.and_then(|v| v.get("endScript")).filter(|v| !v.is_null()),
            ),
        ] {
            match (was_p, now_p) {
                (Some(w), Some(n)) if w != n => {
                    parts.push(format!("changed the {field} of '{name}'"))
                }
                (None, Some(_)) => parts.push(format!("set the {field} of '{name}'")),
                (Some(_), None) => parts.push(format!("removed the {field} of '{name}'")),
                _ => {}
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    let text = parts.join("; ");
    let mut chars = text.chars();
    let mut out = String::with_capacity(text.len() + 2);
    if let Some(c) = chars.next() {
        out.extend(c.to_uppercase());
    }
    out.push_str(chars.as_str());
    out.push('.');
    Some(out)
}

/// The Approve card's lines for a staged change: each schedule by its name, then exactly what
/// Helm would run. An entry in any other shape that saving accepts (a list) gives no lines at all,
/// so the card falls back to showing the whole value.
fn card(tx: &rusqlite::Transaction<'_>, wanted: &Value) -> Vec<String> {
    let all = store::list(tx, true).unwrap_or_default();
    let mut lines = Vec::new();
    for (id, programs) in wanted.as_object().into_iter().flatten() {
        if !programs.is_object() && !programs.is_null() {
            return Vec::new();
        }
        let name = all
            .iter()
            .find(|s| &s.id == id)
            .map_or("a schedule", |s| s.definition.title.as_str());
        for (field, what) in [("script", "program"), ("endScript", "end check")] {
            match programs.get(field) {
                Some(Value::String(run)) => lines.push(format!(
                    "Set the {what} of \u{201c}{name}\u{201d} to: {run}"
                )),
                Some(Value::Null) => {
                    lines.push(format!("Remove the {what} of \u{201c}{name}\u{201d}"))
                }
                _ => {}
            }
        }
        if programs.is_null() {
            lines.push(format!("Remove the programs of \u{201c}{name}\u{201d}"));
        }
    }
    lines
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
    .summarizing(summarize)
    .card(|tx, _, v| card(tx, v))
    .extension()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The summary says what happened to each program; with no schedule to name it says "a
    /// schedule", and a change that moved nothing says nothing.
    #[test]
    fn the_summary_says_what_happened_to_each_program() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = helm_core::db::MigrationRegistry::new();
        reg.initializer("schedules-programs", store::init);
        let db = helm_core::db::Database::open(&dir.path().join("t.db"), &reg).unwrap();
        let before = json!({"s1": {"script": "a"}});
        let after = json!({"s1": {"script": "b", "endScript": "check"}});
        let got = db
            .snapshot(|tx| -> Result<Option<String>, store::SErr> {
                Ok(summarize(tx, &before, &after))
            })
            .unwrap();
        assert_eq!(
            got.as_deref(),
            Some("Changed the program of 'a schedule'; set the end check of 'a schedule'.")
        );
        assert_eq!(
            db.snapshot(|tx| -> Result<Option<String>, store::SErr> {
                Ok(summarize(tx, &before, &before))
            })
            .unwrap(),
            None
        );
        let asked = json!({"s1": {"script": "b", "endScript": null}, "s2": null});
        assert_eq!(
            db.snapshot(|tx| -> Result<Vec<String>, store::SErr> { Ok(card(tx, &asked)) })
                .unwrap(),
            [
                "Set the program of \u{201c}a schedule\u{201d} to: b",
                "Remove the end check of \u{201c}a schedule\u{201d}",
                "Remove the programs of \u{201c}a schedule\u{201d}",
            ]
        );
        let mixed = json!({"s1": {"script": "a"}, "s2": ["hidden", null]});
        assert!(db
            .snapshot(|tx| -> Result<Vec<String>, store::SErr> { Ok(card(tx, &mixed)) })
            .unwrap()
            .is_empty());
        let removed = json!({});
        let got = db
            .snapshot(|tx| -> Result<Option<String>, store::SErr> {
                Ok(summarize(tx, &after, &removed))
            })
            .unwrap();
        assert_eq!(
            got.as_deref(),
            Some("Removed the program of 'a schedule'; removed the end check of 'a schedule'.")
        );
    }
}
