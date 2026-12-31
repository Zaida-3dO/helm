//! Settings → Hub for chats: the `telegram`, `voice`, `speaker` and `telegramGroups` keys of
//! `app_get_settings` and `app_update_settings`.
//!
//! Each key is the policy file of the person who owns the chat asking: a chat of any person reads
//! and changes its own person's copy, and Undo goes back to the copy the change came from. A call
//! that names another person (`person`) reaches theirs the same way. A
//! chat changes every field itself, with the Undo notice, except two on the Telegram key:
//! `approvals` and `remoteAnswers` decide what an answer from outside the app may approve, so a
//! chat stages them (`app_stage_settings`) and the user approves. The tools decide that before
//! these adapters run (the key's `staged_parts`); nothing here answers "locked". One part of the
//! `telegramGroups` key stages too: a group's `noteLog`, because it lets people in that Telegram
//! group add lines to a file on this PC, so the user approves where it writes.
//!
//! The `voice` key is the voice chat's policy ([`crate::voice::PolicyFile`]): the model and effort
//! a new voice chat opens with, the idle, age and token limits, and what the attention watch wakes
//! it for. `null` puts the model and effort back to the defaults, and a blank one means the
//! app's usual new-chat setting.
//!
//! The `telegram` value is the whole Telegram policy file: the tag limits, the away-alerts switch,
//! whether approval prompts can be answered from Telegram, whether waiting prompts can be
//! answered from the hub's Remote page, what sends to the person go through their Telegram chat
//! first (gate, digest and its time), and the model and effort a new Telegram chat opens with.
//!
//! The `telegramGroups` value is `{groups: [...]}`, the person's Telegram groups as Settings →
//! Hub → Groups saves them ([`crate::tg_groups`]). An update replaces the whole list and goes
//! through the same check as the Settings page, and, as there, the idle worker of each group chat
//! the change touched is closed once it is stored, so the chat takes it at its next turn. A
//! group's own chat never reaches this key: it is kept to its group tools.
//!
//! An update names only the fields to change; the merged file goes through the same checks as
//! the Settings page (`PolicyFile::check` and the effort set), so a bad value refuses the whole
//! update and stores nothing. `null` resets `model` and `effort` to unset, which leaves new
//! Telegram chats on the app's usual new-chat settings. The file holds no secrets: the bot
//! credentials live in the credential store.

use crate::ai_sync::VoiceChanged;
use crate::telegram::{self, PolicyFile};
use crate::voice;
use helm_hosttools::{SettingsExtension, StagedPart};
use helm_ipc::AppEvent;
use rusqlite::Transaction;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

pub const KEY: &str = "telegram";
pub(crate) const EVENT: &str = "relay_telegram";
/// Model ids are short (a Claude model, or `local/<server>/<model>`); this bounds the stored
/// string without rejecting any id the model picker offers.
const MAX_MODEL_CHARS: usize = 120;
/// The effort set as said to a chat, matching the app's one list of efforts.
const EFFORT_LIST: &str = "low, medium, high, xhigh or max";

pub struct TelegramPolicy {
    dir: PathBuf,
    /// Whose policy: a profile id, or `None` for the home person's.
    profile: Option<String>,
}

/// The fields a chat stages: an answer sent from outside the app can approve things, and a person
/// who gets only what was asked for is not to be written to because a chat changed that.
const TELEGRAM_STAGED: &[StagedPart] = &[
    StagedPart::new(
        "approvals",
        "An answer sent from Telegram can approve things for you, so you approve turning that on.",
    ),
    StagedPart::new(
        "remoteAnswers",
        "An answer sent from the hub's Remote page can approve things for you, so you approve turning that on.",
    ),
    StagedPart::loosening(
        "askedOnly",
        "Chats could write to this person without anyone asking, so you approve turning that off.",
        lets_chats_write,
    ),
];

/// Whether the move takes the "only what was asked for" switch off.
fn lets_chats_write(before: &Value, after: &Value) -> bool {
    before.as_bool() == Some(true) && after.as_bool() != Some(true)
}

/// The extension to register as a [`helm_hosttools::SettingsExtensions`] entry. It owns the
/// channel keys: `telegram`, `voice`, `speaker` and `telegramGroups`.
pub fn settings_extension(profile_dir: &std::path::Path) -> std::sync::Arc<dyn SettingsExtension> {
    settings_extension_with(profile_dir, None, None)
}

/// [`settings_extension`] with what runs once a change to a person's Telegram groups is
/// committed (`None`: nothing), given the person and their list before and after, and what runs
/// once a change to a person's voice policy is committed, given the profile's id.
pub fn settings_extension_with(
    profile_dir: &std::path::Path,
    groups_changed: Option<GroupsChanged>,
    voice_changed: Option<VoiceChanged>,
) -> std::sync::Arc<dyn SettingsExtension> {
    let hook = groups_changed.map(|on_change| {
        Arc::new(GroupsHook {
            on_change,
            pending: std::sync::Mutex::new(Vec::new()),
        })
    });
    let voice_hook = voice_changed.map(|on_change| {
        Arc::new(VoiceHook {
            on_change,
            pending: std::sync::Mutex::new(Vec::new()),
        })
    });
    std::sync::Arc::new(Both::new(profile_dir, None, hook, voice_hook))
}

/// The channel keys behind one registration: each call goes to the policy that owns the key.
struct Both {
    telegram: TelegramPolicy,
    voice: VoicePolicy,
    speaker: SpeakerPolicy,
    groups: GroupsPolicy,
}

impl Both {
    /// The policies of one person (`None`: the home person's).
    fn new(
        dir: &std::path::Path,
        profile: Option<String>,
        hook: Option<Arc<GroupsHook>>,
        voice_hook: Option<Arc<VoiceHook>>,
    ) -> Self {
        Both {
            telegram: TelegramPolicy {
                dir: dir.to_path_buf(),
                profile: profile.clone(),
            },
            voice: VoicePolicy {
                dir: dir.to_path_buf(),
                profile: profile.clone(),
                hook: voice_hook,
            },
            speaker: SpeakerPolicy {
                dir: dir.to_path_buf(),
                profile: profile.clone(),
            },
            groups: GroupsPolicy {
                dir: dir.to_path_buf(),
                profile,
                hook,
            },
        }
    }

    fn owner(&self, key: &str) -> &dyn SettingsExtension {
        match key {
            VOICE_KEY => &self.voice,
            SPEAKER_KEY => &self.speaker,
            GROUPS_KEY => &self.groups,
            _ => &self.telegram,
        }
    }
}

