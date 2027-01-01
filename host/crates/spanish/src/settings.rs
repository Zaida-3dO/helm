//! Each person's Spanish settings, the switch every chat has, and the answer to "is the layer on
//! right now for this person and chat". The window maths is pure: it takes the clock reading and
//! a [`Zone`], so tests drive midnight and clock changes without touching the machine's timezone.
//!
//! [`Spanish`] is the shared service: it holds the learner, wakes at the next moment any
//! person's answer changes (a window opening or closing, "off today" ending) and tells the
//! interface and the registered listeners.

use crate::learner::types::{
    Dialect, EsActive, EsActiveReason, EsChatMode, EsSettings, EsWindow, Level, LongReplies,
    Strictness,
};
use crate::learner::{schema, Learner};
use helm_core::db::Database;
use helm_ipc::{AppEvent, EventSink};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::Duration;

pub use helm_schedules::timing::{FixedZone, LocalZone, Zone};

const DAY_MS: i64 = 86_400_000;
const MINUTE_MS: i64 = 60_000;
/// "Off today" lasts until this hour of the next morning, so a late window is one evening.
const OFF_TODAY_HOUR: i64 = 4;
const MAX_MODEL: usize = 200;

type R<T> = rusqlite::Result<T>;

// ---- Reading and writing the record ----

