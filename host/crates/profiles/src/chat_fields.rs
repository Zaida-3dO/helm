//! Undo for what a chat changes about another chat that the chat's own row does not record:
//! whether it is muted, its tags, the roll-over size and end-of-turn check it has of its own, which profile it belongs to and which
//! profiles it is shared with.
//!
//! `app_update_chat` reads a snapshot of the chat before and after (the `chat_fields_snapshot`
//! op) and files the pair in the change ring under [`KEY`], so the user sees the usual notice
//! with Undo. The value is `{chatId: snapshot}`; Undo puts each snapshot back and is refused when
//! a chat is no longer as the change left it.

use crate::store;
use helm_hosttools::{SettingsExtension, StagedPart};
use helm_ipc::AppEvent;
use rusqlite::{params, Transaction};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// The change-ring key these edits are filed under.
pub const KEY: &str = "chatFields";

const NONE: &[StagedPart] = &[];

/// One chat as these edits see it: muted or not, its profile, the profiles it is shared with, and
/// its own roll-over size and end-of-turn check when it has them.
pub fn snapshot(tx: &Transaction<'_>, chat: &str) -> rusqlite::Result<Value> {
    let (profile, rollover): (String, Option<i64>) = tx.query_row(
        "SELECT profile_id, rollover_tokens FROM chats WHERE id = ?1",
        [chat],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut shared: Vec<String> = tx
        .prepare("SELECT profile_id FROM chat_shares WHERE chat_id = ?1")?
        .query_map([chat], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    shared.sort();
    let mut snap = json!({
        "muted": helm_chats::mute::is_muted(tx, chat)?,
        "profileId": profile,
        "sharedWith": shared,
    });
    if let Some(tokens) = rollover {
        snap["rolloverTokens"] = json!(tokens);
    }
    if let Some(command) = helm_chats::end_check::get(tx, chat)? {
        snap["endCheck"] = json!(command);
    }
    let tags = helm_chats::tags::of(tx, chat)?;
    if !tags.is_empty() {
        snap["tags"] = json!(tags);
    }
    Ok(snap)
}

/// Put one chat back as `snap` says. A profile that is gone is left out.
fn put_back(tx: &Transaction<'_>, chat: &str, snap: &Value) -> Result<(), String> {
    let sql = |e: rusqlite::Error| e.to_string();
    let ids = [chat.to_owned()];
    helm_chats::mute::set_muted(
        tx,
        chat,
        snap["muted"].as_bool().unwrap_or(false),
        helm_core::now_ms(),
    )
    .map_err(sql)?;
    helm_chats::autoroll::set_own(tx, chat, snap["rolloverTokens"].as_u64()).map_err(sql)?;
    helm_chats::end_check::set(tx, chat, snap["endCheck"].as_str()).map_err(sql)?;
    let tags: Vec<String> = serde_json::from_value(snap["tags"].clone()).unwrap_or_default();
    helm_chats::tags::set(tx, chat, &tags).map_err(sql)?;
    if let Some(p) = snap["profileId"].as_str().filter(|p| !p.is_empty()) {
        if store::get(tx, p).map_err(|e| e.to_string())?.is_some() {
            store::assign(tx, &ids, p).map_err(|e| e.message())?;
        }
    }
    tx.execute("DELETE FROM chat_shares WHERE chat_id = ?1", params![chat])
        .map_err(sql)?;
    for p in snap["sharedWith"].as_array().into_iter().flatten() {
        if let Some(p) = p.as_str() {
            if store::get(tx, p).map_err(|e| e.to_string())?.is_some() {
                store::share(tx, &ids, p, true).map_err(|e| e.message())?;
            }
        }
    }
    Ok(())
}

struct ChatFields;

/// The extension to register: it only carries Undo and is not listed among the settings.
pub fn settings_extension() -> Arc<dyn SettingsExtension> {
    Arc::new(ChatFields)
}

impl SettingsExtension for ChatFields {
    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        NONE
    }

    fn keys(&self) -> Vec<&'static str> {
        vec![KEY]
    }

    fn listed(&self, _key: &str) -> bool {
        false
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == KEY).then(|| {
            json!({"type": "object", "about": "Carries Undo for a chat's mute, tags, roll-over size, end-of-turn check, profile and sharing, which app_update_chat changes."})
        })
    }

    fn read(&self, _tx: &Transaction<'_>, _key: &str) -> Value {
        json!({})
    }

    fn apply(
        &self,
        _tx: &Transaction<'_>,
        _key: &str,
        _value: &Value,
    ) -> Result<(Value, Value), String> {
        Err("A chat is changed with app_update_chat, not here.".into())
    }

    fn unchanged_since(&self, tx: &Transaction<'_>, _key: &str, after: &Value) -> Option<bool> {
        let map = after.as_object()?;
        Some(
            map.iter()
                .all(|(id, snap)| snapshot(tx, id).is_ok_and(|now| &now == snap)),
        )
    }

    fn restore(&self, tx: &Transaction<'_>, _key: &str, value: &Value) -> Result<(), String> {
        let empty = Map::new();
        for (id, snap) in value.as_object().unwrap_or(&empty) {
            put_back(tx, id, snap)?;
        }
        Ok(())
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new("profiles_changed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::db::{Database, MigrationRegistry};

    /// A chat's mute, roll-over size, profile and sharing are read as they are, Undo is refused once
    /// the chat has moved on, and putting the snapshot back restores them all.
    #[test]
    fn undo_puts_a_chats_mute_size_profile_and_sharing_back() {
        let mut reg = MigrationRegistry::new();
        helm_chats::register_migrations(&mut reg);
        crate::register_migrations(&mut reg);
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap();
        let ext = settings_extension();
        let (bea, cato) = db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO projects(id, kind, name, created_at) VALUES ('p1', 'folder', 'p', 1)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO chats(id, project_id, created_at, updated_at) VALUES ('c', 'p1', 1, 1)",
                    [],
                )?;
                let bea = store::create(tx, "Bea", None, None, 2).unwrap().id;
                let cato = store::create(tx, "Cato", None, None, 3).unwrap().id;
                Ok::<_, rusqlite::Error>((bea, cato))
            })
            .unwrap();
        db.write(|tx| helm_chats::end_check::set(tx, "c", Some("npm test")))
            .unwrap();
        let snap = |db: &Database| db.snapshot(|tx| snapshot(tx, "c")).unwrap();
        let before = snap(&db);
        assert_eq!(before["muted"], false);
        // What a chat's call does: mute, give it a roll-over size, hand it to Bea and share it with Cato.
        db.write(|tx| -> Result<(), store::ProfileError> {
            let ids = ["c".to_owned()];
            helm_chats::mute::set_muted(tx, "c", true, 5)?;
            helm_chats::autoroll::set_own(tx, "c", Some(600_000))?;
            helm_chats::end_check::set(tx, "c", None)?;
            helm_chats::tags::set(tx, "c", &["long-lived".to_owned()])?;
            store::assign(tx, &ids, &bea)?;
            store::share(tx, &ids, &cato, true)?;
            Ok(())
        })
        .unwrap();
        let after = snap(&db);
        assert_eq!(after["muted"], true);
        assert_eq!(after["rolloverTokens"], 600_000);
        assert_eq!(
            (&before["endCheck"], after.get("endCheck")),
            (&json!("npm test"), None)
        );
        assert_eq!(after["profileId"], json!(bea));
        assert_eq!(after["sharedWith"], json!([cato]));
        let was = json!({ "c": after.clone() });
        let unchanged = |db: &Database| {
            db.snapshot(|tx| Ok::<_, rusqlite::Error>(ext.unchanged_since(tx, KEY, &was)))
                .unwrap()
        };
        assert_eq!(unchanged(&db), Some(true));
        // Someone unmutes it: Undo would now undo more than the chat did.
        db.write(|tx| helm_chats::mute::set_muted(tx, "c", false, 6))
            .unwrap();
        assert_eq!(unchanged(&db), Some(false));
        db.write(|tx| helm_chats::mute::set_muted(tx, "c", true, 7))
            .unwrap();
        assert_eq!(unchanged(&db), Some(true));
        db.write(|tx| {
            Ok::<_, rusqlite::Error>(ext.restore(tx, KEY, &json!({ "c": before.clone() })))
        })
        .unwrap()
        .unwrap();
        assert_eq!(snap(&db), before);
    }
}