impl SettingsExtension for Both {
    fn keys(&self) -> Vec<&'static str> {
        vec![KEY, VOICE_KEY, SPEAKER_KEY, GROUPS_KEY]
    }
    fn describe(&self, key: &str) -> Option<Value> {
        self.owner(key).describe(key)
    }
    fn staged_parts(&self, key: &str) -> &'static [StagedPart] {
        self.owner(key).staged_parts(key)
    }
    fn for_person(
        &self,
        _tx: &Transaction<'_>,
        profile: &str,
    ) -> Option<Arc<dyn SettingsExtension>> {
        Some(Arc::new(Both::new(
            &self.telegram.dir,
            Some(profile.to_owned()),
            self.groups.hook.clone(),
            self.voice.hook.clone(),
        )))
    }
    fn for_chat(&self, tx: &Transaction<'_>, chat: &str) -> Option<Arc<dyn SettingsExtension>> {
        let profile = helm_hosttools::settings_ext::chat_profile(tx, chat)?;
        Some(Arc::new(Both::new(
            &self.telegram.dir,
            Some(profile),
            self.groups.hook.clone(),
            self.voice.hook.clone(),
        )))
    }
    fn read(&self, tx: &Transaction<'_>, key: &str) -> Value {
        self.owner(key).read(tx, key)
    }
    fn apply(
        &self,
        tx: &Transaction<'_>,
        key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.owner(key).apply(tx, key, value)
    }
    fn check_approved(
        &self,
        tx: &Transaction<'_>,
        key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.owner(key).check_approved(tx, key, value)
    }
    fn restore(&self, tx: &Transaction<'_>, key: &str, value: &Value) -> Result<(), String> {
        self.owner(key).restore(tx, key, value)
    }
    fn changed_event(&self, key: &str) -> AppEvent {
        self.owner(key).changed_event(key)
    }
    fn details(&self, tx: &Transaction<'_>, key: &str) -> Option<Value> {
        self.owner(key).details(tx, key)
    }
    fn after_commit(&self, key: &str) {
        self.owner(key).after_commit(key)
    }
}

fn as_json(f: &PolicyFile) -> Value {
    serde_json::to_value(f).expect("the policy serialises")
}

/// The policy as a value, or a sentence naming what is wrong with it.
fn from_json(v: &Value) -> Result<PolicyFile, String> {
    serde_json::from_value(v.clone()).map_err(|e| {
        format!("Expected maxAgeHours, maxTokens, awayAlerts, approvals, remoteAnswers, and optional model, effort and boardId: {e}")
    })
}

/// Merge `patch` into `base`: objects field by field, anything else replaces.
fn merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(slot) => merge(slot, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (slot, v) => *slot = v.clone(),
    }
}

/// `model` and `effort` back to unset on top of `current`.
fn reset_changeable(current: &Value) -> Value {
    let mut out = current.clone();
    if let Some(o) = out.as_object_mut() {
        o.remove("model");
        o.remove("effort");
    }
    out
}

/// The two fields a chat may set, checked; a sentence naming the problem, if any.
fn check_changeable(patch: &Value) -> Result<(), String> {
    if let Some(m) = patch.get("model") {
        if !m.is_null() {
            let s = m.as_str().ok_or_else(|| format!("{KEY}.model must be a model id or null (null leaves new Telegram chats on the app's usual new-chat settings)."))?;
            if s.trim().is_empty() {
                return Ok(());
            }
            if s.chars().count() > MAX_MODEL_CHARS || s.chars().any(char::is_control) {
                return Err(format!(
                    "{KEY}.model must be a model id from the model picker (one line, at most {MAX_MODEL_CHARS} characters), or null."
                ));
            }
        }
    }
    if let Some(e) = patch.get("effort") {
        if !e.is_null() {
            let s = e
                .as_str()
                .ok_or_else(|| format!("{KEY}.effort must be one of {EFFORT_LIST} or null."))?;
            if !s.trim().is_empty() && !helm_chats::catalogue::is_effort(s.trim()) {
                return Err(format!(
                    "{KEY}.effort must be one of {EFFORT_LIST} or null."
                ));
            }
        }
    }
    Ok(())
}

fn io_err(e: std::io::Error) -> String {
    format!("The Telegram policy could not be saved: {e}")
}

fn options() -> Value {
    json!({
        "type": "object",
        "about": "Settings > Hub: the Telegram chat's tag limits and switches, and the model and effort a new Telegram chat opens with. Change any field except approvals and remoteAnswers, which decide what an answer from outside the app may approve: those two are staged with app_stage_settings and the user approves them, as is turning askedOnly off. Send only the fields to change; the rest stay as they are. null resets model and effort to unset.",
        "default": as_json(&PolicyFile::default()),
        "merge": true,
        "fields": {
            "maxAgeHours": {"type": "integer", "min": 1, "max": 720, "about": "How long a message may wait for the chat to be back before it is dropped."},
            "maxTokens": {"type": "integer", "min": 10_000, "max": 5_000_000, "about": "The running token cap for the Telegram chat."},
            "awayAlerts": {"type": "boolean", "about": "Telegram alerts while the user is away."},
            "approvals": {"type": "boolean", "about": "Approval prompts can be answered with Telegram buttons."},
            "remoteAnswers": {"type": "boolean", "about": "Waiting prompts can be answered from the hub's Remote page."},
            "gate": {"type": "boolean", "about": "What chats and Helm send this person on Telegram goes through their Telegram chat first, which decides for each item: send now, hold for the digest or drop. Off sends straight to the phone."},
            "askedOnly": {"type": "boolean", "about": "This person gets only what a person asked for: a chat's message or question must quote the words that asked for it, and there are no away alerts. Reminders and home alerts still come. Turning it off is staged."},
            "digest": {"type": "boolean", "about": "Items held for later are gathered into a daily digest at digestAt instead of waiting for the next conversation."},
            "digestAt": {"type": "string", "rule": "HH:MM local time, 00:00 to 23:59", "about": "The local time the daily digest runs."},
            "quiet": {"type": "boolean", "about": "Quiet hours, from quietFrom to quietUntil: only what is urgent or was asked for reaches the phone, and the rest comes in one message when they end. Needs gate."},
            "quietFrom": {"type": "string", "rule": "HH:MM local time, 00:00 to 23:59", "about": "When the quiet hours start."},
            "quietUntil": {"type": "string", "rule": "HH:MM local time, 00:00 to 23:59", "about": "When the quiet hours end."},
            "takeTelegram": {"type": "boolean", "nullable": true, "about": "Whether this PC takes its person's Telegram. null: the default, on for the home profile, and for the others only while none of that person's own PCs is on. false: never. Each person can change their own."},
            "model": {"type": "string or null", "rule": "a model id from the model picker (a Claude model, or local/<server>/<model>), at most 120 characters; null or blank: the app's usual new-chat model", "about": "The model a new Telegram chat opens with."},
            "effort": {"type": "enum", "allowed": helm_chats::catalogue::EFFORTS, "nullable": true, "about": "The effort a new Telegram chat opens with; null: the app's usual new-chat effort."},
            "boardId": {"type": "string", "nullable": true, "about": "The board new Telegram chats are shown on, group chats included; null: the board chosen for speaker chats, else the app's own choice."},
        },
    })
}

impl TelegramPolicy {
    /// Check `value`, and store it when `store` is set; answers the policy before and after.
    /// Checking a staged change writes nothing.
    fn put(
        &self,
        tx: &Transaction<'_>,
        value: &Value,
        store: bool,
    ) -> Result<(Value, Value), String> {
        let path = self.policy_path(tx);
        let before = as_json(&telegram::load_file(&path));
        let mut wanted = if value.is_null() {
            reset_changeable(&before)
        } else if value.is_object() {
            check_changeable(value)?;
            let mut m = before.clone();
            merge(&mut m, value);
            m
        } else {
            return Err(format!(
                "{KEY} must be an object with only the fields to change (see options.{KEY}), or null."
            ));
        };
        // A blank one reads as unset, so a chat can clear them the way the page's pickers do.
        if let Some(o) = wanted.as_object_mut() {
            for k in ["model", "effort", "boardId"] {
                let blank = o
                    .get(k)
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty());
                if blank {
                    o.remove(k);
                }
            }
        }
        let merged = from_json(&wanted)?;
        merged.check()?;
        let after = as_json(&merged);
        if store {
            telegram::save_policy(&path, merged).map_err(io_err)?;
        }
        Ok((before, after))
    }

    /// Settings shows one Telegram policy — the home person's. It lives in the home profile's
    /// folder under `relay/people/`; the file the single-person builds left straight under
    /// `relay/` is still read until it moves there, and a fresh PC writes the new place.
    fn policy_path(&self, tx: &Transaction<'_>) -> PathBuf {
        if let Some(who) = &self.profile {
            return older_for_home(
                tx,
                who,
                crate::people::telegram_paths(&self.dir, who).policy,
                telegram::policy_path(&self.dir),
            );
        }
        let per = helm_profiles::store::home(tx)
            .ok()
            .flatten()
            .map(|h| crate::people::telegram_paths(&self.dir, &h.id).policy)
            .unwrap_or_else(|| telegram::policy_path(&self.dir));
        if per.is_file() {
            return per;
        }
        let legacy = telegram::policy_path(&self.dir);
        if legacy.is_file() {
            legacy
        } else {
            per
        }
    }
}

