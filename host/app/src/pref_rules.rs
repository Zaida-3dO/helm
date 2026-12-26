//! Rules for preference keys owned by crates the settings tools do not depend on: what the
//! generic writer cannot know about the key's value. The relay crate's own rules (the update
//! folder and the household switches) are in `helm_relay::pref_rules`.
//!
//! - `githubPrView` keeps a revision that its own save compares, so a change moves it on, and
//!   announces the switch and forgets the rate-limit pause as its own save does.
//! - `defaultBoard` must name an open board, or ask each time.
//! - `globalHotkey` and `pointHotkey` are normalised the way Settings → Shell normalises them; the
//!   shell adopts the stored value as soon as the change is announced.

use helm_hosttools::PrefRule;
use helm_ipc::{AppEvent, EventSink};
use rusqlite::Transaction;
use serde_json::{json, Value};
use std::sync::Arc;

struct GithubPrView {
    github: Option<Arc<helm_github::GitHub>>,
    events: Arc<dyn EventSink>,
}

impl PrefRule for GithubPrView {
    fn key(&self) -> &'static str {
        "githubPrView"
    }

    fn prepare(
        &self,
        tx: &Transaction<'_>,
        _before: Option<&Value>,
        value: &Value,
    ) -> Result<Value, String> {
        let enabled = value
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or("githubPrView is {enabled: true or false}.")?;
        let revision = helm_github::read_settings(tx).revision;
        Ok(json!({"enabled": enabled, "revision": revision.saturating_add(1)}))
    }

    fn after_commit(&self, after: Option<&Value>) {
        // No value is the default: off.
        let enabled = after
            .and_then(|v| v.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !enabled {
            if let Some(gh) = &self.github {
                gh.client.clear_pause();
            }
        }
        self.events
            .emit(AppEvent::new("github_settings").with("enabled", enabled));
    }
}

struct DefaultBoard;

impl PrefRule for DefaultBoard {
    fn key(&self) -> &'static str {
        "defaultBoard"
    }

    fn prepare(
        &self,
        tx: &Transaction<'_>,
        _before: Option<&Value>,
        value: &Value,
    ) -> Result<Value, String> {
        let id = value
            .as_str()
            .ok_or("defaultBoard is a board's id, or \"ask\".")?;
        if id != helm_projects::boards::ASK_EACH_TIME
            && !helm_projects::boards::is_open_board(tx, id).map_err(|e| e.to_string())?
        {
            return Err(
                "Pick an open board; folders are where chats run, not where they are shown.".into(),
            );
        }
        Ok(value.clone())
    }
}

/// A system-wide shortcut, by its preference key.
struct Chord(&'static str);

impl PrefRule for Chord {
    fn key(&self) -> &'static str {
        self.0
    }

    fn prepare(
        &self,
        _tx: &Transaction<'_>,
        _before: Option<&Value>,
        value: &Value,
    ) -> Result<Value, String> {
        let chord = value
            .as_str()
            .ok_or_else(|| format!("{} is a shortcut or \"\".", self.0))?;
        // An empty string is "cleared": a null would delete the row, which reads as the default.
        if chord.is_empty() {
            return Ok(json!(""));
        }
        helm_shell::settings::normalise_chord(chord).map(Value::String)
    }
}

/// The rules of the preference keys the app wires: its own and the relay crate's.
pub fn pref_rules(
    services: &helm_ipc::Services,
    events: &Arc<dyn helm_ipc::EventSink>,
) -> helm_hosttools::PrefRules {
    let mut rules: Vec<Arc<dyn PrefRule>> = vec![
        Arc::new(GithubPrView {
            github: services.get::<helm_github::GitHub>(),
            events: events.clone(),
        }),
        Arc::new(DefaultBoard),
        Arc::new(Chord("globalHotkey")),
        Arc::new(Chord("pointHotkey")),
    ];
    rules.extend(helm_relay::pref_rules::pref_rules(services, events));
    helm_hosttools::PrefRules(rules)
}
