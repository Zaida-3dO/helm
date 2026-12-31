//! The settings tools, the change ring and Undo.
//!
//! - `app_get_settings` reads every setting a chat can reach, the directly changeable ones and
//!   the ones it stages; `app_update_settings` changes 1-16 of them, applied alphabetically
//!   through the same validators as the UI and stopping at the first failure. A setting that
//!   needs approval, or the part of one that does, changes nothing and answers with the call to
//!   make instead (`app_stage_settings`): see `settings_allow::route`. Each applied change goes
//!   into `settings_changes` (a 100-entry ring) and the UI gets `preferences` plus
//!   `external_settings {chatId, changes}`, which shows the 8 s toast with Undo and Open chat.
//! - Ops `settings_changes_list` and `settings_undo {changeIds[1-16]}`: all or nothing, and only
//!   if every value is still what the chat set.

use crate::registry::{HostToolRegistry, ToolCtx, ToolError, ToolResult};
use crate::settings_allow::{
    access, approval_pref_keys, direct_message, direct_pref_keys, not_a_setting, route,
    stage_message, Access, Route, CREDENTIALS, CREDENTIALS_KEY, READ_ONLY,
};
use crate::settings_ext::{PrefRules, SettingsExtension, SettingsExtensions, StagedPart};
use crate::settings_options;
use crate::spec::ToolSpec;
use helm_core::db::Database;
use helm_core::prefs::classes::{PrefClass, CLASSIFIED};
use helm_core::prefs::{self, PrefKey};
use helm_ipc::{ApiError, AppEvent, OpClass, OpCtx, OpRegistry};
use rusqlite::{params, Transaction};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub const RING: i64 = 100;
pub const MAX_CHANGES: usize = 16;
/// Largest single value an agent may set, serialised.
pub const MAX_VALUE_BYTES: usize = 16 * 1024;

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS settings_changes (
             id        INTEGER PRIMARY KEY AUTOINCREMENT,
             chat_id   TEXT NOT NULL,
             key       TEXT NOT NULL,
             before    TEXT,
             after     TEXT,
             at        INTEGER NOT NULL,
             undone    INTEGER NOT NULL DEFAULT 0,
             person    TEXT,
             chat_title TEXT
         );",
    )?;
    // A table made before changes could name a person gains that column, and one from before the
    // chat's title was kept gains that: the list names the chat even once it is archived.
    for column in ["person", "chat_title"] {
        let has: bool = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('settings_changes') WHERE name = ?1",
            [column],
            |r| r.get::<_, i64>(0).map(|n| n > 0),
        )?;
        if !has {
            tx.execute_batch(&format!(
                "ALTER TABLE settings_changes ADD COLUMN {column} TEXT;"
            ))?;
        }
    }
    Ok(())
}

/// The entry of `customColours` this device is showing: the active profile's id, or "default"
/// while none is chosen (or all of them are shown). The interface reads the same rule.
fn colour_profile(tx: &rusqlite::Connection) -> String {
    match prefs::read(tx, "activeProfile") {
        Some(Value::String(id)) if !id.is_empty() && id != "all" && id.len() <= 64 => id,
        _ => settings_options::DEFAULT_PROFILE.to_owned(),
    }
}

/// The profile whose colours a chat changes: the one the chat belongs to (the home profile when
/// it has none), else the one the sidebar shows. The profiles crate depends on this one, so its
/// tables are read directly.
fn chat_colour_profile(tx: &rusqlite::Connection, chat_id: &str) -> String {
    tx.query_row(
        "SELECT COALESCE(
             (SELECT p.id FROM profiles p
               WHERE p.id = (SELECT NULLIF(c.profile_id, '') FROM chats c WHERE c.id = ?1)),
             (SELECT id FROM profiles WHERE is_home = 1))",
        [chat_id],
        |r| r.get::<_, Option<String>>(0),
    )
    .ok()
    .flatten()
    .filter(|id| !id.is_empty() && id.len() <= 64)
    .unwrap_or_else(|| colour_profile(tx))
}

fn sql(e: rusqlite::Error) -> ToolError {
    ToolError::maybe(e.to_string())
}

fn db(ctx: &ToolCtx) -> Result<std::sync::Arc<Database>, ToolError> {
    ctx.services
        .get::<Database>()
        .ok_or_else(|| ToolError::refused("Settings are not available here."))
}

fn extensions(services: &helm_ipc::Services) -> SettingsExtensions {
    services
        .get::<SettingsExtensions>()
        .map(|e| (*e).clone())
        .unwrap_or_default()
}

/// The extension for the person a setting is read or changed for: the one `person` names (a
/// profile id) when a call names someone, else the person who owns `chat`. A setting that is not
/// a person's is `x` itself.
fn bound(
    tx: &Transaction<'_>,
    x: &Arc<dyn SettingsExtension>,
    chat: &str,
    person: Option<&str>,
) -> Arc<dyn SettingsExtension> {
    match person {
        Some(p) => x.for_person(tx, p).or_else(|| x.for_chat(tx, chat)),
        None => x.for_chat(tx, chat),
    }
    .unwrap_or_else(|| x.clone())
}

/// The person a change to `key` is for: the one the call named, when the key is one that belongs
/// to a person; otherwise nobody (a setting that is no one's ignores `person`, and the ring does
/// not record it).
fn person_of_key<'a>(
    tx: &Transaction<'_>,
    ext: &SettingsExtensions,
    key: &str,
    person: Option<&'a str>,
) -> Option<&'a str> {
    let p = person?;
    ext.owner(key)?.for_person(tx, p).map(|_| p)
}