/// The policy file of the person `who`. For the home person it is the older single-person file
/// while that has not moved into the person's folder yet, so a first change keeps the policy the
/// user already had instead of starting from the defaults beside it.
fn older_for_home(tx: &Transaction<'_>, who: &str, per: PathBuf, legacy: PathBuf) -> PathBuf {
    let is_home = helm_profiles::store::home(tx)
        .ok()
        .flatten()
        .is_some_and(|h| h.id == who);
    if is_home && !per.is_file() && legacy.is_file() {
        legacy
    } else {
        per
    }
}

impl SettingsExtension for TelegramPolicy {
    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        TELEGRAM_STAGED
    }

    fn keys(&self) -> Vec<&'static str> {
        vec![KEY]
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == KEY).then(options)
    }

    fn read(&self, tx: &Transaction<'_>, _key: &str) -> Value {
        as_json(&telegram::load_file(&self.policy_path(tx)))
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.put(tx, value, true)
    }

    fn check_approved(
        &self,
        tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.put(tx, value, false)
    }

    fn restore(&self, tx: &Transaction<'_>, _key: &str, value: &Value) -> Result<(), String> {
        let f = from_json(value)?;
        f.check()?;
        telegram::save_policy(&self.policy_path(tx), f).map_err(io_err)
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new(EVENT)
    }
}

// ---- the voice chat's policy ---------------------------------------------------------------

pub const VOICE_KEY: &str = "voice";
pub(crate) const VOICE_EVENT: &str = "relay_voice";

pub struct VoicePolicy {
    dir: PathBuf,
    /// Whose policy: a profile id, or `None` for the home person's.
    profile: Option<String>,
    hook: Option<Arc<VoiceHook>>,
}

/// The profiles whose voice policy was stored but not yet committed, shared by every copy of the
/// extension like [`GroupsHook`]: the model and effort in it are the person's AI choice, which the
/// hub is told of once the change is committed.
struct VoiceHook {
    on_change: VoiceChanged,
    pending: std::sync::Mutex<Vec<String>>,
}

fn voice_json(f: &voice::PolicyFile) -> Value {
    serde_json::to_value(f).expect("the policy serialises")
}

/// The voice policy as a value, or a sentence naming what is wrong with it.
fn voice_from_json(v: &Value) -> Result<voice::PolicyFile, String> {
    serde_json::from_value(v.clone()).map_err(|e| {
        format!("Expected model, effort, idleMinutes, maxAgeHours, maxTokens and watch: {e}")
    })
}

/// The two fields a chat may set, checked; a sentence naming the problem, if any.
fn check_voice_changeable(patch: &Value) -> Result<(), String> {
    if let Some(m) = patch.get("model") {
        if !m.is_null() {
            let s = m.as_str().ok_or_else(|| {
                format!("{VOICE_KEY}.model must be a model id or null (null puts back the default; blank uses the app's usual new-chat model).")
            })?;
            if s.chars().count() > MAX_MODEL_CHARS || s.chars().any(char::is_control) {
                return Err(format!(
                    "{VOICE_KEY}.model must be a model id from the model picker (one line, at most {MAX_MODEL_CHARS} characters), or null."
                ));
            }
        }
    }
    if let Some(e) = patch.get("effort") {
        if !e.is_null() {
            let s = e.as_str().ok_or_else(|| {
                format!("{VOICE_KEY}.effort must be one of {EFFORT_LIST} or null.")
            })?;
            if !s.trim().is_empty() && !helm_chats::catalogue::is_effort(s.trim()) {
                return Err(format!(
                    "{VOICE_KEY}.effort must be one of {EFFORT_LIST} or null."
                ));
            }
        }
    }
    Ok(())
}

fn voice_options() -> Value {
    json!({
        "type": "object",
        "about": "Settings > Hub: the voice chat's model and effort for a new voice chat, its limits, and what the attention watch wakes it for. The model and effort are also the person's AI choice: the phone shows them and can change them, new Telegram chats open with them, and a change made here reaches the phone through the hub. Read all of it and change any field. Send only the fields to change; the rest stay as they are. null puts model and effort back to the defaults.",
        "default": voice_json(&voice::PolicyFile::default()),
        "merge": true,
        "fields": {
            "model": {"type": "string", "rule": "a model id from the model picker (a Claude model, or local/<server>/<model>), at most 120 characters; blank (the default): the model the voice list in Settings > Local models picks when one is set, else Claude Sonnet, which answers speech quickly; null: the default", "about": "The model a new voice chat opens with."},
            "effort": {"type": "enum", "allowed": helm_chats::catalogue::EFFORTS, "blankAllowed": true, "nullable": true, "about": "The effort a new voice chat opens with; blank: the app's usual new-chat effort; null: the default."},
            "takeVoice": {"type": "boolean", "nullable": true, "about": "Whether this PC takes its person's voice line. null: the default, on for the home profile and off for the others; each person can change their own."},
            "idleMinutes": {"type": "integer", "min": 15, "max": 1440, "about": "A message arriving this long after the last one starts a new voice chat."},
            "maxAgeHours": {"type": "integer", "min": 1, "max": 720, "about": "A voice chat this old is left behind."},
            "maxTokens": {"type": "integer", "min": 10_000, "max": 5_000_000, "about": "The running token cap for a voice chat."},
            "watch": {"type": "enum", "allowed": ["off", "flags", "flags+done"], "about": "What the attention watch wakes the voice chat for."},
        },
    })
}

impl VoicePolicy {
    /// Check `value`, and store it when `store` is set; answers the policy before and after.
    /// Checking a staged change writes nothing.
    fn put(
        &self,
        tx: &Transaction<'_>,
        value: &Value,
        store: bool,
    ) -> Result<(Value, Value), String> {
        let file = self.voice_path(tx);
        let before = voice_json(&voice::load_file(&file));
        let mut wanted = if value.is_null() {
            reset_changeable(&before)
        } else if value.is_object() {
            check_voice_changeable(value)?;
            let mut m = before.clone();
            merge(&mut m, value);
            m
        } else {
            return Err(format!(
                "{VOICE_KEY} must be an object with only the fields to change (see options.{VOICE_KEY}), or null."
            ));
        };
        // A null model or effort is the default again.
        let defaults = voice_json(&voice::PolicyFile::default());
        if let Some(o) = wanted.as_object_mut() {
            for k in ["model", "effort"] {
                if o.get(k).is_none_or(|v| v.is_null()) {
                    o.insert(k.to_owned(), defaults[k].clone());
                }
            }
        }
        let merged = voice_from_json(&wanted)?;
        merged.check()?;
        let after = voice_json(&merged);
        if store {
            voice::save_policy(&file, &merged).map_err(voice_io_err)?;
            self.note_change(tx);
        }
        Ok((before, after))
    }

