//! The `devices` key of `app_get_settings`: the household's device list, for chats.
//!
//! A chat that is helping with another computer's setup needs to know which devices exist,
//! whether they are up and when each was last seen. The value is the list the window's device
//! list shows — the same [`crate::mirror::devices_view`] answers: `{self, devices: [...]}`, this
//! computer first and the others by name, each with its name, who the hub says uses it, whether
//! it is online, when it was last seen and its `state` (`live`, `readonly`, `offline` or
//! `reconnecting`).
//!
//! The key is read only: the list is what the hub and the devices themselves say. What it reports
//! is changed through the setting it comes from — this computer's name is the `deviceName` key,
//! the hub connection is staged as `hubPairing` — and a change is answered with that, never with
//! a flat refusal.

use crate::mirror::{self, MirrorSlot};
use helm_hosttools::{SettingsExtension, StagedPart};
use helm_ipc::{AppEvent, Services};
use rusqlite::Transaction;
use serde_json::{json, Value};
use std::sync::Arc;

pub const KEY: &str = "devices";

const READ_ONLY_ANSWER: &str = "devices is read only: it reports the household's devices as the hub and the devices themselves say them. This computer's name is the deviceName key, changed with app_update_settings; connecting this PC to a hub is staged as hubPairing with app_stage_settings, and the user approves it.";

type LineUpFn = Box<dyn Fn() -> bool + Send + Sync>;

struct DevicesView {
    line_up: LineUpFn,
}

/// The extension to register as a [`helm_hosttools::SettingsExtensions`] entry. The list reads
/// whatever the database holds; the line's state comes from the mirror once one is running.
pub fn settings_extension(services: &Services) -> Arc<dyn SettingsExtension> {
    let slot = services.get::<MirrorSlot>();
    Arc::new(DevicesView {
        line_up: Box::new(move || {
            slot.as_ref()
                .and_then(|s| s.get())
                .is_some_and(|m| m.line_is_up())
        }),
    })
}

impl SettingsExtension for DevicesView {
    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        &[]
    }

    fn keys(&self) -> Vec<&'static str> {
        vec![KEY]
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == KEY).then(|| json!({
            "type": "object",
            "readOnly": true,
            "default": {"self": "", "devices": []},
            "about": "Read only: the household's devices as this PC knows them, this computer first. self: this computer's device id. devices: one entry per device, the others by name — uid, name, person (who the hub says uses it), online, lastSeenAt (when it was last up), run (whether it lets other devices use its chats), isSelf and state (live, readonly, offline or reconnecting). The list reports; nothing here changes it. This computer's name is the deviceName key, and connecting this PC to a hub is staged as hubPairing.",
            "hasEffect": true,
        }))
    }

    fn read(&self, tx: &Transaction<'_>, _key: &str) -> Value {
        mirror::devices_view(tx, (self.line_up)()).unwrap_or_else(|e| {
            log::warn!("the device list was not read: {e}");
            json!({"self": Value::Null, "devices": []})
        })
    }

    fn apply(
        &self,
        _tx: &Transaction<'_>,
        _key: &str,
        _value: &Value,
    ) -> Result<(Value, Value), String> {
        Err(READ_ONLY_ANSWER.into())
    }

    fn restore(&self, _tx: &Transaction<'_>, _key: &str, _value: &Value) -> Result<(), String> {
        Err(READ_ONLY_ANSWER.into())
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new("devices_changed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity;
    use rusqlite::params;

    fn view(up: bool) -> DevicesView {
        DevicesView {
            line_up: Box::new(move || up),
        }
    }

    /// A database with this device made and two others inserted: a desk that is up and a laptop
    /// that is not.
    fn seeded() -> (rusqlite::Connection, String) {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        let tx = db.transaction().unwrap();
        mirror::init(&tx).unwrap();
        identity::init(&tx).unwrap();
        let (self_uid, _) = identity::ensure(&tx).unwrap();
        for (uid, name, online, last_seen, run) in [
            ("desk-1", "Desk", true, Some("2026-12-01T00:00:00Z"), true),
            ("lap-2", "Laptop", false, None, false),
        ] {
            tx.execute(
                "INSERT INTO devices(uid, name, person_id, person, online, last_seen_at, run, is_self, people)
                 VALUES (?1, ?2, NULL, NULL, ?3, ?4, ?5, 0, '[]')",
                params![uid, name, online, last_seen, run],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        (db, self_uid)
    }

    #[test]
    fn the_key_reads_the_device_list_and_answers_a_change_with_the_next_call() {
        let (mut db, self_uid) = seeded();
        let tx = db.transaction().unwrap();

        // The line up: this computer first and always live, the others by name with what the
        // hub last said and the state it reads as.
        let v = view(true);
        let got = v.read(&tx, KEY);
        assert_eq!(got["self"], json!(self_uid));
        let devices = got["devices"].as_array().unwrap();
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0]["isSelf"], json!(true));
        assert_eq!(devices[0]["state"], json!("live"));
        assert_eq!(devices[1]["name"], json!("Desk"));
        assert_eq!(devices[1]["online"], json!(true));
        assert_eq!(devices[1]["lastSeenAt"], json!("2026-12-01T00:00:00Z"));
        assert_eq!(devices[1]["state"], json!("live"));
        assert_eq!(devices[2]["name"], json!("Laptop"));
        assert_eq!(devices[2]["online"], json!(false));
        assert_eq!(devices[2]["lastSeenAt"], Value::Null);
        assert_eq!(devices[2]["state"], json!("offline"));

        // The line down: every other device reads reconnecting, whatever the hub last said.
        let v = view(false);
        let devices = v.read(&tx, KEY)["devices"].as_array().unwrap().clone();
        assert_eq!(devices[1]["state"], json!("reconnecting"));
        assert_eq!(devices[2]["state"], json!("reconnecting"));

        // Read only: a change and an Undo both answer with the settings the list comes from.
        for e in [
            v.apply(&tx, KEY, &json!({"devices": []})).unwrap_err(),
            v.restore(&tx, KEY, &json!({})).unwrap_err(),
        ] {
            assert!(
                e.contains("deviceName")
                    && e.contains("app_update_settings")
                    && e.contains("hubPairing")
                    && e.contains("app_stage_settings"),
                "{e}"
            );
        }
        assert_eq!(v.keys(), vec![KEY]);
        assert!(v.describe("other").is_none());
        let d = v.describe(KEY).unwrap().to_string();
        assert!(d.contains("readOnly") && d.contains("Read only"), "{d}");
    }
}