/// The profile id a call's `person` names (a profile's id or its name), or `None` when the call
/// names no one. Naming a person is how a call reaches that person's copy of a setting.
fn named_person(tx: &Transaction<'_>, a: &Value) -> Result<Option<String>, String> {
    use rusqlite::OptionalExtension;
    let Some(who) = a.get("person") else {
        return Ok(None);
    };
    let who = who
        .as_str()
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .ok_or("person is a profile's name or id.")?;
    let found: Option<String> = tx
        .query_row(
            "SELECT id FROM profiles WHERE id = ?1 OR name = ?1 COLLATE NOCASE LIMIT 1",
            [who],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    found
        .map(Some)
        .ok_or_else(|| format!("No person called {who:?}: the profiles key lists them."))
}

/// The staged part of `key` that this change would alter, decided from what the change *does*
/// (its result, tried and rolled back), not from what the patch says: `null`, a reset and a
/// merge all reach the same answer. A wrong value is the error the key's own check gives.
pub fn touched_part(
    tx: &Transaction<'_>,
    x: &dyn SettingsExtension,
    key: &str,
    patch: &Value,
) -> Result<Option<StagedPart>, String> {
    let parts = x.staged_parts(key);
    if parts.is_empty() {
        return Ok(None);
    }
    tx.execute_batch("SAVEPOINT stage_check")
        .map_err(|e| e.to_string())?;
    let tried = x.check_approved(tx, key, patch);
    tx.execute_batch("ROLLBACK TO stage_check; RELEASE stage_check")
        .map_err(|e| e.to_string())?;
    let (before, after) = tried?;
    Ok(parts.iter().find(|p| p.staged_by(&before, &after)).copied())
}

/// What `app_get_settings` says about `credentials`: it holds no value, only the pages a chat can
/// ask the user to open to type a secret.
fn credentials_options() -> Value {
    let pages: Vec<Value> = CREDENTIALS
        .iter()
        .map(|(id, title, what)| json!({"for": id, "page": title, "holds": what}))
        .collect();
    json!({
        "type": "object",
        "fields": {"for": {"type": "enum", "allowed": CREDENTIALS.iter().map(|(id, _, _)| *id).collect::<Vec<_>>()}},
        "pages": pages,
        "about": "Not a value: a secret must never pass through a chat. Stage {for: <page>} with app_stage_settings (passwords also takes site and username, filled in for the user) and, on Approve, Helm opens that page of Settings so the user types the secret there. Nothing is stored and nothing is sent back to you.",
    })
}

fn get_settings(ctx: &ToolCtx, a: Value) -> ToolResult {
    let db = db(ctx)?;
    let ext = extensions(&ctx.services);
    db.snapshot(|tx| {
        let person = named_person(tx, &a).map_err(rusqlite::Error::InvalidParameterName)?;
        let mut visible = direct_pref_keys();
        visible.extend(approval_pref_keys());
        visible.extend(
            ext.keys()
                .into_iter()
                .filter(|k| ext.owner(k).is_none_or(|x| x.listed(k))),
        );
        visible.push(CREDENTIALS_KEY);
        let wanted: Vec<String> = match a.get("keys").and_then(Value::as_array) {
            Some(k) => k
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            None => visible.iter().map(|k| k.to_string()).collect(),
        };
        let mut settings = Map::new();
        let mut options = Map::new();
        let mut unavailable = Map::new();
        let mut details = Map::new();
        for k in &wanted {
            let acc = access(k);
            // A name no access names is no setting — unless it is one of the read-only facts
            // (settings_allow's READ_ONLY) an extension owns: those are listed with their value
            // and never refused, while an unclassified name stays the typo it is.
            if acc.is_none() && !(READ_ONLY.contains(&k.as_str()) && ext.owner(k).is_some()) {
                unavailable.insert(k.clone(), json!(not_a_setting(k)));
                continue;
            }
            if k == CREDENTIALS_KEY {
                settings.insert(k.clone(), Value::Null);
                options.insert(k.clone(), credentials_options());
            } else if let Some(owner) = ext.owner(k) {
                let x = bound(tx, owner, &ctx.caller_chat_id, person.as_deref());
                settings.insert(k.clone(), x.read(tx, k));
                if let Some(o) = x.describe(k) {
                    options.insert(k.clone(), o);
                }
                if let Some(d) = x.details(tx, k) {
                    details.insert(k.clone(), d);
                }
                let parts = x.staged_parts(k);
                if !parts.is_empty() {
                    let list: Vec<Value> = parts
                        .iter()
                        .map(|p| json!({"path": p.path, "why": p.reason}))
                        .collect();
                    if let Some(o) = options
                        .entry(k.clone())
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                    {
                        o.insert("needsApprovalParts".into(), Value::Array(list));
                    }
                }
            } else {
                settings.insert(k.clone(), prefs::read(tx, k).unwrap_or(Value::Null));
                if let Some(o) = settings_options::describe(k) {
                    options.insert(k.clone(), o);
                }
            }
            if let Some(Access::Approval(why)) = acc {
                if let Some(o) = options
                    .entry(k.clone())
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                {
                    o.insert("needsApproval".into(), json!(true));
                    o.insert("approvalReason".into(), json!(why));
                }
            }
        }
        let mut out = json!({
            "settings": settings,
            "options": options,
            "unavailable": unavailable,
            "note": "null means the default is in use: options.<key>.default says what that is, and sending null in app_update_settings restores it. options.<key> gives the type and the allowed values or limits. details.<key> holds read-only facts about a key. A key whose options say needsApproval (or a part of one listed under needsApprovalParts) is read here but changed only with app_stage_settings: the user sees one Approve card and Helm applies the change on their click. unavailable lists names that are not settings at all.",
        });
        if !details.is_empty() {
            out["details"] = Value::Object(details);
        }
        Ok::<_, rusqlite::Error>(out)
    })
    .map_err(sql)
}

fn update_settings(ctx: &ToolCtx, a: Value) -> ToolResult {
    let changes = a
        .get("changes")
        .and_then(Value::as_object)
        .ok_or_else(|| ToolError::refused("changes must be an object of {key: value}."))?;
    if changes.is_empty() || changes.len() > MAX_CHANGES {
        return Err(ToolError::refused("changes takes 1-16 keys."));
    }
    let mut keys: Vec<&String> = changes.keys().collect();
    keys.sort();
    let db = db(ctx)?;
    let ext = extensions(&ctx.services);
    let rules = rules(&ctx.services);
    let now = helm_core::now_ms();
    let chat = ctx.caller_chat_id.clone();
    // Naming a person reaches their own copy of a setting that is a person's.
    let person = db
        .snapshot(|tx| Ok::<_, rusqlite::Error>(named_person(tx, &a)))
        .map_err(sql)?
        .map_err(ToolError::refused)?;
    // One transaction per key, alphabetically, stopping at the first failure.
    let mut applied = Map::new();
    let mut recorded = Vec::new();
    let mut error: Option<String> = None;
    for k in keys {
        let v = &changes[k];
        let r = db.write(|tx| {
            let person = person_of_key(tx, &ext, k, person.as_deref());
            let (before, after) = match change_key(
                tx,
                &ext,
                &rules,
                Acting {
                    chat: &chat,
                    person,
                },
                k,
                v,
                By::Chat,
            ) {
                Ok(c) => c,
                Err(why) => return Ok(Err(why)),
            };
            // Nothing changed: no ring entry, so no Undo and no notice for it.
            if before == after {
                return Ok(Ok((None, before, after)));
            }
            let id = insert_change(tx, &chat, person, k, before.as_ref(), after.as_ref(), now)?;
            Ok::<_, rusqlite::Error>(Ok((Some(id), before, after)))
        });
        match r {
            Ok(Ok((id, before, after))) => {
                let entry = match id {
                    Some(id) => json!({"before": before, "after": after, "changeId": id}),
                    None => json!({"before": before, "after": after, "unchanged": true}),
                };
                applied.insert(k.clone(), entry);
                if let Some(id) = id {
                    recorded.push(json!({"changeId": id, "key": k,
                        "name": crate::settings_allow::name(k), "before": before, "after": after}));
                }
            }
            Ok(Err(why)) => {
                error = Some(why);
                break;
            }
            Err(e) => {
                error = Some(format!("{k} may not have been saved: {e}"));
                break;
            }
        }
    }
    if !recorded.is_empty() {
        let key_of = |c: &Value| c["key"].as_str().unwrap_or_default().to_owned();
        let changed: Map<String, Value> = recorded
            .iter()
            .filter(|c| ext.owner(&key_of(c)).is_none())
            .map(|c| (key_of(c), c["after"].clone()))
            .collect();
        if !changed.is_empty() {
            ctx.events
                .emit(AppEvent::new("preferences").with("changed", Value::Object(changed)));
        }
        for c in &recorded {
            if let Some(x) = ext.owner(&key_of(c)) {
                x.after_commit(&key_of(c));
                ctx.events.emit(x.changed_event(&key_of(c)));
            } else if let Some(rule) = rules.for_key(&key_of(c)) {
                rule.after_commit(Some(&c["after"]).filter(|v| !v.is_null()));
            }
        }
        ctx.events.emit(
            AppEvent::new("external_settings")
                .with("chatId", chat)
                .with("changes", Value::Array(recorded)),
        );
    }
    let mut out = json!({ "applied": applied });
    if let Some(e) = error {
        if applied.is_empty() {
            return Err(ToolError::refused(e));
        }
        out["error"] = json!(e);
    }
    Ok(out)
}

/// Who is changing a setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// A chat, with `app_update_settings`: it applies what is Direct and is told how to stage the
    /// rest.
    Chat,
    /// Helm applying what the user approved on a card.
    Approved,
    /// Checking what the user would be asked to approve, in a transaction that is rolled back.
    Check,
}

/// Who a change is made for: the chat asking, and the person it names (a profile id) when it
/// reaches another person's own copy of a setting.
#[derive(Clone, Copy)]
struct Acting<'a> {
    chat: &'a str,
    person: Option<&'a str>,
}

/// A setting's value before and after a change; `None` is the default in use.
type Change = (Option<Value>, Option<Value>);

/// Check one change against the setting's access and its own validators, and store it in `tx`.
/// `app_update_settings` and an approved change both go through here, so a staged value passes the
/// same checks a chat's own would. The extension's `apply` never sees who is asking: whether a
/// change goes ahead or is staged is decided here, once, by `settings_allow::route`.
fn change_key(
    tx: &Transaction<'_>,
    ext: &SettingsExtensions,
    rules: &PrefRules,
    acting: Acting<'_>,
    key: &str,
    v: &Value,
    by: By,
) -> Result<Change, String> {
    let (chat, person) = (acting.chat, acting.person);
    if serde_json::to_vec(v).map(|b| b.len()).unwrap_or(usize::MAX) > MAX_VALUE_BYTES {
        return Err(format!("The value for {key} is too large."));
    }
    // A label or shortcut that hides characters can read as something it is not.
    if let Some(at) = helm_core::hidden::find_hidden(v) {
        return Err(hidden_refusal(key, &at));
    }
    // A read-only fact (settings_allow's READ_ONLY): an extension owns the name and no access
    // does. The owner's own answer names the setting the fact comes from and the call to make,
    // so a change is answered, never turned away. Any other name no access names stays the typo
    // the line below refuses.
    if access(key).is_none() && READ_ONLY.contains(&key) {
        if let Some(x) = ext.owner(key) {
            let x = bound(tx, x, chat, person);
            let (b, a) = match by {
                By::Check => x.check_approved(tx, key, v)?,
                By::Chat | By::Approved => x.apply(tx, key, v)?,
            };
            return Ok((Some(b), Some(a)));
        }
    }
    let acc = access(key).ok_or_else(|| not_a_setting(key))?;
    let owner = ext.owner(key).map(|x| bound(tx, x, chat, person));
    match by {
        By::Chat => {
            let touched = match owner.as_ref() {
                Some(x) => touched_part(tx, x.as_ref(), key, v)?,
                None => None,
            };
            if let Route::Stage { part, reason } = route(acc, touched.as_ref()) {
                return Err(stage_message(key, part, reason));
            }
        }
        By::Approved | By::Check => {
            // Only what a chat would have to stage can be staged; the rest it changes itself.
            let has_parts = owner
                .as_ref()
                .is_some_and(|x| !x.staged_parts(key).is_empty());
            if !matches!(acc, Access::Approval(_)) && !has_parts {
                return Err(direct_message(key));
            }
        }
    }
    if key == CREDENTIALS_KEY {
        return Err(format!(
            "{key} stores nothing: stage {{\"{key}\": {{\"for\": <one of {}>}}}} with app_stage_settings and Approve opens that page.",
            CREDENTIALS.iter().map(|(id, _, _)| *id).collect::<Vec<_>>().join(", ")
        ));
    }
    if let Some(x) = owner {
        let (b, a) = match by {
            By::Check => x.check_approved(tx, key, v)?,
            By::Chat | By::Approved => x.apply(tx, key, v)?,
        };
        return Ok((Some(b), Some(a)));
    }
    settings_options::check(key, v)?;
    let pref = CLASSIFIED
        .iter()
        .find(|(k, c)| *k == key && matches!(c, PrefClass::Setting(_)))
        .map(|(k, _)| PrefKey::classified(k))
        .ok_or_else(|| not_a_setting(key))?;
    let before = prefs::read(tx, key);
    let mut stored = if key == settings_options::COLOURS_KEY {
        settings_options::merge_colours(before.as_ref(), v, &chat_colour_profile(tx, chat))
    } else {
        settings_options::to_store(key, before.as_ref(), v)
    };
    if !stored.is_null() {
        if let Some(rule) = rules.for_key(key) {
            stored = rule.prepare(tx, before.as_ref(), &stored)?;
        }
    }
    prefs::set(tx, pref, &stored).map_err(|e| e.to_string())?;
    Ok((before, prefs::read(tx, key)))
}