    /// The policy of this person was stored: the hub is told once the change is committed.
    fn note_change(&self, tx: &Transaction<'_>) {
        let Some(h) = &self.hook else {
            return;
        };
        let pid = self.profile.clone().or_else(|| {
            helm_profiles::store::home(tx)
                .ok()
                .flatten()
                .map(|home| home.id)
        });
        if let Some(pid) = pid {
            h.pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(pid);
        }
    }

    /// Settings shows one voice policy — the home person's. As with Telegram, it lives in the
    /// home profile's folder under `relay/people/`, with the older single-person file read
    /// until it moves there.
    fn voice_path(&self, tx: &Transaction<'_>) -> PathBuf {
        if let Some(who) = &self.profile {
            return older_for_home(
                tx,
                who,
                crate::people::voice_paths(&self.dir, who).policy,
                voice::policy_path(&self.dir),
            );
        }
        let per = helm_profiles::store::home(tx)
            .ok()
            .flatten()
            .map(|h| crate::people::voice_paths(&self.dir, &h.id).policy)
            .unwrap_or_else(|| voice::policy_path(&self.dir));
        if per.is_file() {
            return per;
        }
        let legacy = voice::policy_path(&self.dir);
        if legacy.is_file() {
            legacy
        } else {
            per
        }
    }
}

impl SettingsExtension for VoicePolicy {
    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        &[]
    }

    fn keys(&self) -> Vec<&'static str> {
        vec![VOICE_KEY]
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == VOICE_KEY).then(voice_options)
    }

    fn read(&self, tx: &Transaction<'_>, _key: &str) -> Value {
        voice_json(&voice::load_file(&self.voice_path(tx)))
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.put(tx, value, true)
    }

    fn check_approved(
        &self,
        tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.put(tx, value, false)
    }

    fn restore(&self, tx: &Transaction<'_>, _key: &str, value: &Value) -> Result<(), String> {
        let f = voice_from_json(value)?;
        f.check()?;
        voice::save_policy(&self.voice_path(tx), &f).map_err(voice_io_err)?;
        self.note_change(tx);
        Ok(())
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new(VOICE_EVENT)
    }

    fn after_commit(&self, _key: &str) {
        let Some(h) = &self.hook else {
            return;
        };
        let done = std::mem::take(&mut *h.pending.lock().unwrap_or_else(|p| p.into_inner()));
        for pid in done {
            (h.on_change)(&pid);
        }
    }
}

fn voice_io_err(e: std::io::Error) -> String {
    format!("The voice policy could not be saved: {e}")
}

// ---- the room speaker's policy -------------------------------------------------------------

pub const SPEAKER_KEY: &str = "speaker";
const SPEAKER_EVENT: &str = "relay_speaker";

pub struct SpeakerPolicy {
    dir: PathBuf,
    /// Whose policy: a profile id, or `None` for the home person's.
    profile: Option<String>,
}

fn speaker_json(f: &crate::speaker::PolicyFile) -> Value {
    serde_json::to_value(f).expect("the policy serialises")
}

/// The speaker policy as a value, or a sentence naming what is wrong with it.
fn speaker_from_json(v: &Value) -> Result<crate::speaker::PolicyFile, String> {
    serde_json::from_value(v.clone()).map_err(|e| {
        format!("Expected model, effort, takeSpeaker, previousHours, lean and boardId: {e}")
    })
}

/// The two fields a chat may set, checked; a sentence naming the problem, if any.
fn check_speaker_changeable(patch: &Value) -> Result<(), String> {
    if let Some(m) = patch.get("model") {
        if !m.is_null() {
            let s = m.as_str().ok_or_else(|| {
                format!(
                    "{SPEAKER_KEY}.model must be a model id or null (null puts back the default)."
                )
            })?;
            if s.chars().count() > MAX_MODEL_CHARS || s.chars().any(char::is_control) {
                return Err(format!(
                    "{SPEAKER_KEY}.model must be a model id from the model picker (one line, at most {MAX_MODEL_CHARS} characters), or null."
                ));
            }
        }
    }
    if let Some(e) = patch.get("effort") {
        if !e.is_null() {
            let s = e.as_str().ok_or_else(|| {
                format!("{SPEAKER_KEY}.effort must be one of {EFFORT_LIST} or null.")
            })?;
            if !s.trim().is_empty() && !helm_chats::catalogue::is_effort(s.trim()) {
                return Err(format!(
                    "{SPEAKER_KEY}.effort must be one of {EFFORT_LIST} or null."
                ));
            }
        }
    }
    Ok(())
}

fn speaker_options() -> Value {
    json!({
        "type": "object",
        "about": "Settings > Hub: what a new room-speaker chat opens with, and how the house's speakers are taken. Read all of it and change any field. Send only the fields to change; the rest stay as they are. null puts model and effort back to the defaults.",
        "default": speaker_json(&crate::speaker::PolicyFile::default()),
        "merge": true,
        "fields": {
            "model": {"type": "string", "rule": "a model id from the model picker (a Claude model, or local/<server>/<model>), at most 120 characters; blank: the app's usual new-chat model; null: the default", "about": "The model a new room-speaker chat opens with. A spoken answer has to come back in seconds, so the default is a small local model."},
            "effort": {"type": "enum", "allowed": helm_chats::catalogue::EFFORTS, "blankAllowed": true, "nullable": true, "about": "The effort a new room-speaker chat opens with; blank: the app's usual new-chat effort; null: the default."},
            "takeSpeaker": {"type": "boolean", "nullable": true, "about": "Whether this PC takes its person's room speakers. null: the default, on for the home profile and off for the others."},
            "previousHours": {"type": "integer", "min": 0, "max": 72, "about": "Whether a talk that just ended may be named to the next one on that speaker (always within half an hour of the close); 0 never names it."},
            "lean": {"type": "boolean", "about": "Lean speaker chats: a thin system prompt (a short persona and the speaker prompt) and only the Home Assistant server and the tool that sends a message to the phone. Applies to chats started after the change."},
            "boardId": {"type": "string", "nullable": true, "about": "The board new speaker and phone voice chats are shown on, and Telegram chats while the telegram key names none; unset leaves it to the app."},
        },
    })
}

impl SpeakerPolicy {
    /// Check `value`, and store it when `store` is set; answers the policy before and after.
    /// Checking a staged change writes nothing.
    fn put(
        &self,
        tx: &Transaction<'_>,
        value: &Value,
        store: bool,
    ) -> Result<(Value, Value), String> {
        let file = self
            .policy_path(tx)
            .ok_or("Helm has no home profile yet.")?;
        let before = speaker_json(&crate::speaker::load_file(&file));
        let mut wanted = if value.is_null() {
            reset_changeable(&before)
        } else if value.is_object() {
            check_speaker_changeable(value)?;
            let mut m = before.clone();
            merge(&mut m, value);
            m
        } else {
            return Err(format!(
                "{SPEAKER_KEY} must be an object with only the fields to change (see options.{SPEAKER_KEY}), or null."
            ));
        };
        // A null model or effort is the default again.
        let defaults = speaker_json(&crate::speaker::PolicyFile::default());
        if let Some(o) = wanted.as_object_mut() {
            for k in ["model", "effort"] {
                if o.get(k).is_none_or(|v| v.is_null()) {
                    o.insert(k.to_owned(), defaults[k].clone());
                }
            }
        }
        let merged = speaker_from_json(&wanted)?;
        merged.check()?;
        let after = speaker_json(&merged);
        if store {
            crate::speaker::save_policy(&file, &merged).map_err(speaker_io_err)?;
        }
        Ok((before, after))
    }

