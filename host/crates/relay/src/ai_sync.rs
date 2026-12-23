//! The AI choice the hub keeps for each person, mirrored into this PC's policy files.
//!
//! One choice, a model and an effort, answers the phone's voice line and opens new Telegram
//! chats. The hub holds it, so the phone can change it with every PC asleep. Here it lives where
//! it always did: the model and effort of the voice policy and of the Telegram policy. The voice
//! sink, the Telegram sink, Settings and the agents' `voice` and `telegram` keys keep reading
//! those files, so none of them changes. Two things move a choice between the hub and the files:
//!
//! - **Adopting.** The hub's `voice_ai` frame carries its choice and when it was written (the
//!   hub's clock). One newer than the last the PC applied is written into both files.
//! - **Reporting.** A change made here (Settings, or a chat through the `voice` key) is sent up as
//!   `voice_ai_set`. So is a choice the PC holds that the hub does not, when the hub says so on a
//!   new line: it has nothing stored (`updatedAt` 0), or an older value.
//!
//! `relay/people/<profile>/ai-sync.json` records the newest hub write applied (`updatedAt`) and
//! the pair the PC and the hub last agreed on. Adopting never reports, and a report is made only
//! when the files disagree with that pair, so a choice cannot go round in a circle.
//!
//! A blank model or effort is the same as none: Helm's usual new-chat setting.

use crate::people;
use crate::telegram;
use crate::voice;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The most models the PC offers the hub, and the longest model id or name.
pub const MAX_OPTIONS: usize = 100;
const MAX_TEXT: usize = 120;

/// What was last applied from the hub: when (the hub's clock; 0 never) and the model and effort
/// the PC and the hub last agreed on, blank for none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stamp {
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
}

pub fn stamp_path(profile_dir: &Path, profile_id: &str) -> PathBuf {
    people::person_dir(profile_dir, profile_id).join("ai-sync.json")
}

/// The saved stamp, or the empty one (an old PC, or one that never heard from the hub).
pub fn load_stamp(path: &Path) -> Stamp {
    helm_core::privfs::read_capped(path, 4 * 1024)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_stamp(path: &Path, s: &Stamp) -> Result<(), String> {
    telegram::write_private(path, s).map_err(|e| format!("The AI choice could not be noted: {e}"))
}

/// What the hub sent in a `voice_ai` frame. `None` is Helm's usual.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubChoice {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub updated_at: i64,
}

/// A choice to send up as `voice_ai_set`, `at` being milliseconds on the PC's clock but always
/// later than the last hub write the PC knows of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub at: i64,
}

/// What a `voice_ai` frame came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The hub's choice was written into the voice and Telegram policy files.
    Adopted,
    /// Nothing to do: the PC is already where the hub is, or the hub's value is not newer.
    Unchanged,
    /// The hub is behind this PC. Send this up, then call [`mark_reported`].
    Report(Report),
}

fn blank(s: &Option<String>) -> String {
    s.as_deref().map(str::trim).unwrap_or_default().to_owned()
}