fn rules(services: &helm_ipc::Services) -> PrefRules {
    services
        .get::<PrefRules>()
        .map(|r| (*r).clone())
        .unwrap_or_default()
}

/// What an approved change did to one setting.
#[derive(Clone, Debug, PartialEq)]
pub struct Approved {
    pub key: String,
    pub before: Option<Value>,
    pub after: Option<Value>,
    /// The entry in the change list, where the user's Undo is; none when nothing changed, or when
    /// the key cannot be undone.
    pub change_id: Option<i64>,
    /// Whether anything changed.
    pub changed: bool,
    /// The card's own lines for this change, when its key has them.
    pub card: Option<Vec<String>>,
}

/// Apply approved changes (settings that need approval) together: all or nothing, each recorded in the change
/// list for the user's Undo (a chat never gets it), then announced. With `commit` false nothing
/// is kept: it answers what each setting would become, which is how a staged change is checked
/// up front, with the same validators.
pub fn apply_approved(
    services: &helm_ipc::Services,
    events: &dyn helm_ipc::EventSink,
    chat: &str,
    person: Option<&str>,
    changes: &[(String, Value)],
    commit: bool,
) -> Result<Vec<Approved>, String> {
    let db = services
        .get::<Database>()
        .ok_or_else(|| "Settings are not available here.".to_owned())?;
    let ext = extensions(services);
    let rules = rules(services);
    let now = helm_core::now_ms();
    let mut done: Vec<Approved> = Vec::new();
    let mut refused: Option<String> = None;
    let r = db.write(|tx| {
        done.clear();
        for (key, v) in changes {
            let by = if commit { By::Approved } else { By::Check };
            let who = person_of_key(tx, &ext, key, person);
            let card = ext
                .owner(key)
                .and_then(|x| bound(tx, x, chat, who).staged_card(tx, chat, key, v));
            let (before, after) =
                match change_key(tx, &ext, &rules, Acting { chat, person: who }, key, v, by) {
                    Ok(c) => c,
                    Err(why) => {
                        // The error rolls back what the earlier keys stored.
                        refused = Some(why);
                        return Err(rusqlite::Error::StatementChangedRows(1));
                    }
                };
            let changed = before != after;
            let undoable = ext.owner(key).is_none_or(|x| x.undoable(key));
            let change_id = if !changed || !undoable {
                None
            } else {
                Some(insert_change(
                    tx,
                    chat,
                    who,
                    key,
                    before.as_ref(),
                    after.as_ref(),
                    now,
                )?)
            };
            done.push(Approved {
                key: key.clone(),
                before,
                after,
                change_id,
                changed,
                card,
            });
        }
        if commit {
            Ok(())
        } else {
            // Not kept: this error rolls the whole transaction back.
            Err(rusqlite::Error::StatementChangedRows(0))
        }
    });
    match r {
        Ok(()) => {}
        Err(_) if refused.is_some() => return Err(refused.unwrap_or_default()),
        Err(rusqlite::Error::StatementChangedRows(0)) if !commit => return Ok(done),
        Err(e) => return Err(format!("The settings could not be saved: {e}")),
    }
    announce(events, &ext, &rules, chat, &done);
    Ok(done)
}

/// Tell the interface and the owners of the keys that changed, once the change is committed.
fn announce(
    events: &dyn helm_ipc::EventSink,
    ext: &SettingsExtensions,
    rules: &PrefRules,
    chat: &str,
    done: &[Approved],
) {
    let changed: Vec<&Approved> = done.iter().filter(|a| a.changed).collect();
    let prefs_changed: Map<String, Value> = changed
        .iter()
        .filter(|a| ext.owner(&a.key).is_none())
        .map(|a| (a.key.clone(), a.after.clone().unwrap_or(Value::Null)))
        .collect();
    if !prefs_changed.is_empty() {
        events.emit(AppEvent::new("preferences").with("changed", Value::Object(prefs_changed)));
    }
    for a in &changed {
        if let Some(x) = ext.owner(&a.key) {
            x.after_commit(&a.key);
            events.emit(x.changed_event(&a.key));
        } else if let Some(rule) = rules.for_key(&a.key) {
            rule.after_commit(a.after.as_ref());
        }
    }
    // The notice with Undo lists only what Undo can take back.
    let undoable: Vec<&&Approved> = changed.iter().filter(|a| a.change_id.is_some()).collect();
    if !undoable.is_empty() {
        let list: Vec<Value> = undoable
            .iter()
            .map(|a| {
                json!({"changeId": a.change_id, "key": a.key, "name": crate::settings_allow::name(&a.key),
                    "before": a.before, "after": a.after})
            })
            .collect();
        // Marked as approved: the lists of changes reload, and no notice repeats the click.
        events.emit(
            AppEvent::new("external_settings")
                .with("chatId", chat.to_owned())
                .with("changes", Value::Array(list))
                .with("approved", true),
        );
    }
}

/// Why a value is refused for holding an invisible or direction-changing character.
fn hidden_refusal(key: &str, at: &str) -> String {
    let place = match at {
        "" => String::new(),
        a if a.starts_with('[') => format!(" (at {key}{a})"),
        a => format!(" (at {key}.{a})"),
    };
    format!("{key} cannot hold invisible or direction-changing characters{place}.")
}

/// Write one change into the ring and trim it; answers the change id.
fn insert_change(
    tx: &Transaction<'_>,
    chat: &str,
    person: Option<&str>,
    key: &str,
    before: Option<&Value>,
    after: Option<&Value>,
    now: i64,
) -> rusqlite::Result<i64> {
    // The chat's title as it was then: the list names the chat by it even once the chat is
    // archived and no longer in anyone's list. A chat already gone leaves it out.
    let chat_title: Option<String> = tx
        .query_row("SELECT title FROM chats WHERE id = ?1", [chat], |r| {
            r.get::<_, Option<String>>(0)
        })
        .ok()
        .flatten()
        .filter(|t| !t.trim().is_empty());
    tx.execute(
        "INSERT INTO settings_changes(chat_id, key, before, after, at, person, chat_title)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            chat,
            key,
            before.map(Value::to_string),
            after.map(Value::to_string),
            now,
            person,
            chat_title
        ],
    )?;
    let id = tx.last_insert_rowid();
    tx.execute(
        "DELETE FROM settings_changes WHERE id NOT IN
             (SELECT id FROM settings_changes ORDER BY id DESC LIMIT ?1)",
        [RING],
    )?;
    Ok(id)
}

/// For a tool that changes a setting-extension key itself (rather than through
/// `app_update_settings`): record the change so Settings lists it with Undo, and show the user
/// the notice with Undo. Answers the change id.
pub fn record_external_change(
    ctx: &ToolCtx,
    key: &str,
    before: Value,
    after: Value,
) -> Result<i64, ToolError> {
    let db = db(ctx)?;
    let chat = ctx.caller_chat_id.clone();
    let now = helm_core::now_ms();
    let id = db
        .write(|tx| insert_change(tx, &chat, None, key, Some(&before), Some(&after), now))
        .map_err(sql)?;
    ctx.events.emit(
        AppEvent::new("external_settings")
            .with("chatId", chat)
            .with(
                "changes",
                json!([{"changeId": id, "key": key, "name": crate::settings_allow::name(key),
                    "before": before, "after": after}]),
            ),
    );
    Ok(id)
}

fn parse_json(s: Option<String>) -> Value {
    s.and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}