    /// Settings shows one speaker policy — the home person's, whose file lives in that profile's
    /// folder under `relay/people/`.
    fn policy_path(&self, tx: &Transaction<'_>) -> Option<PathBuf> {
        if let Some(who) = &self.profile {
            return Some(crate::speaker::paths(&self.dir, who).policy);
        }
        helm_profiles::store::home(tx)
            .ok()
            .flatten()
            .map(|h| crate::speaker::paths(&self.dir, &h.id).policy)
    }
}

impl SettingsExtension for SpeakerPolicy {
    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        &[]
    }

    fn keys(&self) -> Vec<&'static str> {
        vec![SPEAKER_KEY]
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == SPEAKER_KEY).then(speaker_options)
    }

    fn read(&self, tx: &Transaction<'_>, _key: &str) -> Value {
        match self.policy_path(tx) {
            Some(p) => speaker_json(&crate::speaker::load_file(&p)),
            None => speaker_json(&crate::speaker::PolicyFile::default()),
        }
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.put(tx, value, true)
    }

    fn check_approved(
        &self,
        tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.put(tx, value, false)
    }

    fn restore(&self, tx: &Transaction<'_>, _key: &str, value: &Value) -> Result<(), String> {
        let f = speaker_from_json(value)?;
        f.check()?;
        let file = self
            .policy_path(tx)
            .ok_or("Helm has no home profile yet.")?;
        crate::speaker::save_policy(&file, &f).map_err(speaker_io_err)
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new(SPEAKER_EVENT)
    }
}

fn speaker_io_err(e: std::io::Error) -> String {
    format!("The speaker policy could not be saved: {e}")
}

// ---- the Telegram groups -------------------------------------------------------------------

pub const GROUPS_KEY: &str = "telegramGroups";

/// The one part of the groups list that needs the user's click: a group's log note, which lets
/// people in a Telegram group add lines to a file on this PC. Everything else in the list is the
/// chat's own, and so is taking a `noteLog` back off.
const NOTE_LOG_PARTS: &[StagedPart] = &[StagedPart::loosening(
    "groups",
    "It lets people in a Telegram group add lines to a file on this PC, so you approve where it writes.",
    note_log_loosens,
)];