fn some(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// The model and effort as the policy files hold them, or why they are not acceptable.
fn checked(model: &Option<String>, effort: &Option<String>) -> Result<(String, String), String> {
    let (model, effort) = (blank(model), blank(effort));
    if model.chars().count() > MAX_TEXT || model.chars().any(char::is_control) {
        return Err("The hub's model is not a model id.".into());
    }
    if !effort.is_empty() && !helm_chats::catalogue::is_effort(&effort) {
        return Err("The hub's effort is not one this Helm knows.".into());
    }
    Ok((model, effort))
}

/// What runs once a change to a profile's voice policy is committed, given the profile's id.
pub type VoiceChanged = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// Who a report for `profile` names: its hub person, `Some(None)` for the home profile that is
/// not linked yet, and `None` for a profile the hub knows no person for, which nothing is sent
/// for (the hub would take it for another person).
pub fn reporting_person(profile: &helm_profiles::store::Profile) -> Option<Option<String>> {
    match &profile.hub_person_id {
        Some(p) if !p.trim().is_empty() => Some(Some(p.clone())),
        _ => profile.is_home.then_some(None),
    }
}

/// The pair the voice policy holds now, or `None` when there is nothing to report: no voice
/// policy was ever saved, or nothing has been synced and the file holds only what a fresh one
/// does (the voice chat's own default effort is not a choice anyone made).
fn local_pair(profile_dir: &Path, profile_id: &str, stamp: &Stamp) -> Option<(String, String)> {
    let path = people::voice_paths(profile_dir, profile_id).policy;
    if !path.is_file() {
        return None;
    }
    let f = voice::load_file(&path);
    let pair = (f.model.trim().to_owned(), f.effort.trim().to_owned());
    let fresh = voice::PolicyFile::default();
    let untouched = (
        fresh.model.trim().to_owned(),
        fresh.effort.trim().to_owned(),
    );
    (*stamp != Stamp::default() || pair != untouched).then_some(pair)
}

/// Write the choice into both policy files: the voice chat's model and effort (blank is the
/// app's usual) and the Telegram chat's (unset is the app's usual). Nothing else in them moves.
fn write_files(
    profile_dir: &Path,
    profile_id: &str,
    model: &str,
    effort: &str,
) -> Result<(), String> {
    let vp = people::voice_paths(profile_dir, profile_id).policy;
    let mut v = voice::load_file(&vp);
    v.model = model.to_owned();
    v.effort = effort.to_owned();
    v.check()?;
    voice::save_policy(&vp, &v).map_err(|e| format!("The voice policy could not be saved: {e}"))?;
    let tp = people::telegram_paths(profile_dir, profile_id).policy;
    let mut t = telegram::load_file(&tp);
    t.model = some(model);
    t.effort = some(effort);
    t.check()?;
    telegram::save_policy(&tp, t)
        .map_err(|e| format!("The Telegram policy could not be saved: {e}"))
}

/// A `voice_ai` frame for this profile. A hub write newer than the last applied is adopted. Any
/// other is left alone unless the PC holds a choice the hub does not (`Report`), and a hub that
/// went back in time (a lost database) is followed once the two agree. `now` is the PC's clock.
pub fn on_hub_value(
    profile_dir: &Path,
    profile_id: &str,
    hub: &HubChoice,
    now: i64,
) -> Result<Outcome, String> {
    let (model, effort) = checked(&hub.model, &hub.effort)?;
    let path = stamp_path(profile_dir, profile_id);
    let stamp = load_stamp(&path);
    if hub.updated_at > stamp.updated_at {
        write_files(profile_dir, profile_id, &model, &effort)?;
        let adopted = Stamp {
            updated_at: hub.updated_at,
            model,
            effort,
        };
        save_stamp(&path, &adopted)?;
        return Ok(Outcome::Adopted);
    }
    match local_pair(profile_dir, profile_id, &stamp) {
        Some(local) if local != (model.clone(), effort.clone()) => Ok(Outcome::Report(Report {
            model: some(&local.0),
            effort: some(&local.1),
            at: now.max(stamp.updated_at + 1),
        })),
        Some(_) if hub.updated_at < stamp.updated_at => {
            // The two agree and the hub's clock is behind what this PC last applied: follow it, so
            // its next write is not taken for an old one.
            let followed = Stamp {
                updated_at: hub.updated_at,
                model,
                effort,
            };
            save_stamp(&path, &followed)?;
            Ok(Outcome::Unchanged)
        }
        _ => Ok(Outcome::Unchanged),
    }
}

/// A change made on this PC: the report to send when the voice policy's model or effort is not
/// the pair last agreed with the hub, else `None`. Call [`mark_reported`] once it was sent.
pub fn local_change(profile_dir: &Path, profile_id: &str, now: i64) -> Option<Report> {
    let stamp = load_stamp(&stamp_path(profile_dir, profile_id));
    let (model, effort) = local_pair(profile_dir, profile_id, &stamp)?;
    ((model.clone(), effort.clone()) != (stamp.model.clone(), stamp.effort.clone())).then(|| {
        Report {
            model: some(&model),
            effort: some(&effort),
            at: now.max(stamp.updated_at + 1),
        }
    })
}

/// The report went up: the hub and the PC now agree on this pair. The hub's own write time is
/// kept, so its echo of the choice (a later write) is still adopted.
pub fn mark_reported(profile_dir: &Path, profile_id: &str, report: &Report) {
    let path = stamp_path(profile_dir, profile_id);
    let mut stamp = load_stamp(&path);
    stamp.model = blank(&report.model);
    stamp.effort = blank(&report.effort);
    if let Err(e) = save_stamp(&path, &stamp) {
        log::warn!("relay: {e}");
    }
}

/// The models a person may pick and the efforts, from what the `model_catalogue` op answered:
/// Claude's models, then the local models a picker would list (not hidden, and on a server that
/// answers or can be started). Picture models and greyed rows are left out. The efforts fall back
/// to the app's own list.
pub fn options_from_catalogue(cat: &Value) -> (Vec<(String, String)>, Vec<String>) {
    let entries = |key: &str| -> Vec<&Value> {
        cat.get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default()
    };
    let mut options: Vec<(String, String)> = Vec::new();
    let mut add = |m: &Value| {
        let Some(id) = m.get("id").and_then(Value::as_str).map(str::trim) else {
            return;
        };
        let name = m.get("name").and_then(Value::as_str).unwrap_or(id).trim();
        let (id, name) = (cut(id), cut(if name.is_empty() { id } else { name }));
        if !id.is_empty() && !options.iter().any(|(o, _)| *o == id) {
            options.push((id, name));
        }
    };
    for m in entries("models") {
        add(m);
    }
    for m in entries("local") {
        let hidden = m.get("hidden").and_then(Value::as_bool) == Some(true);
        let usable = ["reachable", "startable"]
            .iter()
            .any(|k| m.get(*k).and_then(Value::as_bool) == Some(true));
        if !hidden && usable {
            add(m);
        }
    }
    options.truncate(MAX_OPTIONS);
    let efforts: Vec<String> = cat
        .get("efforts")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .filter(|e: &Vec<String>| !e.is_empty())
        .unwrap_or_else(|| {
            helm_chats::catalogue::EFFORTS
                .iter()
                .map(|e| (*e).to_owned())
                .collect()
        });
    (options, efforts)
}

/// A model id or name as the hub takes it: one line, at most [`MAX_TEXT`] characters.
fn cut(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PID: &str = "p1";

    fn paths(dir: &Path) -> (PathBuf, PathBuf) {
        (
            people::voice_paths(dir, PID).policy,
            people::telegram_paths(dir, PID).policy,
        )
    }

    fn hub(model: Option<&str>, effort: Option<&str>, at: i64) -> HubChoice {
        HubChoice {
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            updated_at: at,
        }
    }

    /// The voice policy as Settings saves it: other fields set, model and effort as given.
    fn save_voice(dir: &Path, model: &str, effort: &str) {
        let (vp, _) = paths(dir);
        let mut f = voice::load_file(&vp);
        f.model = model.into();
        f.effort = effort.into();
        f.idle_minutes = 300;
        voice::save_policy(&vp, &f).unwrap();
    }

    #[test]
    fn a_hub_choice_lands_in_both_files_once_and_a_local_change_is_reported_once() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let (vp, tp) = paths(dir);
        let (stamp, now) = (stamp_path(dir, PID), 1_000_000);

        // Nothing saved here and nothing chosen on the hub: nothing happens, and a voice policy
        // that holds only the fresh defaults is not a choice to report.
        assert_eq!(
            on_hub_value(dir, PID, &hub(None, None, 0), now),
            Ok(Outcome::Unchanged)
        );
        assert_eq!(local_change(dir, PID, now), None);
        save_voice(dir, "", "low");
        assert_eq!(
            on_hub_value(dir, PID, &hub(None, None, 0), now),
            Ok(Outcome::Unchanged)
        );
        assert_eq!(local_change(dir, PID, now), None);

        // A choice the hub holds goes into both files, keeping the rest of each; the voice file
        // gets blank for Helm's usual, Telegram gets none.
        assert_eq!(
            on_hub_value(dir, PID, &hub(Some("model-a"), Some("high"), 50), now),
            Ok(Outcome::Adopted)
        );
        let (v, t) = (voice::load_file(&vp), telegram::load_file(&tp));
        assert_eq!(
            (v.model.as_str(), v.effort.as_str(), v.idle_minutes),
            ("model-a", "high", 300)
        );
        assert_eq!(
            (t.model.as_deref(), t.effort.as_deref()),
            (Some("model-a"), Some("high"))
        );
        assert_eq!(
            load_stamp(&stamp),
            Stamp {
                updated_at: 50,
                model: "model-a".into(),
                effort: "high".into()
            }
        );
        // The same write, and an older one, change nothing; adopting reports nothing.
        for at in [50, 49] {
            assert_eq!(
                on_hub_value(dir, PID, &hub(Some("model-z"), None, at), now),
                Ok(Outcome::Report(Report {
                    model: Some("model-a".into()),
                    effort: Some("high".into()),
                    at: now
                })),
                "a hub that is behind is told what this PC holds ({at})"
            );
        }
        assert_eq!(local_change(dir, PID, now), None);

        // Helm's usual from the hub blanks the voice fields and unsets Telegram's.
        assert_eq!(
            on_hub_value(dir, PID, &hub(None, None, 60), now),
            Ok(Outcome::Adopted)
        );
        let (v, t) = (voice::load_file(&vp), telegram::load_file(&tp));
        assert_eq!((v.model.as_str(), v.effort.as_str()), ("", ""));
        assert_eq!((t.model, t.effort), (None, None));

        // A change made here is reported once, then agreed; the hub's echo (a later write) is
        // adopted, which writes the same pair again and reports nothing.
        save_voice(dir, "model-b", "max");
        let report = local_change(dir, PID, now).expect("a change to report");
        assert_eq!(
            (report.model.as_deref(), report.effort.as_deref(), report.at),
            (Some("model-b"), Some("max"), now)
        );
        mark_reported(dir, PID, &report);
        assert_eq!(local_change(dir, PID, now), None);
        assert_eq!(load_stamp(&stamp).updated_at, 60, "the hub's time is kept");
        assert_eq!(
            on_hub_value(dir, PID, &hub(Some("model-b"), Some("max"), 70), now),
            Ok(Outcome::Adopted)
        );
        assert_eq!(local_change(dir, PID, now), None);
        // A change to another field of the voice policy is no change of the choice.
        let mut f = voice::load_file(&vp);
        f.idle_minutes = 200;
        voice::save_policy(&vp, &f).unwrap();
        assert_eq!(local_change(dir, PID, now), None);

        // `at` is always later than the last hub write known, even with a slow PC clock.
        save_voice(dir, "model-c", "low");
        assert_eq!(local_change(dir, PID, 5).unwrap().at, 71);

        // A choice made while the line was down is offered when the hub says its value is not
        // newer; a hub that lost its database (`updatedAt` 0) is told too. Once they agree, the
        // hub's clock is followed back.
        assert_eq!(
            on_hub_value(dir, PID, &hub(Some("model-b"), Some("max"), 70), now),
            Ok(Outcome::Report(Report {
                model: Some("model-c".into()),
                effort: Some("low".into()),
                at: now
            }))
        );
        assert_eq!(
            on_hub_value(dir, PID, &hub(Some("model-c"), Some("low"), 3), now),
            Ok(Outcome::Unchanged)
        );
        assert_eq!(load_stamp(&stamp).updated_at, 3);

        // A choice the files could not hold is refused and nothing is written.
        for (m, e) in [(Some("a\nb"), None), (None, Some("turbo"))] {
            assert!(on_hub_value(dir, PID, &hub(m, e, 99), now).is_err());
        }
        assert_eq!(load_stamp(&stamp).updated_at, 3);
        assert_eq!(voice::load_file(&vp).model, "model-c");
    }

    #[test]
    fn a_pc_that_never_synced_reports_the_choice_it_already_holds() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        // An old file with a model picked, and no stamp: the hub has never seen it.
        save_voice(dir, "model-a", "low");
        assert_eq!(
            on_hub_value(dir, PID, &hub(None, None, 0), 10),
            Ok(Outcome::Report(Report {
                model: Some("model-a".into()),
                effort: Some("low".into()),
                at: 10
            }))
        );
        // Files from before this existed load as they always did, and a stamp file that is
        // damaged counts as none.
        std::fs::create_dir_all(stamp_path(dir, PID).parent().unwrap()).unwrap();
        std::fs::write(stamp_path(dir, PID), "not json").unwrap();
        assert_eq!(load_stamp(&stamp_path(dir, PID)), Stamp::default());
        assert_eq!(voice::load_file(&paths(dir).0).model, "model-a");
    }

    #[test]
    fn the_models_offered_are_the_pickers_without_hidden_or_greyed_rows() {
        let cat = json!({
            "models": [
                {"id": "opus", "name": "Opus", "description": "Most capable"},
                {"id": "sonnet", "name": ""},
                {"id": "opus", "name": "Duplicate"},
                {"name": "No id"},
            ],
            "local": [
                {"id": "local/a/one", "name": "One", "reachable": true, "hidden": false},
                {"id": "local/a/two", "name": "Two", "reachable": false, "startable": true},
                {"id": "local/a/off", "name": "Off", "reachable": false, "startable": false},
                {"id": "local/a/hid", "name": "Hidden", "reachable": true, "hidden": true},
            ],
            "offServers": [{"id": "s", "name": "S"}],
            "images": [{"id": "image/x", "name": "Pictures", "status": "running"}],
            "efforts": ["low", "high"],
        });
        let (options, efforts) = options_from_catalogue(&cat);
        assert_eq!(
            options,
            [
                ("opus".to_owned(), "Opus".to_owned()),
                ("sonnet".to_owned(), "sonnet".to_owned()),
                ("local/a/one".to_owned(), "One".to_owned()),
                ("local/a/two".to_owned(), "Two".to_owned()),
            ]
        );
        assert_eq!(efforts, ["low", "high"]);
        let (_, usual) = options_from_catalogue(&json!({}));
        assert_eq!(usual, ["low", "medium", "high", "xhigh", "max"]);
        let many: Vec<Value> = (0..150)
            .map(|n| json!({"id": format!("m{n}"), "name": "x"}))
            .collect();
        assert_eq!(
            options_from_catalogue(&json!({ "models": many })).0.len(),
            MAX_OPTIONS
        );
    }
}