pub(crate) fn changes_list(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<Database>()?;
    let ext = extensions(&ctx.services);
    db.snapshot(|tx| {
        let mut st = tx.prepare(
            "SELECT id, chat_id, key, before, after, at, undone, person, chat_title FROM settings_changes ORDER BY id DESC",
        )?;
        let rows = st
            .query_map([], |r| {
                let key = r.get::<_, String>(2)?;
                let before = parse_json(r.get(3)?);
                let after = parse_json(r.get(4)?);
                // The key's owner says in words what changed, where it can; the row then reads as
                // the sentence instead of the values.
                let summary =
                    ext.owner(&key).and_then(|x| x.change_summary(tx, &key, &before, &after));
                Ok(json!({
                    "changeId": r.get::<_, i64>(0)?,
                    "chatId": r.get::<_, String>(1)?,
                    "name": crate::settings_allow::name(&key),
                    "key": key,
                    "before": before,
                    "after": after,
                    "at": r.get::<_, i64>(5)?,
                    "undone": r.get::<_, bool>(6)?,
                    "person": r.get::<_, Option<String>>(7)?,
                    "chatTitle": r.get::<_, Option<String>>(8)?,
                    "summary": summary,
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok::<_, rusqlite::Error>(json!({ "changes": rows }))
    })
    .map_err(|e| ApiError::internal(e.to_string()))
}

/// Undo 1–16 changes: all or nothing, and only where the value is still what the chat set.
pub(crate) fn undo(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let ids: Vec<i64> = args
        .get("changeIds")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    if ids.is_empty() || ids.len() > MAX_CHANGES {
        return Err(ApiError::bad_args("changeIds takes 1-16 ids."));
    }
    let db = ctx.services.need::<Database>()?;
    let ext = extensions(&ctx.services);
    let restored = db
        .write(|tx| {
            let mut plan = Vec::new();
            for id in &ids {
                let row = tx.query_row(
                    "SELECT key, before, after, undone, chat_id, person FROM settings_changes WHERE id = ?1",
                    [id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, bool>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, Option<String>>(5)?,
                        ))
                    },
                );
                let Ok((key, before, after, undone, chat, person)) = row else {
                    return Ok(Err(ApiError::conflict("That change is no longer listed.")));
                };
                if undone {
                    return Ok(Err(ApiError::conflict(format!(
                        "{key} was already undone."
                    ))));
                }
                plan.push((*id, key, parse_json(before), after, chat, person));
            }
            // Two changes to one setting cannot both be undone to a defined value.
            for (i, (_, k, _, _, _, _)) in plan.iter().enumerate() {
                if plan[..i].iter().any(|(_, x, _, _, _, _)| x == k) {
                    return Ok(Err(ApiError::bad_args(format!(
                        "Two of these changes are to {k}; undo them one at a time."
                    ))));
                }
            }
            for (_, key, _, after, chat, person) in &plan {
                let wanted: Option<Value> =
                    after.as_ref().and_then(|a| serde_json::from_str(a).ok());
                let same = match ext.owner(key) {
                    Some(x) => {
                        let x = bound(tx, x, chat, person.as_deref());
                        match &wanted {
                            Some(w) => x
                                .unchanged_since(tx, key, w)
                                .unwrap_or_else(|| Some(x.read(tx, key)) == wanted),
                            None => false,
                        }
                    }
                    None => prefs::read(tx, key) == wanted,
                };
                if !same {
                    return Ok(Err(ApiError::conflict(format!(
                        "{key} has changed since; nothing was undone."
                    ))));
                }
            }
            let mut changed = Map::new();
            for (id, key, before, _, chat, person) in plan {
                match ext.owner(&key) {
                    Some(x) => bound(tx, x, &chat, person.as_deref())
                        .restore(tx, &key, &before)
                        .map_err(rusqlite::Error::InvalidParameterName)?,
                    None => prefs::set_raw(tx, &key, &before)
                        .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?,
                }
                tx.execute("UPDATE settings_changes SET undone = 1 WHERE id = ?1", [id])?;
                changed.insert(key, before);
            }
            Ok::<_, rusqlite::Error>(Ok(changed))
        })
        .map_err(|e| ApiError::internal(e.to_string()))??;
    let prefs_changed: Map<String, Value> = restored
        .iter()
        .filter(|(k, _)| ext.owner(k).is_none())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if !prefs_changed.is_empty() {
        ctx.events
            .emit(AppEvent::new("preferences").with("changed", Value::Object(prefs_changed)));
    }
    let rules = rules(&ctx.services);
    for (k, v) in &restored {
        if let Some(x) = ext.owner(k) {
            x.after_commit(k);
            ctx.events.emit(x.changed_event(k));
        } else if let Some(rule) = rules.for_key(k) {
            rule.after_commit(Some(v).filter(|v| !v.is_null()));
        }
    }
    Ok(json!({ "restored": restored }))
}

/// `settings_all_set {enabled}`: the user's switch for "Chats can change all settings". It is
/// its own op, not a generic preference write. A chat reaches the same switch by staging
/// `agentSettingsAll`, which the user approves.
pub(crate) fn all_settings_set(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let enabled = args
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_args("enabled must be true or false."))?;
    let db = ctx.services.need::<Database>()?;
    db.write(|tx| {
        prefs::set_raw(tx, "agentSettingsAll", &json!(enabled))
            .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))
    })
    .map_err(|e| ApiError::internal(e.to_string()))?;
    ctx.events
        .emit(AppEvent::new("preferences").with("changed", json!({ "agentSettingsAll": enabled })));
    Ok(Value::Null)
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("settings_changes_list", OpClass::Blocking, changes_list)
        .blocking("settings_undo", OpClass::Maintenance, undo)
        .blocking("settings_all_set", OpClass::Maintenance, all_settings_set);
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.blocking(
        ToolSpec::read(
            "app_get_settings",
            "Read every Helm setting a chat can reach, with its current value (null means the default in use). options gives each key's type, allowed values or limits, default and what it does. A setting is either one you change yourself (app_update_settings) or one whose options say needsApproval (you stage it with app_stage_settings); there is no setting you are simply refused. keys narrows the list; a name that is no setting at all is listed under unavailable. person (a profile name or id) reads another person's own copy of the settings that belong to a person (their Telegram, voice and speaker policy, their gatekeeper); without it you read your own person's.",
            json!({"type": "object", "properties": {"keys": {"type": "array", "items": {"type": "string"}, "maxItems": 64}, "person": {"type": "string", "maxLength": 64}}, "additionalProperties": false}),
        ),
        get_settings,
    )
    .blocking(
        ToolSpec::write(
            "app_update_settings",
            "Change 1-16 Helm settings live: changes is {key: value}. Keys are applied alphabetically and the call stops at the first failure; the answer has each applied key's before and after. The user sees a notice with Undo. Read app_get_settings first: its options say what each key accepts, and a value outside them is refused with the allowed values. A key's value replaces the stored one whole, except a key whose options say merge, where you send only the fields to change and the others keep their values; null restores the default. A key whose options say needsApproval, or a part of one listed under needsApprovalParts, is not changed here and nothing is applied: the answer is the exact app_stage_settings call to make, and the user approves it on one card. Act only when the user explicitly asked for this change, and report what changed. If the reply is lost, check the current values before trying again and never retry automatically.",
            json!({"type": "object", "properties": {"changes": {"type": "object", "minProperties": 1, "maxProperties": 16}, "person": {"type": "string", "maxLength": 64, "description": "A profile name or id: change that person's own copy of the settings that belong to a person, instead of your own person's."}}, "required": ["changes"], "additionalProperties": false}),
        )
        .large(),
        update_settings,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::CallOrigin;
    use helm_core::db::MigrationRegistry;
    use helm_ipc::{RecordingSink, Services};
    use std::sync::Arc;

    struct Env {
        _dir: tempfile::TempDir,
        db: Arc<Database>,
        sink: Arc<RecordingSink>,
        services: Arc<Services>,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        reg.initializer("settings-changes", init);
        let db = Arc::new(Database::open(&dir.path().join("t.db"), &reg).unwrap());
        let mut s = Services::new();
        s.insert(db.clone());
        Env {
            _dir: dir,
            db,
            sink: Arc::new(RecordingSink::default()),
            services: Arc::new(s),
        }
    }

    fn ctx(e: &Env) -> ToolCtx {
        ToolCtx {
            caller_chat_id: "chat-1".into(),
            is_child: false,
            tool_call_id: None,
            origin: CallOrigin::Agent,
            services: e.services.clone(),
            events: e.sink.clone(),
            ops: None,
        }
    }

    fn op(e: &Env) -> OpCtx {
        OpCtx {
            services: e.services.clone(),
            events: e.sink.clone(),
        }
    }

    #[test]
    fn updates_apply_alphabetically_and_stop_at_the_first_failure() {
        let e = env();
        let r = update_settings(
            &ctx(&e),
            json!({"changes": {"sidebarWidth": 300, "compactSidebar": true, "newChatPermissionMode": "default", "zoomLevel": 1}}),
        )
        .unwrap();
        // compactSidebar, then newChatPermissionMode needs approval: sidebarWidth and zoomLevel are
        // not tried.
        assert_eq!(r["applied"].as_object().unwrap().len(), 1);
        assert_eq!(r["applied"]["compactSidebar"]["after"], true);
        assert!(r["error"].as_str().unwrap().contains("app_stage_settings"));
        let w =
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::read(tx, "sidebarWidth")))
                .unwrap();
        assert_eq!(w, None);
        assert_eq!(e.sink.kinds(), ["preferences", "external_settings"]);
        let ev = e.sink.events.lock().unwrap()[1].clone();
        assert_eq!(ev.fields["chatId"], "chat-1");
        assert_eq!(ev.fields["changes"][0]["key"], "compactSidebar");
    }

    #[test]
    fn the_all_settings_switch_is_its_own_op_and_a_chat_stages_it() {
        let e = env();
        // Shortcuts are a chat's own to change; the switch no longer holds them back.
        assert!(update_settings(&ctx(&e), json!({"changes": {"keybindings": {}}})).is_ok());
        assert!(all_settings_set(&op(&e), json!({"enabled": "yes"})).is_err());
        let before = e.sink.kinds().len();
        all_settings_set(&op(&e), json!({"enabled": true})).unwrap();
        assert_eq!(e.sink.kinds().len(), before + 1);
        // A chat reaches the switch by staging it, and is told so.
        let why = update_settings(&ctx(&e), json!({"changes": {"agentSettingsAll": false}}))
            .unwrap_err()
            .public;
        assert!(
            why.contains("app_stage_settings") && why.contains("agentSettingsAll"),
            "{why}"
        );
        // The generic preference writer still refuses it.
        assert!(e
            .db
            .write(|tx| prefs::set_generic(tx, "agentSettingsAll", &json!(false)))
            .is_err());
    }

    #[test]
    fn validators_apply_and_what_needs_approval_says_how_to_stage() {
        let e = env();
        let r = update_settings(&ctx(&e), json!({"changes": {"sidebarWidth": 10}}));
        assert!(r.unwrap_err().public.contains("200 to 4096"));
        let many: Map<String, Value> = (0..17).map(|i| (format!("k{i}"), json!(1))).collect();
        assert!(update_settings(&ctx(&e), json!({"changes": many})).is_err());
        let g = get_settings(
            &ctx(&e),
            json!({"keys": ["appearance", "agentSettingsAll", "selection"]}),
        )
        .unwrap();
        assert!(g["settings"].get("appearance").is_some());
        assert_eq!(g["options"]["agentSettingsAll"]["needsApproval"], true);
        assert!(g["options"]["agentSettingsAll"]["approvalReason"].is_string());
        // A name that is no setting is said so, not blamed on the user.
        assert!(g["unavailable"]["selection"]
            .as_str()
            .unwrap()
            .contains("not a Helm setting"));
        // A secret never rides in a value: credentials only names the page to open.
        assert_eq!(g["settings"]["agentSettingsAll"], Value::Null);
        let c = get_settings(&ctx(&e), json!({"keys": ["credentials"]})).unwrap();
        assert_eq!(c["options"]["credentials"]["needsApproval"], true);
        assert!(c["options"]["credentials"]["fields"]["for"]["allowed"]
            .as_array()
            .unwrap()
            .contains(&json!("mcp")));
    }

    /// Every preference key is either changed by the chat or answered with the staging call, and
    /// no answer ever tells a chat to go and ask the user. The same for a chat of any person.
    #[test]
    fn every_preference_key_is_changed_or_staged_and_for_every_person_alike() {
        use crate::settings_allow::{approval_pref_keys, direct_pref_keys, DEAD_ENDS};
        let e = env();
        e.db.write(|tx| {
            tx.execute_batch(
                "CREATE TABLE profiles (id TEXT PRIMARY KEY, is_home INTEGER);
                 INSERT INTO profiles VALUES ('home', 1), ('p-2', 0);
                 ALTER TABLE chats ADD COLUMN profile_id TEXT;
                 INSERT INTO projects (id, name, created_at) VALUES ('pr', 'P', 1);
                 INSERT INTO chats (id, project_id, created_at, updated_at, profile_id)
                 VALUES ('chat-1', 'pr', 1, 1, 'home'), ('chat-2', 'pr', 1, 1, 'p-2');",
            )
        })
        .unwrap();
        let as_chat = |chat: &str| {
            let mut c = ctx(&e);
            c.caller_chat_id = chat.into();
            c
        };
        let kinds: Vec<(&str, bool)> = direct_pref_keys()
            .into_iter()
            .map(|k| (k, true))
            .chain(approval_pref_keys().into_iter().map(|k| (k, false)))
            .collect();
        assert!(kinds.len() > 50);
        for (key, direct) in kinds {
            let mut said = Vec::new();
            for chat in ["chat-1", "chat-2"] {
                // null restores the default, which every key accepts.
                let r = update_settings(&as_chat(chat), json!({"changes": {key: null}}));
                said.push(match r {
                    Ok(_) => "applied".to_owned(),
                    Err(err) => {
                        assert!(
                            !direct,
                            "{key}: a direct key was turned away: {}",
                            err.public
                        );
                        assert!(
                            err.public.contains("app_stage_settings"),
                            "{key}: {}",
                            err.public
                        );
                        for dead in DEAD_ENDS {
                            assert!(!err.public.to_lowercase().contains(dead), "{key}");
                        }
                        err.public
                    }
                });
                // What is staged is checked with the key's own validators and nothing is kept.
                let staged = apply_approved(
                    &as_chat(chat).services,
                    &*e.sink,
                    chat,
                    None,
                    &[(key.to_owned(), Value::Null)],
                    false,
                );
                match (direct, staged) {
                    (true, Err(m)) => assert!(m.contains("app_update_settings"), "{key}: {m}"),
                    (false, Ok(done)) => assert_eq!(done.len(), 1, "{key}"),
                    (d, r) => panic!("{key} direct={d}: {r:?}"),
                }
            }
            assert_eq!(
                said[0], said[1],
                "{key}: the two people were answered differently"
            );
            assert_eq!(said[0] == "applied", direct, "{key}");
        }
    }

    /// A rule that upper-cases a folder and counts commits, for the generic writer's hooks.
    struct Shout;
    static SHOUTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    impl crate::PrefRule for Shout {
        fn key(&self) -> &'static str {
            "updateSource"
        }
        fn prepare(
            &self,
            _tx: &Transaction<'_>,
            _before: Option<&Value>,
            value: &Value,
        ) -> Result<Value, String> {
            match value.as_str() {
                Some("nope") => Err("That folder is taken.".into()),
                Some(s) => Ok(json!(s.to_uppercase())),
                None => Err("A folder is text.".into()),
            }
        }
        fn after_commit(&self, _after: Option<&Value>) {
            SHOUTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn an_approval_setting_is_read_by_a_chat_and_changed_only_on_approval() {
        let e = env();
        let mut s = Services::new();
        s.insert(e.db.clone());
        s.insert(Arc::new(PrefRules(vec![Arc::new(Shout)])));
        let services = Arc::new(s);
        let mut c = ctx(&e);
        c.services = services.clone();
        let read = |k: &str| {
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::read(tx, k)))
                .unwrap()
        };
        // A chat reads it, flagged, and is told how to stage it.
        let g = get_settings(&c, json!({"keys": ["newChatPermissionMode"]})).unwrap();
        assert_eq!(g["options"]["newChatPermissionMode"]["needsApproval"], true);
        assert_eq!(
            g["options"]["newChatPermissionMode"]["allowed"][1],
            "default"
        );
        let all = get_settings(&c, json!({})).unwrap();
        assert!(all["settings"].get("newChatPermissionMode").is_some());
        let r = update_settings(&c, json!({"changes": {"newChatPermissionMode": "default"}}));
        let said = r.unwrap_err().public;
        assert!(
            said.contains("app_stage_settings") && said.contains("newChatPermissionMode"),
            "{said}"
        );
        // What a chat changes itself is not staged: it is told the call to make.
        let low = [("compactSidebar".to_owned(), json!(true))];
        let never = apply_approved(&services, &*e.sink, "chat-1", None, &low, true).unwrap_err();
        assert!(never.contains("app_update_settings"), "{never}");
        // Checked up front with the key's own validators, and nothing kept.
        let want = [
            ("updateSource".to_owned(), json!("d:/dist")),
            ("newChatPermissionMode".to_owned(), json!("default")),
        ];
        let dry = apply_approved(&services, &*e.sink, "chat-1", None, &want, false).unwrap();
        assert_eq!(dry[0].after, Some(json!("D:/DIST")), "the rule's value");
        assert_eq!(
            (read("newChatPermissionMode"), e.sink.kinds().len()),
            (None, 0)
        );
        let bad = [("newChatPermissionMode".to_owned(), json!("plan"))];
        let why = apply_approved(&services, &*e.sink, "chat-1", None, &bad, false).unwrap_err();
        assert!(why.contains("\"acceptEdits\""), "{why}");
        // All or nothing: the second change fails, so the first is not kept either.
        let half = [
            ("newChatPermissionMode".to_owned(), json!("default")),
            ("updateSource".to_owned(), json!("nope")),
        ];
        let why = apply_approved(&services, &*e.sink, "chat-1", None, &half, true).unwrap_err();
        assert!(why.contains("taken"), "{why}");
        assert_eq!(read("newChatPermissionMode"), None);
        // Approved: stored, announced to the interface and the rule, listed for the user's Undo.
        let shouts = SHOUTS.load(std::sync::atomic::Ordering::SeqCst);
        let done = apply_approved(&services, &*e.sink, "chat-1", None, &want, true).unwrap();
        assert_eq!(read("newChatPermissionMode"), Some(json!("default")));
        assert_eq!(read("updateSource"), Some(json!("D:/DIST")));
        assert_eq!(SHOUTS.load(std::sync::atomic::Ordering::SeqCst), shouts + 1);
        assert_eq!(e.sink.kinds(), ["preferences", "external_settings"]);
        let said = serde_json::to_value(&e.sink.events.lock().unwrap()[1]).unwrap();
        assert_eq!(
            said["approved"],
            json!(true),
            "no notice for an approved card"
        );
        let mut o = op(&e);
        o.services = services.clone();
        let listed = changes_list(&o, Value::Null).unwrap();
        assert_eq!(listed["changes"].as_array().unwrap().len(), 2);
        let ids: Vec<i64> = done.iter().filter_map(|a| a.change_id).collect();
        undo(&o, json!({"changeIds": ids})).unwrap();
        assert_eq!(
            (read("newChatPermissionMode"), read("updateSource")),
            (None, None)
        );
        assert_eq!(SHOUTS.load(std::sync::atomic::Ordering::SeqCst), shouts + 2);
    }

    #[test]
    fn get_reports_each_keys_options_and_default() {
        let e = env();
        let g = get_settings(&ctx(&e), json!({"keys": ["sendShortcut", "zoomLevel"]})).unwrap();
        assert_eq!(g["settings"]["sendShortcut"], Value::Null);
        let o = &g["options"]["sendShortcut"];
        assert_eq!(o["allowed"], json!(["enter", "mod-enter"]));
        assert_eq!(o["default"], "mod-enter");
        assert_eq!(g["options"]["zoomLevel"]["max"], 200);
        // Without keys, every visible key carries its options.
        let all = get_settings(&ctx(&e), json!({})).unwrap();
        assert_eq!(
            all["options"].as_object().unwrap().len(),
            all["settings"].as_object().unwrap().len()
        );
    }

    #[test]
    fn a_value_outside_a_keys_options_is_refused_and_not_stored() {
        let e = env();
        let r = update_settings(&ctx(&e), json!({"changes": {"sendShortcut": "ctrl-enter"}}));
        let why = r.unwrap_err().public;
        assert!(why.contains("\"enter\" or \"mod-enter\""), "{why}");
        let stored =
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::read(tx, "sendShortcut")))
                .unwrap();
        assert_eq!(stored, None);
        assert!(
            e.sink.kinds().is_empty(),
            "a refused change announces nothing"
        );
        // A valid value applies, and null restores the default.
        let r = update_settings(&ctx(&e), json!({"changes": {"sendShortcut": "enter"}})).unwrap();
        assert_eq!(r["applied"]["sendShortcut"]["after"], "enter");
        let r = update_settings(&ctx(&e), json!({"changes": {"sendShortcut": null}})).unwrap();
        assert_eq!(r["applied"]["sendShortcut"]["after"], Value::Null);
    }

    #[test]
    fn font_sizes_and_sounds_merge_field_by_field() {
        let e = env();
        let read = |k: &str| {
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::read(tx, k)))
                .unwrap()
        };
        // Nothing stored: the default fills in what the update leaves out.
        let r = update_settings(
            &ctx(&e),
            json!({"changes": {"fontSizes": {"interface": 15}}}),
        )
        .unwrap();
        assert_eq!(
            r["applied"]["fontSizes"]["after"],
            json!({"response": 14, "review": 10, "interface": 15})
        );
        update_settings(
            &ctx(&e),
            json!({"changes": {"fontSizes": {"response": 18}}}),
        )
        .unwrap();
        assert_eq!(
            read("fontSizes"),
            Some(json!({"response": 18, "review": 10, "interface": 15}))
        );
        update_settings(&ctx(&e), json!({"changes": {"sounds": {"volume": 30}}})).unwrap();
        assert_eq!(
            read("sounds"),
            Some(
                json!({"enabled": true, "volume": 30, "themed": true, "cues": false, "focused": false})
            )
        );
        // A wrong field is still refused, and the stored value is untouched.
        assert!(update_settings(&ctx(&e), json!({"changes": {"sounds": {"loud": 1}}})).is_err());
        assert_eq!(read("sounds").unwrap()["volume"], 30);
        // Null restores the default.
        update_settings(&ctx(&e), json!({"changes": {"fontSizes": null}})).unwrap();
        assert_eq!(read("fontSizes"), None);
    }

    #[test]
    fn own_colours_are_merged_into_the_active_profiles_entry() {
        let e = env();
        let read = || {
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::read(tx, "customColours")))
                .unwrap()
        };
        // No profile chosen: the "default" entry takes the change, and the screen is told at once.
        let r = update_settings(
            &ctx(&e),
            json!({"changes": {"customColours": {"accentHue": 4}}}),
        )
        .unwrap();
        assert_eq!(
            r["applied"]["customColours"]["after"],
            json!({"default": {"accentHue": 4}})
        );
        assert_eq!(e.sink.kinds(), ["preferences", "external_settings"]);
        // Other fields merge into the same entry.
        update_settings(
            &ctx(&e),
            json!({"changes": {"customColours": {"tint": "soft"}}}),
        )
        .unwrap();
        assert_eq!(
            read(),
            Some(json!({"default": {"accentHue": 4, "tint": "soft"}}))
        );
        // With a profile active, its entry is the one that changes and "default" is left alone.
        e.db.write(|tx| prefs::set_raw(tx, "activeProfile", &json!("p-1")))
            .unwrap();
        update_settings(
            &ctx(&e),
            json!({"changes": {"customColours": {"accentHue": 235}}}),
        )
        .unwrap();
        assert_eq!(
            read(),
            Some(json!({"default": {"accentHue": 4, "tint": "soft"}, "p-1": {"accentHue": 235}}))
        );
        // A hue out of range is refused and nothing is stored; null clears only this profile's entry.
        assert!(update_settings(
            &ctx(&e),
            json!({"changes": {"customColours": {"accentHue": 360}}})
        )
        .is_err());
        update_settings(&ctx(&e), json!({"changes": {"customColours": null}})).unwrap();
        assert_eq!(
            read(),
            Some(json!({"default": {"accentHue": 4, "tint": "soft"}}))
        );
        assert_eq!(
            get_settings(&ctx(&e), json!({"keys": ["customColours"]})).unwrap()["options"]
                ["customColours"]["merge"],
            true
        );
        // A chat that belongs to a profile changes that profile's colours, whichever the sidebar
        // shows.
        e.db.write(|tx| {
            tx.execute_batch(
                "CREATE TABLE profiles (id TEXT PRIMARY KEY, is_home INTEGER);
                 INSERT INTO profiles VALUES ('home', 1), ('p-2', 0);
                 ALTER TABLE chats ADD COLUMN profile_id TEXT;
                 INSERT INTO projects (id, name, created_at) VALUES ('pr', 'P', 1);
                 INSERT INTO chats (id, project_id, created_at, updated_at, profile_id)
                 VALUES ('chat-1', 'pr', 1, 1, 'p-2');",
            )
        })
        .unwrap();
        update_settings(
            &ctx(&e),
            json!({"changes": {"customColours": {"accentHue": 120}}}),
        )
        .unwrap();
        assert_eq!(read().unwrap()["p-2"], json!({"accentHue": 120}));
    }

    #[test]
    fn hidden_skills_with_a_leading_dollar_are_refused_on_write() {
        let e = env();
        let r = update_settings(
            &ctx(&e),
            json!({"changes": {"hiddenSkills": ["review", "$deploy"]}}),
        );
        let why = r.unwrap_err().public;
        assert!(
            why.contains("hiddenSkills[1] must not start with $"),
            "{why}"
        );
        let stored =
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::read(tx, "hiddenSkills")))
                .unwrap();
        assert_eq!(stored, None);
        let r =
            update_settings(&ctx(&e), json!({"changes": {"hiddenSkills": ["review"]}})).unwrap();
        assert_eq!(r["applied"]["hiddenSkills"]["after"], json!(["review"]));
    }

    /// The part of the stand-in key a chat stages.
    const OPEN: &[crate::StagedPart] = &[crate::StagedPart::new(
        "open",
        "Opening it lets the stand-in act, so you approve it.",
    )];

    /// A stand-in extension: one key holding `{open, level}`; a chat stages `open` and changes
    /// `level`. Each person has their own copy, as the channel policies do.
    struct Fake(Option<String>);
    impl Fake {
        fn slot(&self) -> String {
            match &self.0 {
                Some(who) => format!("localGameLiftMinutes@{who}"),
                None => "localGameLiftMinutes".to_owned(),
            }
        }
    }
    impl crate::SettingsExtension for Fake {
        fn staged_parts(&self, _key: &str) -> &'static [crate::StagedPart] {
            OPEN
        }
        fn keys(&self) -> Vec<&'static str> {
            vec!["localGameLiftMinutes", "unclassifiedFake"]
        }
        fn describe(&self, key: &str) -> Option<Value> {
            (key == "localGameLiftMinutes" || key == "unclassifiedFake")
                .then(|| json!({"type": "object", "default": {"open": false, "level": 1}}))
        }
        fn read(&self, tx: &Transaction<'_>, _key: &str) -> Value {
            prefs::read(tx, "desktopPet")
                .and_then(|v| v.get(self.slot()).cloned())
                .unwrap_or_else(|| json!({"open": false, "level": 1}))
        }
        fn apply(
            &self,
            tx: &Transaction<'_>,
            key: &str,
            value: &Value,
        ) -> Result<(Value, Value), String> {
            let before = self.read(tx, key);
            let mut after = before.clone();
            for f in ["open", "level"] {
                if let Some(v) = value.get(f) {
                    after[f] = v.clone();
                }
            }
            let mut all = prefs::read(tx, "desktopPet").unwrap_or_else(|| json!({}));
            all[self.slot()] = after.clone();
            prefs::set_raw(tx, "desktopPet", &all).unwrap();
            Ok((before, after))
        }
        fn restore(&self, tx: &Transaction<'_>, _key: &str, value: &Value) -> Result<(), String> {
            let mut all = prefs::read(tx, "desktopPet").unwrap_or_else(|| json!({}));
            all[self.slot()] = value.clone();
            prefs::set_raw(tx, "desktopPet", &all).map_err(|e| e.to_string())
        }
        fn for_chat(
            &self,
            tx: &Transaction<'_>,
            chat: &str,
        ) -> Option<Arc<dyn crate::SettingsExtension>> {
            let who = crate::settings_ext::chat_profile(tx, chat)?;
            self.for_person(tx, &who)
        }
        fn for_person(
            &self,
            _tx: &Transaction<'_>,
            profile: &str,
        ) -> Option<Arc<dyn crate::SettingsExtension>> {
            Some(Arc::new(Fake(Some(profile.to_owned()))))
        }
        fn changed_event(&self, _key: &str) -> AppEvent {
            AppEvent::new("fake_changed")
        }
        fn details(&self, _tx: &Transaction<'_>, _key: &str) -> Option<Value> {
            Some(json!({"queue": []}))
        }
        fn after_commit(&self, _key: &str) {
            COMMITS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// How many times the stand-in was told a change had committed.
    static COMMITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn with_fake(e: &Env) -> ToolCtx {
        let mut s = Services::new();
        s.insert(e.db.clone());
        s.insert(Arc::new(crate::SettingsExtensions(vec![Arc::new(Fake(
            None,
        ))])));
        let mut c = ctx(e);
        c.services = Arc::new(s);
        c
    }

    #[test]
    fn an_extension_key_is_listed_changed_staged_recorded_and_undone() {
        let e = env();
        let c = with_fake(&e);
        let g = get_settings(&c, json!({})).unwrap();
        assert_eq!(
            g["settings"]["localGameLiftMinutes"],
            json!({"open": false, "level": 1})
        );
        assert_eq!(g["options"]["localGameLiftMinutes"]["default"]["level"], 1);
        assert_eq!(
            g["options"]["localGameLiftMinutes"]["needsApprovalParts"][0]["path"],
            "open"
        );
        // Read-only facts ride along beside the value, only for keys that have them.
        assert_eq!(g["details"]["localGameLiftMinutes"], json!({"queue": []}));
        assert!(
            get_settings(&ctx(&e), json!({"keys": ["appearance"]})).unwrap()["details"].is_null()
        );
        assert_eq!(
            g["options"].as_object().unwrap().len(),
            g["settings"].as_object().unwrap().len()
        );
        // A part that needs approval changes nothing and answers with the call to make; nothing
        // is recorded or announced.
        let r = update_settings(
            &c,
            json!({"changes": {"localGameLiftMinutes": {"open": true}}}),
        );
        let said = r.unwrap_err().public;
        assert!(
            said.contains("localGameLiftMinutes.open") && said.contains("app_stage_settings"),
            "{said}"
        );
        assert!(e.sink.kinds().is_empty());
        // Repeating the part at its current value is no change, so it goes ahead.
        update_settings(
            &c,
            json!({"changes": {"localGameLiftMinutes": {"open": false, "level": 2}}}),
        )
        .unwrap();
        e.sink.events.lock().unwrap().clear();
        // Staged, it is checked, and on approval it is applied with the part included.
        let staged = [(
            "localGameLiftMinutes".to_owned(),
            json!({"open": true, "level": 3}),
        )];
        let dry = apply_approved(&c.services, &*e.sink, "chat-1", None, &staged, false).unwrap();
        assert_eq!(dry[0].after.as_ref().unwrap()["open"], true);
        assert!(e.sink.kinds().is_empty(), "checking announces nothing");
        let done = apply_approved(&c.services, &*e.sink, "chat-1", None, &staged, true).unwrap();
        assert_eq!(done[0].after.as_ref().unwrap()["level"], 3);
        e.sink.events.lock().unwrap().clear();
        // An extension key nobody gave an access to is no setting: a typo, not a policy.
        let r = update_settings(&c, json!({"changes": {"unclassifiedFake": {"level": 3}}}));
        assert!(r.unwrap_err().public.contains("not a Helm setting"));
        assert!(e.sink.kinds().is_empty());
        let commits = COMMITS.load(std::sync::atomic::Ordering::SeqCst);
        let r = update_settings(
            &c,
            json!({"changes": {"localGameLiftMinutes": {"level": 4}}}),
        )
        .unwrap();
        assert!(COMMITS.load(std::sync::atomic::Ordering::SeqCst) > commits);
        assert_eq!(r["applied"]["localGameLiftMinutes"]["before"]["level"], 3);
        assert_eq!(r["applied"]["localGameLiftMinutes"]["after"]["level"], 4);
        // Its own event, not a preference change.
        assert_eq!(e.sink.kinds(), ["fake_changed", "external_settings"]);
        let id = r["applied"]["localGameLiftMinutes"]["changeId"]
            .as_i64()
            .unwrap();
        let mut o = op(&e);
        o.services = c.services.clone();
        let u = undo(&o, json!({"changeIds": [id]})).unwrap();
        assert!(COMMITS.load(std::sync::atomic::Ordering::SeqCst) > commits + 1);
        assert_eq!(u["restored"]["localGameLiftMinutes"]["level"], 3);
        let g = get_settings(&c, json!({"keys": ["localGameLiftMinutes"]})).unwrap();
        assert_eq!(g["settings"]["localGameLiftMinutes"]["level"], 3);
        assert_eq!(
            e.sink.kinds().last().map(String::as_str),
            Some("fake_changed")
        );
    }

    /// A setting that belongs to a person is that person's copy for their chats: a second
    /// person's chat changes theirs, Undo puts back the copy the change came from, and naming
    /// the other person is how a call reaches theirs, to read and to change, with the same Undo.
    #[test]
    fn each_person_changes_their_own_copy_of_a_per_person_key_and_reaches_the_others_by_naming() {
        let e = env();
        e.db.write(|tx| {
            tx.execute_batch(
                "CREATE TABLE profiles (id TEXT PRIMARY KEY, name TEXT, is_home INTEGER);
                 INSERT INTO profiles VALUES ('home', 'Ann', 1), ('p-2', 'Bea', 0);
                 ALTER TABLE chats ADD COLUMN profile_id TEXT;
                 INSERT INTO projects (id, name, created_at) VALUES ('pr', 'P', 1);
                 INSERT INTO chats (id, project_id, created_at, updated_at, profile_id)
                 VALUES ('chat-1', 'pr', 1, 1, 'home'), ('chat-2', 'pr', 1, 1, 'p-2');",
            )
        })
        .unwrap();
        let c = with_fake(&e);
        let as_chat = |chat: &str| {
            let mut x = ctx(&e);
            x.services = c.services.clone();
            x.caller_chat_id = chat.into();
            x
        };
        let set = |chat: &str, person: Option<&str>, level: i64| {
            let mut args = json!({"changes": {"localGameLiftMinutes": {"level": level}}});
            if let Some(p) = person {
                args["person"] = json!(p);
            }
            update_settings(&as_chat(chat), args)
        };
        let level = |chat: &str, person: Option<&str>| {
            let mut args = json!({"keys": ["localGameLiftMinutes"]});
            if let Some(p) = person {
                args["person"] = json!(p);
            }
            get_settings(&as_chat(chat), args).unwrap()["settings"]["localGameLiftMinutes"]["level"]
                .clone()
        };
        let first = set("chat-1", None, 5).unwrap();
        set("chat-2", None, 7).unwrap();
        assert_eq!(
            (level("chat-1", None), level("chat-2", None)),
            (json!(5), json!(7))
        );
        let mut o = op(&e);
        o.services = c.services.clone();
        let id = first["applied"]["localGameLiftMinutes"]["changeId"]
            .as_i64()
            .unwrap();
        undo(&o, json!({"changeIds": [id]})).unwrap();
        assert_eq!(
            (level("chat-1", None), level("chat-2", None)),
            (json!(1), json!(7))
        );
        // Naming Bea (by name or by id) reads and changes hers from Ann's chat, and Undo goes
        // back to hers.
        assert_eq!(level("chat-1", Some("bea")), json!(7));
        let theirs = set("chat-1", Some("Bea"), 9).unwrap();
        assert_eq!(
            (level("chat-2", None), level("chat-1", None)),
            (json!(9), json!(1)),
            "Ann's own copy is untouched"
        );
        assert_eq!(level("chat-1", Some("p-2")), json!(9));
        let id = theirs["applied"]["localGameLiftMinutes"]["changeId"]
            .as_i64()
            .unwrap();
        undo(&o, json!({"changeIds": [id]})).unwrap();
        assert_eq!(level("chat-2", None), json!(7));
        let why = set("chat-1", Some("Nobody"), 3).unwrap_err().public;
        assert!(why.contains("No person called"), "{why}");
    }

    #[test]
    fn an_update_that_changes_nothing_writes_no_ring_entry_and_no_notice() {
        let e = env();
        update_settings(&ctx(&e), json!({"changes": {"sidebarWidth": 300}})).unwrap();
        e.sink.events.lock().unwrap().clear();
        // The same value again, and null on a key with nothing stored.
        let r = update_settings(
            &ctx(&e),
            json!({"changes": {"sidebarWidth": 300, "compactSidebar": null}}),
        )
        .unwrap();
        assert_eq!(r["applied"]["sidebarWidth"]["unchanged"], true);
        assert!(r["applied"]["sidebarWidth"].get("changeId").is_none());
        assert_eq!(r["applied"]["compactSidebar"]["unchanged"], true);
        assert!(e.sink.kinds().is_empty(), "no notice");
        let list = changes_list(&op(&e), json!({})).unwrap();
        assert_eq!(list["changes"].as_array().unwrap().len(), 1);
        // A merge that sends the stored sub-values is a no-op too.
        update_settings(
            &ctx(&e),
            json!({"changes": {"fontSizes": {"interface": 15}}}),
        )
        .unwrap();
        let before = changes_list(&op(&e), json!({})).unwrap()["changes"]
            .as_array()
            .unwrap()
            .len();
        let r = update_settings(
            &ctx(&e),
            json!({"changes": {"fontSizes": {"interface": 15}}}),
        )
        .unwrap();
        assert_eq!(r["applied"]["fontSizes"]["unchanged"], true);
        let after = changes_list(&op(&e), json!({})).unwrap()["changes"]
            .as_array()
            .unwrap()
            .len();
        assert_eq!(before, after);
        // A real change after a no-op still records.
        let r = update_settings(&ctx(&e), json!({"changes": {"sidebarWidth": 310}})).unwrap();
        assert!(r["applied"]["sidebarWidth"]["changeId"].is_i64());
    }

    #[test]
    fn undo_is_all_or_nothing_and_only_if_unchanged() {
        let e = env();
        let r = update_settings(
            &ctx(&e),
            json!({"changes": {"compactSidebar": true, "sidebarWidth": 300}}),
        )
        .unwrap();
        let a = r["applied"]["compactSidebar"]["changeId"].as_i64().unwrap();
        let b = r["applied"]["sidebarWidth"]["changeId"].as_i64().unwrap();
        // The user changes one of them since: nothing is undone.
        e.db.write(|tx| {
            prefs::set_raw(tx, "sidebarWidth", &json!(400))
                .map_err(|_| rusqlite::Error::InvalidQuery)
        })
        .unwrap();
        let err = undo(&op(&e), json!({"changeIds": [a, b]})).unwrap_err();
        assert_eq!(err.code, "conflict");
        let read = |k: &str| {
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::read(tx, k)))
                .unwrap()
        };
        assert_eq!(read("compactSidebar"), Some(json!(true)), "all or nothing");
        // Undo the unchanged one: back to the default (no row).
        let r = undo(&op(&e), json!({"changeIds": [a]})).unwrap();
        assert_eq!(r["restored"]["compactSidebar"], Value::Null);
        assert_eq!(read("compactSidebar"), None);
        assert_eq!(
            undo(&op(&e), json!({"changeIds": [a]})).unwrap_err().code,
            "conflict"
        );
        let list = changes_list(&op(&e), json!({})).unwrap();
        assert_eq!(list["changes"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn undo_refuses_two_changes_to_one_key() {
        let e = env();
        let a = update_settings(&ctx(&e), json!({"changes": {"sidebarWidth": 300}})).unwrap();
        let b = update_settings(&ctx(&e), json!({"changes": {"sidebarWidth": 400}})).unwrap();
        let ids = [
            a["applied"]["sidebarWidth"]["changeId"].as_i64().unwrap(),
            b["applied"]["sidebarWidth"]["changeId"].as_i64().unwrap(),
        ];
        let err = undo(&op(&e), json!({"changeIds": ids})).unwrap_err();
        assert!(err.message.contains("one at a time"), "{}", err.message);
    }

    #[test]
    fn labels_and_shortcuts_with_hidden_characters_or_bad_chords_are_refused() {
        let e = env();
        // Anywhere in a value, nested or not, and in an object key.
        for (key, value, at) in [
            (
                "hiddenSkills",
                json!(["review", "re\u{202e}view"]),
                "hiddenSkills[1]",
            ),
            (
                "fontSizes",
                json!({"interface\u{200b}": 15}),
                "fontSizes.interface",
            ),
        ] {
            let why = update_settings(&ctx(&e), json!({"changes": {key: value}}))
                .unwrap_err()
                .public;
            assert!(why.contains("invisible or direction-changing"), "{why}");
            assert!(why.contains(at), "{why}");
        }
        let stored =
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::read(tx, "hiddenSkills")))
                .unwrap();
        assert_eq!(stored, None);
        // Shortcuts get the chord checks the Settings page applies.
        for (bad, says) in [
            (json!({"a": "Ctrl+\u{200b}K"}), "invisible"),
            (json!({"a\u{2066}": "Ctrl+K"}), "invisible"),
            (json!({"a": "Alt+F4"}), "belongs to Windows"),
            (json!({"a": "Ctrl+K", "b": "mod+k"}), "given to both"),
        ] {
            let why = update_settings(&ctx(&e), json!({"changes": {"keybindings": bad}}))
                .unwrap_err()
                .public;
            assert!(why.contains(says), "{bad}: {why}");
        }
        let ok = update_settings(
            &ctx(&e),
            json!({"changes": {"keybindings": {"a": "Ctrl+K", "b": null}}}),
        );
        assert!(ok.is_ok());
    }

    #[test]
    fn the_ring_keeps_100() {
        let e = env();
        for i in 0..105 {
            update_settings(&ctx(&e), json!({"changes": {"sidebarWidth": 300 + i}})).unwrap();
        }
        let list = changes_list(&op(&e), json!({})).unwrap();
        assert_eq!(list["changes"].as_array().unwrap().len(), 100);
    }

    /// A stand-in that can say, in words, what one of its changes did.
    struct Talker;
    impl crate::SettingsExtension for Talker {
        fn staged_parts(&self, _key: &str) -> &'static [crate::StagedPart] {
            &[]
        }
        fn keys(&self) -> Vec<&'static str> {
            vec!["talked"]
        }
        fn describe(&self, key: &str) -> Option<Value> {
            (key == "talked").then(|| json!({"type": "object"}))
        }
        fn read(&self, _tx: &Transaction<'_>, _key: &str) -> Value {
            json!({})
        }
        fn apply(
            &self,
            _tx: &Transaction<'_>,
            _key: &str,
            value: &Value,
        ) -> Result<(Value, Value), String> {
            Ok((json!({}), value.clone()))
        }
        fn restore(&self, _tx: &Transaction<'_>, _key: &str, _value: &Value) -> Result<(), String> {
            Ok(())
        }
        fn changed_event(&self, _key: &str) -> AppEvent {
            AppEvent::new("talked")
        }
        fn change_summary(
            &self,
            _tx: &Transaction<'_>,
            _key: &str,
            _before: &Value,
            _after: &Value,
        ) -> Option<String> {
            Some("Talked about it.".to_owned())
        }
    }

    #[test]
    fn the_list_names_the_chat_and_says_in_words_what_changed() {
        let e = env();
        // The calling chat is not in the chats table, and no extension can speak: a record from
        // before both carries no title and no words.
        let id =
            record_external_change(&ctx(&e), "silent", json!({"a": 1}), json!({"b": 2})).unwrap();
        assert!(id > 0);
        e.db.write(|tx| {
            tx.execute_batch(
                "INSERT INTO projects (id, kind, name, created_at) VALUES ('p1', 'folder', 'P', 0);
                 INSERT INTO chats (id, project_id, title, created_at, updated_at)
                 VALUES ('chat-1', 'p1', 'Weekend plan', 0, 0);",
            )
        })
        .unwrap();
        record_external_change(&ctx(&e), "talked", json!({"a": 1}), json!({"b": 2})).unwrap();
        // The list, with an extension that can say what its change did in words.
        let mut s = Services::new();
        s.insert(e.db.clone());
        s.insert(Arc::new(SettingsExtensions(vec![Arc::new(Talker)])));
        let o = OpCtx {
            services: Arc::new(s),
            events: e.sink.clone(),
        };
        let list = changes_list(&o, json!({})).unwrap();
        let rows = list["changes"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let newest = &rows[0];
        assert_eq!(newest["chatTitle"], json!("Weekend plan"));
        assert_eq!(newest["summary"], json!("Talked about it."));
        let older = &rows[1];
        assert_eq!(older["chatTitle"], Value::Null);
        assert!(older["summary"].is_null());
    }
}