/// Whether a move from the groups list before to the list after sets a group's `noteLog` to a
/// value the before list did not have for it: the group's note tool would then write to a place
/// the user has not approved yet. A group added or removed without one, a `noteLog` taken back
/// off, or a change to any other field is the chat's own.
fn note_log_loosens(before: &Value, after: &Value) -> bool {
    let notes = |v: &Value| -> Vec<(String, Value)> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|g| {
                        let id = g.get("groupId")?.as_str()?;
                        Some((
                            id.to_owned(),
                            g.get("noteLog").cloned().unwrap_or(Value::Null),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let (b, a) = (notes(before), notes(after));
    a.iter().any(|(id, note)| {
        *note != Value::Null
            && b.iter()
                .find(|(o, _)| o == id)
                .is_none_or(|(_, o)| o != note)
    })
}

/// What runs once a change to a person's Telegram groups is committed, given the person's
/// profile id and their list before and after (an Undo included).
pub type GroupsChanged = Arc<
    dyn Fn(&str, &[crate::tg_groups::TelegramGroup], &[crate::tg_groups::TelegramGroup])
        + Send
        + Sync,
>;

/// The changes stored but not yet committed, shared by every copy of the extension: the change is
/// stored by the copy bound to the person, and the commit is told to the registered one.
struct GroupsHook {
    on_change: GroupsChanged,
    pending: std::sync::Mutex<Vec<GroupsChange>>,
}

type GroupsChange = (
    String,
    Vec<crate::tg_groups::TelegramGroup>,
    Vec<crate::tg_groups::TelegramGroup>,
);

pub struct GroupsPolicy {
    dir: PathBuf,
    /// Whose groups: a profile id, or `None` for the home person's.
    profile: Option<String>,
    hook: Option<Arc<GroupsHook>>,
}

fn groups_json(groups: &[crate::tg_groups::TelegramGroup]) -> Value {
    json!({ "groups": groups })
}

/// The list in a value, or a sentence naming what is wrong with it. A reset (`null`) empties the
/// list, the way a reset of any other key restores its default; taking a log note that way off is
/// the chat's own, so it is never staged.
fn groups_from_json(v: &Value) -> Result<Vec<crate::tg_groups::TelegramGroup>, String> {
    if v.is_null() {
        return Ok(Vec::new());
    }
    let list = v.get("groups").filter(|_| v.is_object()).ok_or_else(|| {
        format!(
            "{GROUPS_KEY} must be {{groups: [...]}}, the whole list (see options.{GROUPS_KEY})."
        )
    })?;
    serde_json::from_value(list.clone()).map_err(|e| {
        format!(
            "{GROUPS_KEY}.groups: each group has groupId, name, mode (mention, listen, capture or archive), instructions, enabled, memoryAndBoard and noteLog: {e}"
        )
    })
}

fn groups_options() -> Value {
    json!({
        "type": "object",
        "about": "Settings > Hub > Groups: the Telegram groups the hub's bot takes part in for this person, each answered by one chat of its own. Send the whole list; it replaces the one saved. A change to a group applies from its chat's next turn.",
        "default": groups_json(&[]),
        "merge": false,
        "fields": {
            "groups": {"type": "array", "max": crate::tg_groups::MAX_GROUPS, "items": {
                "groupId": {"type": "string", "rule": "the group's Telegram id: a minus sign and digits, once in the list"},
                "name": {"type": "string", "rule": "1 to 40 characters on one line"},
                "mode": {"type": "enum", "allowed": ["mention", "listen", "capture", "archive"], "about": "mention: answers only when someone mentions the bot or replies to it; listen: reads everything and speaks when addressed or useful; capture: reads everything, records what it should and acknowledges with a reaction; archive: keeps every message in the group's chat for search, starts no turn and never says anything in the group."},
                "instructions": {"type": "string", "rule": "at most 8000 characters", "about": "The owner's instructions for the group's chat."},
                "enabled": {"type": "boolean", "about": "Off: the group's messages are dropped."},
                "memoryAndBoard": {"type": "boolean", "default": false, "about": "On: a listen or capture group's chat may search and save shared memories and use the board. A mention or archive group's chat never may."},
                "noteLog": {"type": "object", "about": "The log note a capture group keeps: {path: an absolute path ending in .md; people: 1 to 4 names of letters, spaces, - or '; scores: 1 to 5 allowed values, each between 0 and 10}. Capture mode only. Helm never creates the file, and setting or changing it is staged for the user's approval."},
            }},
        },
    })
}

impl GroupsPolicy {
    /// The person whose groups these are: the one named, else the home person.
    fn profile_id(&self, tx: &Transaction<'_>) -> Option<String> {
        if let Some(who) = &self.profile {
            return Some(who.clone());
        }
        helm_profiles::store::home(tx).ok().flatten().map(|h| h.id)
    }

    fn path(&self, tx: &Transaction<'_>) -> Option<PathBuf> {
        self.profile_id(tx)
            .map(|pid| crate::tg_groups::groups_path(&self.dir, &pid))
    }

    /// Check `value`, and store it when `store` is set; answers the list before and after.
    fn put(
        &self,
        tx: &Transaction<'_>,
        value: &Value,
        store: bool,
    ) -> Result<(Value, Value), String> {
        let pid = self.profile_id(tx).ok_or("Helm has no home profile yet.")?;
        let path = crate::tg_groups::groups_path(&self.dir, &pid);
        let was = crate::tg_groups::load_groups(&path);
        let groups = groups_from_json(value)?;
        crate::tg_groups::check(&groups)?;
        if store {
            crate::tg_groups::save_groups(&path, &groups)
                .map_err(|e| format!("The Telegram groups could not be saved: {e}"))?;
            if let Some(h) = &self.hook {
                h.pending.lock().unwrap_or_else(|p| p.into_inner()).push((
                    pid,
                    was.clone(),
                    groups.clone(),
                ));
            }
        }
        Ok((groups_json(&was), groups_json(&groups)))
    }
}

impl SettingsExtension for GroupsPolicy {
    /// A group's `noteLog` is the one part of the list that needs the user's click; the rest of
    /// the list, and taking a `noteLog` back off, is the chat's own.
    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        NOTE_LOG_PARTS
    }

    fn keys(&self) -> Vec<&'static str> {
        vec![GROUPS_KEY]
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == GROUPS_KEY).then(groups_options)
    }

    fn read(&self, tx: &Transaction<'_>, _key: &str) -> Value {
        match self.path(tx) {
            Some(p) => groups_json(&crate::tg_groups::load_groups(&p)),
            None => groups_json(&[]),
        }
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.put(tx, value, true)
    }

    fn check_approved(
        &self,
        tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        self.put(tx, value, false)
    }

    fn restore(&self, tx: &Transaction<'_>, _key: &str, value: &Value) -> Result<(), String> {
        self.put(tx, value, true).map(|_| ())
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new(crate::tg_groups::EVENT)
    }

    fn after_commit(&self, _key: &str) {
        let Some(h) = &self.hook else {
            return;
        };
        let done = std::mem::take(&mut *h.pending.lock().unwrap_or_else(|p| p.into_inner()));
        for (pid, before, after) in done {
            (h.on_change)(&pid, &before, &after);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::db::{Database, MigrationRegistry};
    use serde_json::json;

    struct Env {
        db: Database,
        ext: TelegramPolicy,
        // Declared last so it outlives the open database when the test ends.
        dir: tempfile::TempDir,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("t.sqlite3"), &MigrationRegistry::new()).unwrap();
        let ext = TelegramPolicy {
            dir: dir.path().join("prof"),
            profile: None,
        };
        Env { db, ext, dir }
    }

    impl Env {
        fn read(&self) -> Value {
            self.db
                .snapshot(|tx| Ok::<_, rusqlite::Error>(self.ext.read(tx, KEY)))
                .unwrap()
        }
        fn apply(&self, v: Value) -> Result<(Value, Value), String> {
            self.db
                .write(|tx| Ok::<_, rusqlite::Error>(self.ext.apply(tx, KEY, &v)))
                .expect("the policy file save is not a sql error")
        }
        fn restore(&self, v: Value) -> Result<(), String> {
            self.db
                .write(|tx| Ok::<_, rusqlite::Error>(self.ext.restore(tx, KEY, &v)))
                .expect("the policy file save is not a sql error")
        }
    }

    #[test]
    fn a_chat_sets_the_telegram_policy_and_undo_puts_it_back() {
        let e = env();
        assert_eq!(e.ext.keys(), vec![KEY]);
        assert!(e.ext.describe(KEY).is_some());
        assert!(e.ext.describe("appearance").is_none());
        assert_eq!(e.ext.changed_event(KEY).kind, EVENT);
        // The said list is the app's own, phrased with an "or".
        let efforts = helm_chats::catalogue::EFFORTS;
        assert_eq!(
            EFFORT_LIST,
            format!(
                "{} or {}",
                efforts[..efforts.len() - 1].join(", "),
                efforts[efforts.len() - 1]
            )
        );

        // Unset to start; the whole policy reads, with its defaults.
        let off = e.read();
        assert_eq!(off["maxAgeHours"], json!(24));
        assert!(off.get("model").is_none());
        assert!(off.get("effort").is_none());

        // A change names only the fields to set.
        let (before, after) = e
            .apply(json!({"model": "local/strata/qwen-small", "effort": "low"}))
            .unwrap();
        assert!(before.get("model").is_none());
        assert_eq!(after["model"], json!("local/strata/qwen-small"));
        assert_eq!(after["effort"], json!("low"));
        // What the file itself holds, as the page would read it back.
        let saved = telegram::load_file(&telegram::policy_path(&e.dir.path().join("prof")));
        assert_eq!(
            saved.new_chat(),
            (Some("local/strata/qwen-small"), Some("low"))
        );
        // Undo (and the page) still see the user's fields untouched.
        assert_eq!(e.read()["maxAgeHours"], json!(24));
        assert_eq!(e.read()["approvals"], json!(false));
        assert_eq!(e.read()["remoteAnswers"], json!(false));

        // A later field change merges with the earlier one; the effort set is the app's.
        let (_, after) = e.apply(json!({"effort": "xhigh"})).unwrap();
        assert_eq!(after["model"], json!("local/strata/qwen-small"));
        assert_eq!(after["effort"], json!("xhigh"));
        for bad in ["ultra", "ULTRA", "HIGH"] {
            let err = e.apply(json!({"effort": bad})).unwrap_err();
            assert!(
                err.contains("low, medium, high, xhigh or max"),
                "{bad}: {err}"
            );
        }
        // (Blank effort is a clear, checked below; it is not a refusal.)

        // Model: a string of the picker's shape, or null; not a number, not absurdly long.
        assert!(e
            .apply(json!({"model": 3}))
            .unwrap_err()
            .contains("model id"));
        let long = "x".repeat(121);
        assert!(e
            .apply(json!({"model": long}))
            .unwrap_err()
            .contains("at most 120"));
        assert!(e
            .apply(json!({"model": "ha\nku"}))
            .unwrap_err()
            .contains("at most 120"));

        // The adapter holds nothing back: the two switches that decide what an outside answer may
        // approve are declared as staged parts, which the tools stage before this ever runs.
        assert_eq!(
            e.ext
                .staged_parts(KEY)
                .iter()
                .map(|p| p.path)
                .collect::<Vec<_>>(),
            ["approvals", "remoteAnswers", "askedOnly"]
        );
        // A chat may let less through to a phone by itself; letting more through again is staged.
        let asked_only = &e.ext.staged_parts(KEY)[2];
        let (off, on) = (json!({"askedOnly": false}), json!({"askedOnly": true}));
        assert!(!asked_only.staged_by(&off, &on));
        assert!(asked_only.staged_by(&on, &off));
        // Every other field is a chat's own: limits and the alerts switch change like the rest.
        let (_, after) = e
            .apply(json!({"maxAgeHours": 48, "awayAlerts": false, "takeTelegram": true}))
            .unwrap();
        assert_eq!(
            (after["maxAgeHours"].clone(), after["awayAlerts"].clone()),
            (json!(48), json!(false))
        );
        assert_eq!(
            after["takeTelegram"],
            json!(true),
            "each person decides their own"
        );
        // Applying the staged switches (the path an approved change takes) stores them.
        let (_, after) = e
            .apply(json!({"approvals": true, "remoteAnswers": true}))
            .unwrap();
        assert_eq!(after["approvals"], json!(true));
        assert!(
            telegram::load_file(&telegram::policy_path(&e.dir.path().join("prof"))).remote_answers
        );
        e.apply(json!({"approvals": false, "remoteAnswers": false, "maxAgeHours": 24, "awayAlerts": true}))
            .unwrap();

        // The merged file goes through the page's own range checks all the same.
        assert!(e
            .apply(json!({"maxAgeHours": 1000, "model": "opus"}))
            .unwrap_err()
            .contains("age limit"));

        // A field outside the policy refuses the whole update.
        assert!(e
            .apply(json!({"token": "abc"}))
            .unwrap_err()
            .contains("maxAgeHours"));
        assert!(e.apply(json!("opus")).unwrap_err().contains("object"));

        // The page's pickers save through the same file: a UI save still round-trips.
        telegram::save_policy(
            &telegram::policy_path(&e.dir.path().join("prof")),
            PolicyFile {
                max_age_hours: 72,
                max_tokens: 50_000,
                away_alerts: false,
                approvals: true,
                remote_answers: false,
                gate: false,
                asked_only: false,
                digest: true,
                digest_at: "06:45".into(),
                quiet: true,
                quiet_from: "23:00".into(),
                quiet_until: "10:30".into(),
                take_telegram: None,
                model: Some("sonnet".into()),
                effort: Some("medium".into()),
                board_id: None,
            },
        )
        .unwrap();
        let now = e.read();
        assert_eq!(now["maxAgeHours"], json!(72));
        assert_eq!(now["model"], json!("sonnet"));
        // A change that repeats the other fields at their current values still sets the effort.
        let (_, after) = e
            .apply(json!({
                "maxAgeHours": 72, "maxTokens": 50_000, "awayAlerts": false, "approvals": true,
                "model": "sonnet", "effort": "max",
            }))
            .unwrap();
        assert_eq!(after["effort"], json!("max"));

        // Undo: the before-value from an earlier apply goes straight back.
        let (before, after) = e.apply(json!({"model": null})).unwrap();
        assert!(after.get("model").is_none());
        e.restore(before).unwrap();
        assert_eq!(e.read()["model"], json!("sonnet"));
        e.restore(after).unwrap();
        assert!(e.read().get("model").is_none());

        // null resets the model and effort and leaves the limits and switches as they are.
        e.apply(json!({"model": "opus", "effort": "high", "awayAlerts": false}))
            .unwrap();
        e.apply(json!(null)).unwrap();
        let back = e.read();
        assert!(back.get("model").is_none());
        assert!(back.get("effort").is_none());
        assert_eq!(back["awayAlerts"], json!(false));
        // Blank string clears, the way the picker's "App default" option saves.
        e.apply(json!({"model": "opus"})).unwrap();
        e.apply(json!({"model": ""})).unwrap();
        assert!(e.read().get("model").is_none());
        // Everything lived under the temp folder's profile path; nothing touched the real one.
        assert!(telegram::policy_path(&e.dir.path().join("prof")).is_file());
    }

    #[test]
    fn a_chat_sets_the_voice_chats_policy_and_undo_puts_it_back() {
        let e = env();
        let voice_ext = VoicePolicy {
            dir: e.dir.path().join("prof"),
            profile: None,
            hook: None,
        };
        let apply = |v: Value| {
            e.db.write(|tx| Ok::<_, rusqlite::Error>(voice_ext.apply(tx, VOICE_KEY, &v)))
                .expect("the policy file save is not a sql error")
        };
        let read = || {
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(voice_ext.read(tx, VOICE_KEY)))
                .unwrap()
        };
        // One registration owns both keys, and each goes to its own policy.
        let both = settings_extension(&e.dir.path().join("prof"));
        assert_eq!(both.keys(), vec![KEY, VOICE_KEY, SPEAKER_KEY, GROUPS_KEY]);
        assert!(both.describe(VOICE_KEY).is_some() && both.describe(KEY).is_some());
        assert!(both.describe(SPEAKER_KEY).is_some());
        assert!(both.describe("appearance").is_none());
        assert_eq!(both.changed_event(VOICE_KEY).kind, VOICE_EVENT);
        assert_eq!(both.changed_event(KEY).kind, EVENT);

        // The defaults read in full.
        let start = read();
        assert_eq!(
            (
                start["model"].as_str(),
                start["effort"].as_str(),
                start["idleMinutes"].as_i64()
            ),
            (Some(""), Some("low"), Some(240))
        );
        assert_eq!(start["watch"], json!("flags"));

        // A chat sets the two fields, and the file holds them.
        let (before, after) = apply(json!({"model": "opus", "effort": "high"})).unwrap();
        assert_eq!(before["model"], json!(""));
        assert_eq!(
            (after["model"].as_str(), after["effort"].as_str()),
            (Some("opus"), Some("high"))
        );
        assert_eq!(
            voice::load_file(&voice::policy_path(&e.dir.path().join("prof")))
                .new_chat(crate::voice::Lane::Deep),
            (Some("opus"), Some("high"))
        );
        assert_eq!(read()["idleMinutes"], json!(240));

        // Refusals: a bad effort, a bad model, a bad limit, a stranger, a bare value.
        for bad in ["ultra", "HIGH"] {
            let err = apply(json!({"effort": bad})).unwrap_err();
            assert!(
                err.contains("low, medium, high, xhigh or max"),
                "{bad}: {err}"
            );
        }
        assert!(apply(json!({"model": 3})).unwrap_err().contains("model id"));
        assert!(apply(json!({"model": "ha\nku"}))
            .unwrap_err()
            .contains("at most 120"));
        // The limits and the watch are a chat's own to change.
        apply(json!({"idleMinutes": 30, "watch": "off", "maxTokens": 20_000})).unwrap();
        assert_eq!(read()["watch"], json!("off"));
        assert!(both.staged_parts(VOICE_KEY).is_empty());
        assert!(apply(json!({"idleMinutes": 5}))
            .unwrap_err()
            .contains("idle time"));
        assert!(apply(json!({"token": "abc"}))
            .unwrap_err()
            .contains("idleMinutes"));
        assert!(apply(json!("opus")).unwrap_err().contains("object"));
        // Put the limits back, with the model, in one change.
        assert!(apply(json!({"idleMinutes": 240, "watch": "flags", "model": "sonnet"})).is_ok());
        assert_eq!(read()["model"], json!("sonnet"));

        // Blank means the usual setting; null puts the defaults back; undo restores.
        apply(json!({"model": "", "effort": ""})).unwrap();
        assert_eq!(
            voice::load_file(&voice::policy_path(&e.dir.path().join("prof")))
                .new_chat(crate::voice::Lane::Deep),
            (None, None)
        );
        let (before, after) = apply(json!(null)).unwrap();
        assert_eq!(after["model"], json!(""));
        assert_eq!(after["effort"], json!("low"));
        voice_ext_restore(&e, &voice_ext, &before);
        assert_eq!(read()["effort"], json!(""));
        voice_ext_restore(&e, &voice_ext, &after);
        assert_eq!(read()["effort"], json!("low"));

        // Registered with a hook, a change a chat makes to its person's voice policy, and its
        // Undo, are told once each after the commit, so the hub hears of the new choice.
        let told: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let t = told.clone();
        let both = settings_extension_with(
            &e.dir.path().join("prof"),
            None,
            Some(Arc::new(move |pid: &str| {
                t.lock().unwrap().push(pid.to_owned())
            })),
        );
        let bound =
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(both.for_person(tx, "p1")))
                .unwrap()
                .unwrap();
        e.db.write(|tx| {
            Ok::<_, rusqlite::Error>(bound.apply(tx, VOICE_KEY, &json!({"model": "opus"})))
        })
        .unwrap()
        .unwrap();
        assert!(told.lock().unwrap().is_empty(), "nothing before the commit");
        both.after_commit(VOICE_KEY);
        e.db.write(|tx| Ok::<_, rusqlite::Error>(bound.restore(tx, VOICE_KEY, &after)))
            .unwrap()
            .unwrap();
        both.after_commit(VOICE_KEY);
        both.after_commit(VOICE_KEY);
        assert_eq!(*told.lock().unwrap(), ["p1", "p1"]);
    }

    /// A chat replaces the whole list of Telegram groups itself, checked as Settings checks it,
    /// and Undo puts the list back. Only a group's `noteLog` needs the user's click; the rest of
    /// the list, and taking a `noteLog` back off, is the chat's own.
    #[test]
    fn a_chat_sets_the_telegram_groups_and_undo_puts_them_back() {
        let e = env();
        let prof = e.dir.path().join("prof");
        let ext = GroupsPolicy {
            dir: prof.clone(),
            profile: Some("p1".into()),
            hook: None,
        };
        let apply = |v: Value| {
            e.db.write(|tx| Ok::<_, rusqlite::Error>(ext.apply(tx, GROUPS_KEY, &v)))
                .unwrap()
        };
        let read = || {
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(ext.read(tx, GROUPS_KEY)))
                .unwrap()
        };
        let both = settings_extension(&prof);
        // The one staged part: a group's log note, which lets people in the group write to a
        // file on this PC. Setting or changing one is staged; everything else is the chat's own.
        let parts = both.staged_parts(GROUPS_KEY);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].path, "groups");
        assert!(!parts[0].reason.is_empty());
        let staged =
            |before: Value, after: Value| parts.iter().any(|p| p.staged_by(&before, &after));
        let plain = json!({"groups": [{"groupId": "-100200", "name": "Team", "mode": "capture",
                                        "instructions": "Be brief.", "enabled": true,
                                        "memoryAndBoard": false}]});
        let plain2 = json!({"groups": [{"groupId": "-100200", "name": "Team", "mode": "capture",
                                         "instructions": "Be briefer.", "enabled": true,
                                         "memoryAndBoard": false}]});
        let noted = json!({"groups": [{"groupId": "-100200", "name": "Team", "mode": "capture",
                                        "instructions": "Be brief.", "enabled": true,
                                        "memoryAndBoard": false,
                                        "noteLog": {"path": "C:/notes/team.md", "people": ["Ana"],
                                                    "scores": [1]}}]});
        let noted2 = json!({"groups": [{"groupId": "-100200", "name": "Team", "mode": "capture",
                                         "instructions": "Be brief.", "enabled": true,
                                         "memoryAndBoard": false,
                                         "noteLog": {"path": "C:/notes/other.md", "people": ["Ana"],
                                                     "scores": [1]}}]});
        let empty = json!({"groups": []});
        assert!(!staged(empty.clone(), plain.clone()), "a group without one");
        assert!(staged(empty.clone(), noted.clone()), "setting one");
        assert!(
            staged(plain.clone(), noted.clone()),
            "adding one to a group"
        );
        assert!(
            staged(noted.clone(), noted2.clone()),
            "moving where it writes"
        );
        assert!(!staged(noted.clone(), plain.clone()), "taking one back off");
        assert!(
            !staged(plain.clone(), plain2.clone()),
            "the instructions alone"
        );
        assert_eq!(both.changed_event(GROUPS_KEY).kind, crate::tg_groups::EVENT);
        assert!(both.describe(GROUPS_KEY).is_some());
        assert_eq!(read(), json!({"groups": []}));
        let one = json!({"groups": [{"groupId": "-100200", "name": "Team", "mode": "mention",
                                     "instructions": "Be brief.", "enabled": true,
                                     "memoryAndBoard": false}]});
        let (before, after) = apply(one.clone()).unwrap();
        assert_eq!(before, json!({"groups": []}));
        assert_eq!(after, one);
        assert_eq!(read(), one);
        // A bad list stores nothing: each refusal names what is wrong.
        for (bad, says) in [
            (
                json!({"groups": [{"groupId": "100", "name": "T", "mode": "listen"}]}),
                "groupId",
            ),
            (
                json!({"groups": [{"groupId": "-1", "name": "T", "mode": "shout"}]}),
                "mode",
            ),
            (
                json!({"groups": [{"groupId": "-1", "name": "", "mode": "listen"}]}),
                "name",
            ),
            (json!([]), "whole list"),
        ] {
            let err = apply(bad.clone()).unwrap_err();
            assert!(err.contains(says), "{bad}: {err}");
        }
        assert_eq!(read(), one);
        // Undo: the list before the change comes back.
        e.db.write(|tx| Ok::<_, rusqlite::Error>(ext.restore(tx, GROUPS_KEY, &before)))
            .unwrap()
            .unwrap();
        assert_eq!(read(), json!({"groups": []}));

        // A bare null is the reset every other key gets: whatever the list was, it comes back
        // empty.
        apply(one.clone()).unwrap();
        let (_, after_null) = apply(Value::Null).unwrap();
        assert_eq!(after_null, json!({"groups": []}));
        assert_eq!(read(), json!({"groups": []}));

        // Registered with a hook, a change a chat makes to its person's list, and its Undo, are
        // told once each after the commit, with the list before and after, so the group chats
        // it touched close their idle workers.
        let told: Arc<std::sync::Mutex<Vec<(String, usize, usize)>>> = Arc::default();
        let t = told.clone();
        let both = settings_extension_with(
            &prof,
            Some(Arc::new(move |pid: &str, before: &[_], after: &[_]| {
                t.lock()
                    .unwrap()
                    .push((pid.to_owned(), before.len(), after.len()))
            })),
            None,
        );
        let bound =
            e.db.snapshot(|tx| Ok::<_, rusqlite::Error>(both.for_person(tx, "p1")))
                .unwrap()
                .unwrap();
        e.db.write(|tx| Ok::<_, rusqlite::Error>(bound.apply(tx, GROUPS_KEY, &one)))
            .unwrap()
            .unwrap();
        assert!(told.lock().unwrap().is_empty(), "nothing before the commit");
        both.after_commit(GROUPS_KEY);
        e.db.write(|tx| Ok::<_, rusqlite::Error>(bound.restore(tx, GROUPS_KEY, &before)))
            .unwrap()
            .unwrap();
        both.after_commit(GROUPS_KEY);
        both.after_commit(GROUPS_KEY);
        assert_eq!(
            *told.lock().unwrap(),
            [("p1".to_owned(), 0, 1), ("p1".to_owned(), 1, 0)]
        );
    }

    fn voice_ext_restore(e: &Env, ext: &VoicePolicy, v: &Value) {
        e.db.write(|tx| Ok::<_, rusqlite::Error>(ext.restore(tx, VOICE_KEY, v)))
            .expect("the policy file save is not a sql error")
            .unwrap();
    }
}