/// `HH:MM` as minutes after midnight.
pub fn parse_hm(s: &str) -> Option<u32> {
    let (h, m) = s.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn window_of(v: &Value) -> Result<Option<EsWindow>, String> {
    if v.is_null() {
        return Ok(None);
    }
    let o = v
        .as_object()
        .ok_or("window is {from, to} as HH:MM, or null for all day.")?;
    if let Some(k) = o.keys().find(|k| *k != "from" && *k != "to") {
        return Err(format!("window has no field \"{k}\"."));
    }
    let get = |k: &str| {
        o.get(k)
            .and_then(Value::as_str)
            .filter(|s| parse_hm(s).is_some())
            .map(str::to_owned)
            .ok_or_else(|| format!("window.{k} is a time as HH:MM (24 hours)."))
    };
    let (from, to) = (get("from")?, get("to")?);
    if from == to {
        return Err("A window must start and end at different times; use null for all day.".into());
    }
    Ok(Some(EsWindow { from, to }))
}

fn off_until_of(v: &Value) -> Result<Option<i64>, String> {
    if v.is_null() {
        return Ok(None);
    }
    let n = v
        .as_i64()
        .or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
        .filter(|n| *n >= 0)
        .ok_or("offUntil is a time in milliseconds since 1970, or null.")?;
    Ok(Some(n))
}

fn model_of(v: &Value) -> Result<Option<String>, String> {
    if v.is_null() {
        return Ok(None);
    }
    let s = v.as_str().map(str::trim).filter(|s| !s.is_empty());
    match s {
        Some(s)
            if s.starts_with("local/")
                && s.chars().count() <= MAX_MODEL
                && !s.chars().any(char::is_control) =>
        {
            Ok(Some(s.to_owned()))
        }
        _ => {
            Err("model is a local model id (local/<server>/<model>), or null for automatic.".into())
        }
    }
}

fn bool_of(v: &Value, name: &str) -> Result<bool, String> {
    v.as_bool()
        .ok_or_else(|| format!("{name} is true or false."))
}

/// Read a record. Strict mode refuses unknown fields and bad values with a message; lenient
/// mode falls back on the default for each field that is not right.
fn parse(v: &Value, strict: bool) -> Result<EsSettings, String> {
    let d = EsSettings::default();
    let Some(o) = v.as_object() else {
        return if strict {
            Err("The Spanish settings are an object.".into())
        } else {
            Ok(d)
        };
    };
    const FIELDS: [&str; 12] = [
        "enabled",
        "everyChat",
        "window",
        "offUntil",
        "dialect",
        "level",
        "strictness",
        "longReplies",
        "phone",
        "model",
        "lessonModel",
        "offline",
    ];
    if strict {
        if let Some(k) = o.keys().find(|k| !FIELDS.contains(&k.as_str())) {
            return Err(format!("\"{k}\" is not a Spanish setting."));
        }
    }
    // One field: its value if present and right, the default if absent, and a refusal (strict)
    // or the default (lenient) if wrong.
    fn field<T>(
        o: &Map<String, Value>,
        name: &str,
        strict: bool,
        default: T,
        read: impl Fn(&Value) -> Result<T, String>,
    ) -> Result<T, String> {
        match o.get(name) {
            None => Ok(default),
            Some(v) => match read(v) {
                Ok(x) => Ok(x),
                Err(e) if strict => Err(e),
                Err(_) => Ok(default),
            },
        }
    }
    fn word<T>(v: &Value, what: &str, parse: impl Fn(&str) -> Option<T>) -> Result<T, String> {
        v.as_str()
            .and_then(parse)
            .ok_or_else(|| format!("{what} is not one of its options."))
    }
    Ok(EsSettings {
        enabled: field(o, "enabled", strict, d.enabled, |v| bool_of(v, "enabled"))?,
        every_chat: field(o, "everyChat", strict, d.every_chat, |v| {
            bool_of(v, "everyChat")
        })?,
        window: field(o, "window", strict, d.window.clone(), window_of)?,
        off_until: field(o, "offUntil", strict, d.off_until, off_until_of)?,
        dialect: field(o, "dialect", strict, d.dialect, |v| {
            word(v, "dialect (es-ES or es-419)", Dialect::parse)
        })?,
        level: field(o, "level", strict, d.level, |v| {
            word(v, "level (auto, A1, A2, B1, B2 or C1)", Level::parse)
        })?,
        strictness: field(o, "strictness", strict, d.strictness, |v| {
            word(
                v,
                "strictness (gentle, normal or stretch)",
                Strictness::parse,
            )
        })?,
        long_replies: field(o, "longReplies", strict, d.long_replies, |v| {
            word(v, "longReplies (summary or full)", |s| match s {
                "summary" => Some(LongReplies::Summary),
                "full" => Some(LongReplies::Full),
                _ => None,
            })
        })?,
        phone: field(o, "phone", strict, d.phone, |v| bool_of(v, "phone"))?,
        model: field(o, "model", strict, d.model.clone(), model_of)?,
        lesson_model: field(o, "lessonModel", strict, d.lesson_model.clone(), model_of)?,
        offline: field(o, "offline", strict, d.offline, |v| bool_of(v, "offline"))?,
    })
}

/// A record from outside: unknown fields and bad values refuse the whole save.
pub fn parse_strict(v: &Value) -> Result<EsSettings, String> {
    parse(v, true)
}

/// The record as JSON, the shape the settings key and the interface use.
pub fn to_value(s: &EsSettings) -> Value {
    serde_json::to_value(s).unwrap_or_else(|_| json!({}))
}

/// A person's record; the defaults when they have none or it is damaged.
pub fn load(conn: &Connection, profile: &str) -> EsSettings {
    conn.query_row(
        "SELECT value FROM es_settings WHERE profile_id = ?1",
        [profile],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    .map_or_else(EsSettings::default, |v| {
        parse(&v, false).unwrap_or_default()
    })
}

/// Everyone with a record of their own.
pub fn profiles(conn: &Connection) -> R<Vec<String>> {
    conn.prepare("SELECT profile_id FROM es_settings")?
        .query_map([], |r| r.get(0))?
        .collect()
}

/// Store a person's record, and write down that it is in force from now: the answer for a moment
/// in the past is read back from these, so a message is judged by the state when it arrived.
pub fn save(tx: &Transaction<'_>, profile: &str, s: &EsSettings) -> R<()> {
    tx.execute(
        "INSERT INTO es_settings (profile_id, value) VALUES (?1, ?2)
         ON CONFLICT(profile_id) DO UPDATE SET value = excluded.value",
        params![profile, to_value(s).to_string()],
    )?;
    remember(tx, profile, s)?;
    Ok(())
}

/// Keep the newest records of each person. A message older than them all counts as not on.
pub fn prune_hist(tx: &Transaction<'_>) -> R<()> {
    tx.execute(
        "DELETE FROM es_settings_hist WHERE rowid IN (
             SELECT rowid FROM (
                 SELECT rowid, ROW_NUMBER() OVER (PARTITION BY profile_id
                     ORDER BY at DESC, rowid DESC) AS n
                 FROM es_settings_hist) WHERE n > 500)",
        [],
    )?;
    Ok(())
}

/// Write a record into the history as in force from now.
fn remember(tx: &Transaction<'_>, profile: &str, s: &EsSettings) -> R<()> {
    tx.execute(
        "INSERT INTO es_settings_hist (profile_id, at, value) VALUES (?1, ?2, ?3)",
        params![profile, helm_core::now_ms(), to_value(s).to_string()],
    )?;
    Ok(())
}

/// The person's record in force at `at`: the newest save at or before it. None when nothing was
/// saved yet then, so nothing that arrived then counts as on.
fn settings_at(conn: &Connection, profile: &str, at: i64) -> Option<EsSettings> {
    conn.query_row(
        "SELECT value FROM es_settings_hist WHERE profile_id = ?1 AND at <= ?2
         ORDER BY at DESC, rowid DESC LIMIT 1",
        params![profile, at],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    .map(|v| parse(&v, false).unwrap_or_default())
}

/// A chat's switch in force at `at`: the newest change at or before it, follow when every change
/// came later. A chat with no history at all (one that carried its switch over from the session or
/// the PC before it) has had today's switch from its start.
fn chat_mode_at(conn: &Connection, chat_id: &str, at: i64) -> EsChatMode {
    conn.query_row(
        "SELECT COALESCE(
             (SELECT mode FROM es_chat_hist WHERE chat_id = ?1 AND at <= ?2
              ORDER BY at DESC, rowid DESC LIMIT 1),
             (SELECT mode FROM es_chat WHERE chat_id = ?1
              AND NOT EXISTS (SELECT 1 FROM es_chat_hist WHERE chat_id = ?1)),
             'follow')",
        params![chat_id, at],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|m| EsChatMode::parse(&m))
    .unwrap_or(EsChatMode::Follow)
}

/// A chat's own switch (`follow` when it has none).
pub fn chat_mode(conn: &Connection, chat_id: &str) -> EsChatMode {
    conn.query_row(
        "SELECT mode FROM es_chat WHERE chat_id = ?1",
        [chat_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|m| EsChatMode::parse(&m))
    .unwrap_or(EsChatMode::Follow)
}

/// Set a chat's switch; `follow` removes it.
pub fn set_chat_mode(tx: &Transaction<'_>, chat_id: &str, mode: EsChatMode) -> Result<(), String> {
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM chats WHERE id = ?1)",
            [chat_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if !exists {
        return Err("That chat does not exist.".into());
    }
    let written = match mode {
        EsChatMode::Follow => tx.execute("DELETE FROM es_chat WHERE chat_id = ?1", [chat_id]),
        m => tx.execute(
            "INSERT INTO es_chat (chat_id, mode) VALUES (?1, ?2)
             ON CONFLICT(chat_id) DO UPDATE SET mode = excluded.mode",
            params![chat_id, m.as_str()],
        ),
    };
    written.map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO es_chat_hist (chat_id, at, mode) VALUES (?1, ?2, ?3)",
        params![chat_id, helm_core::now_ms(), mode.as_str()],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Whether a chat runs on another computer than this one (its worker, and so its messages,
/// are not here to render). A chat that records no device, or a database with no device row, is
/// this computer's.
pub fn chat_is_remote(conn: &Connection, chat_id: &str) -> bool {
    let host: Option<String> = conn
        .query_row(
            "SELECT host_device_id FROM chats WHERE id = ?1",
            [chat_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let Some(host) = host.filter(|h| !h.is_empty()) else {
        return false;
    };
    let this: Option<String> = conn
        .query_row(
            "SELECT uid FROM device_self ORDER BY created_at, rowid LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    this.is_some_and(|t| t != host)
}

// ---- The window ----

/// Milliseconds since local midnight.
fn local_tod(now: i64, zone: &dyn Zone) -> i64 {
    (now + i64::from(zone.offset_secs(now)) * 1000).rem_euclid(DAY_MS)
}

/// The first moment after `now` when the local clock reads `tod` (milliseconds after midnight).
fn next_local(now: i64, tod: i64, zone: &dyn Zone) -> i64 {
    let off = i64::from(zone.offset_secs(now)) * 1000;
    let local_now = now + off;
    let mut target = local_now - local_now.rem_euclid(DAY_MS) + tod;
    if target <= local_now {
        target += DAY_MS;
    }
    let mut utc = target - off;
    // The clock may have changed between now and then (daylight saving).
    let off_then = i64::from(zone.offset_secs(utc)) * 1000;
    if off_then != off {
        utc = target - off_then;
    }
    utc
}

/// Where `now` stands against a window, and when that changes.
enum Standing {
    Inside { until: i64 },
    Outside { until: i64 },
}

fn standing(w: &EsWindow, now: i64, zone: &dyn Zone) -> Option<Standing> {
    let from = i64::from(parse_hm(&w.from)?) * MINUTE_MS;
    let to = i64::from(parse_hm(&w.to)?) * MINUTE_MS;
    if from == to {
        return None;
    }
    let tod = local_tod(now, zone);
    let inside = if from < to {
        tod >= from && tod < to
    } else {
        tod >= from || tod < to
    };
    Some(if inside {
        Standing::Inside {
            until: next_local(now, to, zone),
        }
    } else {
        Standing::Outside {
            until: next_local(now, from, zone),
        }
    })
}

/// When "off today" pressed at `now` ends: the next 04:00 local time.
pub fn off_today_until(now: i64, zone: &dyn Zone) -> i64 {
    next_local(now, OFF_TODAY_HOUR * 3_600_000, zone)
}

/// Whether the layer is on for a person (and chat) at `now`, why, and until when that holds.
pub fn effective(
    conn: &Connection,
    profile: &str,
    chat_id: Option<&str>,
    now: i64,
    zone: &dyn Zone,
) -> EsActive {
    let s = load(conn, profile);
    let answer = |active: bool, reason: EsActiveReason, until: Option<i64>| EsActive {
        active,
        reason,
        until,
        phone: s.phone,
    };
    if let Some(chat) = chat_id {
        if chat_is_remote(conn, chat) {
            return answer(false, EsActiveReason::Remote, None);
        }
        match chat_mode(conn, chat) {
            EsChatMode::Off => return answer(false, EsActiveReason::ChatOff, None),
            EsChatMode::On => return answer(true, EsActiveReason::ChatOn, None),
            EsChatMode::Follow => {}
        }
    }
    if !s.enabled {
        return answer(false, EsActiveReason::Disabled, None);
    }
    if !s.every_chat {
        return answer(false, EsActiveReason::NotChosen, None);
    }
    if let Some(until) = s.off_until.filter(|u| *u > now) {
        return answer(false, EsActiveReason::OffToday, Some(until));
    }
    match s.window.as_ref().and_then(|w| standing(w, now, zone)) {
        None => answer(true, EsActiveReason::AllDay, None),
        Some(Standing::Inside { until }) => answer(true, EsActiveReason::Window, Some(until)),
        Some(Standing::Outside { until }) => {
            answer(false, EsActiveReason::OutsideWindow, Some(until))
        }
    }
}

/// Whether the layer was on for this person and chat when a message arrived: the records in force
/// at that moment, not today's. A message that arrived before the first record is not on, so
/// turning the layer on never translates what is already there.
pub fn arrived_active(
    conn: &Connection,
    profile: &str,
    chat_id: &str,
    at: i64,
    zone: &dyn Zone,
) -> bool {
    if chat_is_remote(conn, chat_id) {
        return false;
    }
    match chat_mode_at(conn, chat_id, at) {
        EsChatMode::Off => return false,
        EsChatMode::On => return true,
        EsChatMode::Follow => {}
    }
    let Some(s) = settings_at(conn, profile, at) else {
        return false;
    };
    if !s.enabled || !s.every_chat {
        return false;
    }
    if s.off_until.is_some_and(|u| u > at) {
        return false;
    }
    match s.window.as_ref().and_then(|w| standing(w, at, zone)) {
        None => true,
        Some(Standing::Inside { .. }) => true,
        Some(Standing::Outside { .. }) => false,
    }
}

/// The next moment a person's answer (with no chat named) changes by itself.
pub fn next_boundary(s: &EsSettings, now: i64, zone: &dyn Zone) -> Option<i64> {
    if !s.enabled || !s.every_chat {
        return None;
    }
    let off = s.off_until.filter(|u| *u > now);
    let window = s
        .window
        .as_ref()
        .and_then(|w| standing(w, now, zone))
        .map(|st| match st {
            Standing::Inside { until } | Standing::Outside { until } => until,
        });
    [off, window].into_iter().flatten().min()
}

// ---- The service ----

type Listener = Arc<dyn Fn(&str) + Send + Sync>;
/// What was last told about a person: on or off, why, and until when.
type Published = (bool, EsActiveReason, Option<i64>);

#[derive(Default)]
struct Wake {
    generation: Mutex<u64>,
    cv: Condvar,
}

/// The Spanish layer's shared service.
pub struct Spanish {
    pub learner: Arc<Learner>,
    db: Arc<Database>,
    events: Arc<dyn EventSink>,
    zone: Arc<dyn Zone>,
    listeners: Mutex<Vec<Listener>>,
    wake: Arc<Wake>,
    /// The last answer told about, per person, to notice when it moves.
    published: Mutex<HashMap<String, Published>>,
    /// The rendering part, once it is installed.
    pub(crate) render: OnceLock<Arc<crate::render::Renderer>>,
}

impl Spanish {
    pub fn new(db: Arc<Database>, events: Arc<dyn EventSink>) -> Arc<Self> {
        Self::with_zone(db, events, Arc::new(LocalZone))
    }

    pub fn with_zone(
        db: Arc<Database>,
        events: Arc<dyn EventSink>,
        zone: Arc<dyn Zone>,
    ) -> Arc<Self> {
        Arc::new(Self {
            learner: Arc::new(Learner::new(db.clone())),
            db,
            events,
            zone,
            listeners: Mutex::new(Vec::new()),
            wake: Arc::new(Wake::default()),
            published: Mutex::new(HashMap::new()),
            render: OnceLock::new(),
        })
    }

    pub fn db(&self) -> &Arc<Database> {
        &self.db
    }

    pub fn events(&self) -> &Arc<dyn EventSink> {
        &self.events
    }

    pub fn zone(&self) -> &Arc<dyn Zone> {
        &self.zone
    }

    /// Call `f` with the person's profile id whenever the answer to "is the layer on" for them
    /// moves by itself (a window opening or closing, "off today" ending) or their settings change.
    pub fn on_state_change(&self, f: Arc<dyn Fn(&str) + Send + Sync>) {
        self.listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(f);
    }

    /// Whether the layer is on for a person and chat right now.
    pub fn active(&self, profile: &str, chat_id: Option<&str>, now: i64) -> EsActive {
        self.db
            .snapshot(|tx| {
                Ok::<_, rusqlite::Error>(effective(tx, profile, chat_id, now, &**self.zone()))
            })
            .unwrap_or(EsActive {
                active: false,
                reason: EsActiveReason::Disabled,
                until: None,
                phone: false,
            })
    }

    /// Something a person's answer depends on was saved: tell the interface and the listeners,
    /// and have the timer look again.
    pub fn settings_changed(&self) {
        self.events
            .emit(AppEvent::new("spanish").with("what", "state"));
        self.bump();
        // The listeners hear about the people whose answer moved.
        let _ = self.tick(helm_core::now_ms());
    }

    fn bump(&self) {
        let mut g = self
            .wake
            .generation
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        *g += 1;
        self.wake.cv.notify_all();
    }

    fn notify(&self, profile: &str) {
        let list: Vec<Listener> = self
            .listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        for f in list {
            f(profile);
        }
    }

    /// Look at every person's answer, tell about the ones that moved, and say how long until the
    /// next moment any of them can.
    fn tick(&self, now: i64) -> Duration {
        let rows: Vec<(String, EsSettings, EsActive)> = self
            .db
            .snapshot(|tx| {
                let mut st = tx.prepare("SELECT profile_id FROM es_settings")?;
                let ids = st
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<R<Vec<_>>>()?;
                Ok::<_, rusqlite::Error>(
                    ids.into_iter()
                        .map(|id| {
                            let s = load(tx, &id);
                            let a = effective(tx, &id, None, now, &**self.zone());
                            (id, s, a)
                        })
                        .collect(),
                )
            })
            .unwrap_or_default();
        let mut moved = Vec::new();
        {
            let mut last = self.published.lock().unwrap_or_else(|p| p.into_inner());
            for (id, _, a) in &rows {
                let now_state = (a.active, a.reason, a.until);
                match last.insert(id.clone(), now_state) {
                    Some(was) if was != now_state => moved.push(id.clone()),
                    _ => {}
                }
            }
        }
        for id in &moved {
            self.events
                .emit(AppEvent::new("spanish").with("what", "state"));
            self.notify(id);
        }
        let next = rows
            .iter()
            .filter_map(|(_, s, _)| next_boundary(s, now, &**self.zone()))
            .min();
        match next {
            // A little after the boundary, so the answer has really changed when we look.
            Some(at) => Duration::from_millis((at - now + 250).clamp(1_000, 3_600_000) as u64),
            None => Duration::from_secs(3_600),
        }
    }

    /// The first run with the layer already set: write down what is in force now, so the messages
    /// that arrived before this moment are not translated (turning it on must not translate what
    /// is already there), while the renderings already stored keep showing.
    fn baseline_history(&self, now: i64) {
        let _ = self.db.write(|tx| {
            let mut st = tx.prepare("SELECT profile_id FROM es_settings")?;
            let ids = st
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<R<Vec<_>>>()?;
            for id in &ids {
                let any: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM es_settings_hist WHERE profile_id = ?1)",
                    [id],
                    |r| r.get(0),
                )?;
                if any {
                    continue;
                }
                let s = load(tx, id);
                tx.execute(
                    "INSERT INTO es_settings_hist (profile_id, at, value) VALUES (?1, ?2, ?3)",
                    params![id, now, to_value(&s).to_string()],
                )?;
            }
            let mut st = tx.prepare("SELECT chat_id, mode FROM es_chat")?;
            let chats = st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<R<Vec<_>>>()?;
            for (chat, mode) in &chats {
                let any: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM es_chat_hist WHERE chat_id = ?1)",
                    [chat],
                    |r| r.get(0),
                )?;
                if any {
                    continue;
                }
                tx.execute(
                    "INSERT INTO es_chat_hist (chat_id, at, mode) VALUES (?1, ?2, ?3)",
                    params![chat, now, mode],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        });
    }

    /// Start the work that belongs to running: remove old events and keep one timer that wakes at
    /// the next moment any person's answer changes. Reads one small table; loads no word list.
    pub fn start(self: &Arc<Self>) {
        let now = helm_core::now_ms();
        let _ = self.db.write(|tx| schema::prune_events(tx, now));
        self.baseline_history(now);
        let weak: Weak<Spanish> = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("spanish-timer".into())
            .spawn(move || loop {
                let Some(this) = weak.upgrade() else { return };
                let wake = this.wake.clone();
                let seen = *wake.generation.lock().unwrap_or_else(|p| p.into_inner());
                let wait = this.tick(helm_core::now_ms());
                drop(this);
                let g = wake.generation.lock().unwrap_or_else(|p| p.into_inner());
                let _ = wake
                    .cv
                    .wait_timeout_while(g, wait, |cur| *cur == seen)
                    .unwrap_or_else(|p| p.into_inner());
            });
        if let Err(e) = spawned {
            log::warn!("the Spanish timer did not start: {e}");
        }
    }
}
