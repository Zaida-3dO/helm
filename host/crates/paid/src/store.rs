//! What Helm keeps in its database: the settings, the spend ledger, and the media runs.
//!
//! | Table | What |
//! |---|---|
//! | `paid_settings` | the limit, the chats' switch, the picker's models, the output folder |
//! | `paid_spend` | one row per charge: an answer, a clip, a picture |
//! | `paid_open` | the answers under way, each with the most it can cost |
//! | `paid_runs`, `paid_run_items` | each set of clips and pictures, and where each one has got to |

use crate::keys::Service;
use crate::types::{MediaKind, PaidItem, PaidItemState, PaidRun, PaidRunState, PaidSpend};
use chrono::{Datelike, Local, TimeZone};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde_json::{json, Value};

pub const MAX_LIMIT: f64 = 1000.0;
pub const DEFAULT_LIMIT: f64 = 25.0;
/// The most models the picker's group lists.
pub const MAX_MODELS: usize = 30;
/// Spends older than this are of no month anyone asks about.
const KEEP_SPENDS_DAYS: i64 = 400;
const RECENT: usize = 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub monthly_limit_usd: f64,
    /// Chats may start work on a pay-as-you-go model without asking.
    pub chats_may_use: bool,
    /// OpenRouter's own ids (`<maker>/<model>`), in the picker's order.
    pub models: Vec<String>,
    /// Empty: `Videos\Helm` and `Pictures\Helm`.
    pub output_folder: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            monthly_limit_usd: DEFAULT_LIMIT,
            chats_may_use: false,
            models: crate::openrouter::SHORTLIST
                .iter()
                .map(|m| m.id.to_owned())
                .collect(),
            output_folder: String::new(),
        }
    }
}

impl Settings {
    pub fn to_json(&self) -> Value {
        json!({
            "monthlyLimitUsd": self.monthly_limit_usd,
            "chatsMayUse": self.chats_may_use,
            "models": self.models,
            "outputFolder": self.output_folder,
        })
    }

    /// Read leniently: a missing or odd field is its default.
    fn lenient(v: &Value) -> Self {
        let base = Self::default();
        Self {
            monthly_limit_usd: v["monthlyLimitUsd"]
                .as_f64()
                .filter(|n| (0.0..=MAX_LIMIT).contains(n))
                .unwrap_or(base.monthly_limit_usd),
            chats_may_use: v["chatsMayUse"].as_bool().unwrap_or(false),
            models: v["models"].as_array().map_or(base.models, |list| {
                let mut out: Vec<String> = Vec::new();
                for m in list.iter().filter_map(Value::as_str) {
                    if let Ok(m) = model_name(m) {
                        if !out.contains(&m) && out.len() < MAX_MODELS {
                            out.push(m);
                        }
                    }
                }
                out
            }),
            output_folder: v["outputFolder"].as_str().unwrap_or("").to_owned(),
        }
    }
}

/// OpenRouter's own name of a model, from it or from the id a chat is created with.
pub fn model_name(raw: &str) -> Result<String, String> {
    use helm_chats::local::{paid_split, PAID_PREFIX};
    let raw = raw.trim();
    let full = if raw.starts_with(PAID_PREFIX) {
        raw.to_owned()
    } else {
        format!("{PAID_PREFIX}{raw}")
    };
    let name = paid_split(&full)
        .filter(|n| n.len() <= 200)
        .ok_or_else(|| {
            format!(
                "\"{}\" is not an OpenRouter model id (<maker>/<model>).",
                raw.chars().take(80).collect::<String>()
            )
        })?;
    if !crate::openrouter::offered(name) {
        return Err(format!(
            "{name} cannot be used here: Claude models run on the person's own sign-in, and batch models do not answer a chat."
        ));
    }
    Ok(name.to_owned())
}

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS paid_settings (
             id     INTEGER PRIMARY KEY CHECK (id = 1),
             value  TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS paid_spend (
             id         TEXT PRIMARY KEY,
             at         INTEGER NOT NULL,
             service    TEXT NOT NULL,
             chat_id    TEXT,
             what       TEXT NOT NULL,
             usd        REAL NOT NULL,
             estimated  INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS paid_spend_at ON paid_spend(at);
         CREATE TABLE IF NOT EXISTS paid_open (
             id         TEXT PRIMARY KEY,
             at         INTEGER NOT NULL,
             service    TEXT NOT NULL,
             chat_id    TEXT,
             what       TEXT NOT NULL,
             usd        REAL NOT NULL
         );
         CREATE TABLE IF NOT EXISTS paid_runs (
             id          TEXT PRIMARY KEY,
             chat_id     TEXT NOT NULL,
             title       TEXT NOT NULL,
             request_id  TEXT,
             state       TEXT NOT NULL,
             price       REAL NOT NULL,
             live_price  INTEGER NOT NULL,
             created_at  INTEGER NOT NULL,
             ended_at    INTEGER
         );
         CREATE INDEX IF NOT EXISTS paid_runs_state ON paid_runs(state);
         CREATE TABLE IF NOT EXISTS paid_run_items (
             run_id        TEXT NOT NULL REFERENCES paid_runs(id) ON DELETE CASCADE,
             idx           INTEGER NOT NULL,
             kind          TEXT NOT NULL,
             model         TEXT NOT NULL,
             model_name    TEXT NOT NULL,
             endpoint      TEXT NOT NULL,
             prompt        TEXT NOT NULL,
             seconds       INTEGER,
             resolution    TEXT NOT NULL,
             price         REAL NOT NULL,
             body          TEXT NOT NULL,
             inputs        TEXT NOT NULL,
             state         TEXT NOT NULL,
             status_url    TEXT,
             response_url  TEXT,
             cancel_url    TEXT,
             path          TEXT,
             error         TEXT,
             started_at    INTEGER,
             ended_at      INTEGER,
             PRIMARY KEY (run_id, idx)
         );
         CREATE TRIGGER IF NOT EXISTS paid_runs_go AFTER DELETE ON chats
         BEGIN DELETE FROM paid_runs WHERE chat_id = OLD.id; END;",
    )?;
    tx.execute(
        "DELETE FROM paid_spend WHERE at < ?1",
        [helm_core::now_ms() - KEEP_SPENDS_DAYS * 86_400_000],
    )?;
    Ok(())
}

pub fn load(tx: &Connection) -> Settings {
    let raw: Option<String> = tx
        .query_row("SELECT value FROM paid_settings WHERE id = 1", [], |r| {
            r.get(0)
        })
        .optional()
        .ok()
        .flatten();
    raw.and_then(|s| serde_json::from_str(&s).ok())
        .map_or_else(Settings::default, |v| Settings::lenient(&v))
}

pub fn save(tx: &Transaction<'_>, s: &Settings) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO paid_settings (id, value) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET value = excluded.value",
        [s.to_json().to_string()],
    )?;
    Ok(())
}

// ---- the ledger ---------------------------------------------------------------------------------

/// One charge.
#[derive(Clone, Debug)]
pub struct Spend {
    /// Its own id: a charge booked twice (a run followed again after a restart) counts once.
    pub id: String,
    pub service: Service,
    pub chat_id: Option<String>,
    pub what: String,
    pub usd: f64,
    pub estimated: bool,
}

pub fn book(tx: &Transaction<'_>, s: &Spend, now: i64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO paid_spend (id, at, service, chat_id, what, usd, estimated)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            s.id,
            now,
            s.service.id(),
            s.chat_id,
            s.what,
            s.usd,
            s.estimated
        ],
    )?;
    Ok(())
}

/// Write down a request that is about to be sent, at the most it can cost.
pub fn open(tx: &Transaction<'_>, s: &Spend, now: i64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO paid_open (id, at, service, chat_id, what, usd)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![s.id, now, s.service.id(), s.chat_id, s.what, s.usd],
    )?;
    Ok(())
}

pub fn close(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM paid_open WHERE id = ?1", [id])?;
    Ok(())
}

/// Book every request that was still under way when Helm last stopped. What it did cost is not
/// known, so it counts as the most it could.
pub fn book_open(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "INSERT OR IGNORE INTO paid_spend (id, at, service, chat_id, what, usd, estimated)
             SELECT id, at, service, chat_id, what, usd, 1 FROM paid_open;
         DELETE FROM paid_open;",
    )
}

/// When the calendar month `now` falls in began, by this PC's clock.
pub fn month_start(now: i64) -> i64 {
    let Some(t) = Local.timestamp_millis_opt(now).single() else {
        return 0;
    };
    Local
        .with_ymd_and_hms(t.year(), t.month(), 1, 0, 0, 0)
        .earliest()
        .map_or(0, |m| m.timestamp_millis())
}

pub fn spent_since(tx: &Connection, from: i64) -> rusqlite::Result<f64> {
    tx.query_row(
        "SELECT COALESCE(SUM(usd), 0.0) FROM paid_spend WHERE at >= ?1",
        [from],
        |r| r.get(0),
    )
}

/// The newest spends. A chat's answers are many and small, so those of one chat, model and day are
/// one row; each clip and picture is its own.
pub fn recent(tx: &Connection) -> rusqlite::Result<Vec<PaidSpend>> {
    let mut st = tx.prepare(
        "SELECT MAX(s.at), s.what, SUM(s.usd), MAX(s.estimated), s.chat_id, c.title
         FROM paid_spend s LEFT JOIN chats c ON c.id = s.chat_id
         GROUP BY CASE WHEN s.service = 'openrouter'
                       THEN COALESCE(s.chat_id, '') || ' ' || s.what || ' '
                            || date(s.at / 1000, 'unixepoch', 'localtime')
                       ELSE s.id END
         ORDER BY 1 DESC LIMIT ?1",
    )?;
    let rows = st.query_map([RECENT as i64], |r| {
        Ok(PaidSpend {
            at: r.get(0)?,
            what: r.get(1)?,
            usd: r.get(2)?,
            estimated: r.get(3)?,
            chat_id: r.get(4)?,
            chat_title: r.get::<_, Option<String>>(5)?.filter(|t| !t.is_empty()),
        })
    })?;
    rows.collect()
}

// ---- media runs ---------------------------------------------------------------------------------

/// One file an item sends: where its address goes in the request, and the copy in the run's folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Input {
    pub field: String,
    /// The field is a list and this file is one of it.
    pub list: bool,
    pub file: String,
    pub mime: String,
    /// What the file was called where it came from, for the card.
    pub name: String,
}

/// One clip or picture as it was approved, with what came of it.
#[derive(Clone, Debug)]
pub struct Item {
    pub index: u32,
    pub kind: MediaKind,
    pub model: String,
    pub model_name: String,
    pub endpoint: String,
    pub prompt: String,
    pub seconds: Option<u32>,
    pub resolution: String,
    pub price: f64,
    /// The request, without the addresses of its files.
    pub body: Value,
    pub inputs: Vec<Input>,
    pub state: PaidItemState,
    pub ticket: Option<Ticket>,
    pub path: Option<String>,
    pub error: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

/// The addresses fal gave for a request it accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub status_url: String,
    pub response_url: String,
    pub cancel_url: String,
}

#[derive(Clone, Debug)]
pub struct Run {
    pub id: String,
    pub chat_id: String,
    pub title: String,
    pub request_id: Option<String>,
    /// `waiting`, `making`, `done` or `stopped`; a refused one is read from its card.
    pub state: PaidRunState,
    pub price: f64,
    /// Whether the price was checked against fal's own figures for this key.
    pub live_price: bool,
    pub items: Vec<Item>,
}

fn state_word(s: PaidRunState) -> &'static str {
    match s {
        PaidRunState::Waiting => "waiting",
        PaidRunState::Declined => "declined",
        PaidRunState::Making => "making",
        PaidRunState::Done => "done",
        PaidRunState::Stopped => "stopped",
    }
}

fn parse_state(s: &str) -> PaidRunState {
    match s {
        "waiting" => PaidRunState::Waiting,
        "declined" => PaidRunState::Declined,
        "making" => PaidRunState::Making,
        "stopped" => PaidRunState::Stopped,
        _ => PaidRunState::Done,
    }
}

pub fn insert_run(tx: &Transaction<'_>, run: &Run, now: i64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO paid_runs (id, chat_id, title, state, price, live_price, created_at)
         VALUES (?1, ?2, ?3, 'waiting', ?4, ?5, ?6)",
        params![
            run.id,
            run.chat_id,
            run.title,
            run.price,
            run.live_price,
            now
        ],
    )?;
    for i in &run.items {
        let inputs: Vec<Value> = i
            .inputs
            .iter()
            .map(|f| json!({"field": f.field, "list": f.list, "file": f.file, "mime": f.mime, "name": f.name}))
            .collect();
        tx.execute(
            "INSERT INTO paid_run_items (run_id, idx, kind, model, model_name, endpoint, prompt,
                 seconds, resolution, price, body, inputs, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'waiting')",
            params![
                run.id,
                i.index,
                match i.kind {
                    MediaKind::Video => "video",
                    MediaKind::Image => "image",
                },
                i.model,
                i.model_name,
                i.endpoint,
                i.prompt,
                i.seconds,
                i.resolution,
                i.price,
                i.body.to_string(),
                Value::Array(inputs).to_string(),
            ],
        )?;
    }
    Ok(())
}

pub fn set_request(tx: &Transaction<'_>, run: &str, request: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE paid_runs SET request_id = ?2 WHERE id = ?1",
        [run, request],
    )?;
    Ok(())
}

pub fn run_of_request(tx: &Connection, request: &str) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT id FROM paid_runs WHERE request_id = ?1",
        [request],
        |r| r.get(0),
    )
    .optional()
}

pub fn forget_run(tx: &Transaction<'_>, run: &str) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM paid_runs WHERE id = ?1", [run])?;
    Ok(())
}

fn item_row(r: &Row<'_>) -> rusqlite::Result<Item> {
    let json_at = |i: usize| -> rusqlite::Result<Value> {
        Ok(serde_json::from_str(&r.get::<_, String>(i)?).unwrap_or(Value::Null))
    };
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_owned();
    let ticket = match (
        r.get::<_, Option<String>>(12)?,
        r.get::<_, Option<String>>(13)?,
        r.get::<_, Option<String>>(14)?,
    ) {
        (Some(status_url), Some(response_url), Some(cancel_url)) => Some(Ticket {
            status_url,
            response_url,
            cancel_url,
        }),
        _ => None,
    };
    Ok(Item {
        index: r.get(0)?,
        kind: if r.get::<_, String>(1)? == "image" {
            MediaKind::Image
        } else {
            MediaKind::Video
        },
        model: r.get(2)?,
        model_name: r.get(3)?,
        endpoint: r.get(4)?,
        prompt: r.get(5)?,
        seconds: r.get(6)?,
        resolution: r.get(7)?,
        price: r.get(8)?,
        body: json_at(9)?,
        inputs: json_at(10)?
            .as_array()
            .map(|list| {
                list.iter()
                    .map(|f| Input {
                        field: text(f, "field"),
                        list: f["list"] == true,
                        file: text(f, "file"),
                        mime: text(f, "mime"),
                        name: text(f, "name"),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        state: PaidItemState::parse(&r.get::<_, String>(11)?),
        ticket,
        path: r.get(15)?,
        error: r.get(16)?,
        started_at: r.get(17)?,
        ended_at: r.get(18)?,
    })
}

pub fn run(tx: &Connection, id: &str) -> rusqlite::Result<Option<Run>> {
    let head = tx
        .query_row(
            "SELECT id, chat_id, title, request_id, state, price, live_price
             FROM paid_runs WHERE id = ?1",
            [id],
            |r| {
                Ok(Run {
                    id: r.get(0)?,
                    chat_id: r.get(1)?,
                    title: r.get(2)?,
                    request_id: r.get(3)?,
                    state: parse_state(&r.get::<_, String>(4)?),
                    price: r.get(5)?,
                    live_price: r.get(6)?,
                    items: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut run) = head else {
        return Ok(None);
    };
    let mut st = tx.prepare(
        "SELECT idx, kind, model, model_name, endpoint, prompt, seconds, resolution, price, body,
                inputs, state, status_url, response_url, cancel_url, path, error, started_at,
                ended_at
         FROM paid_run_items WHERE run_id = ?1 ORDER BY idx",
    )?;
    run.items = st
        .query_map([id], item_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(run))
}

/// The runs that had not ended, for the start-up pass.
pub fn open_runs(tx: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut st = tx.prepare("SELECT id FROM paid_runs WHERE state IN ('waiting', 'making')")?;
    let rows = st.query_map([], |r| r.get(0))?;
    rows.collect()
}

/// Move a run from one state to another, if it is still in the first. The one answer `true` is
/// what lets a run start: an approval can never start it twice.
pub fn move_run(
    tx: &Transaction<'_>,
    id: &str,
    from: PaidRunState,
    to: PaidRunState,
    now: i64,
) -> rusqlite::Result<bool> {
    let ended = (to != PaidRunState::Making).then_some(now);
    Ok(tx.execute(
        "UPDATE paid_runs SET state = ?3, ended_at = ?4 WHERE id = ?1 AND state = ?2",
        params![id, state_word(from), state_word(to), ended],
    )? == 1)
}

/// An item's next state. An item that has ended stays as it ended. `false` when nothing changed:
/// it has ended, or its chat was deleted and the run with it.
pub fn set_state(
    tx: &Transaction<'_>,
    run: &str,
    index: u32,
    state: PaidItemState,
    error: Option<&str>,
    now: i64,
) -> rusqlite::Result<bool> {
    let changed = tx.execute(
        "UPDATE paid_run_items
         SET state = ?3, error = ?4, started_at = COALESCE(started_at, ?5),
             ended_at = CASE WHEN ?6 THEN ?5 END
         WHERE run_id = ?1 AND idx = ?2 AND state NOT IN ('ready', 'failed', 'stopped')",
        params![run, index, state.as_str(), error, now, state.ended()],
    )?;
    Ok(changed == 1)
}

pub fn set_ticket(tx: &Transaction<'_>, run: &str, index: u32, t: &Ticket) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE paid_run_items SET state = 'queued', status_url = ?3, response_url = ?4,
             cancel_url = ?5
         WHERE run_id = ?1 AND idx = ?2",
        params![run, index, t.status_url, t.response_url, t.cancel_url],
    )?;
    Ok(())
}

pub fn set_path(
    tx: &Transaction<'_>,
    run: &str,
    index: u32,
    path: &str,
    now: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE paid_run_items SET path = ?3 WHERE run_id = ?1 AND idx = ?2",
        params![run, index, path],
    )?;
    set_state(tx, run, index, PaidItemState::Ready, None, now).map(|_| ())
}

impl Run {
    pub fn view(&self) -> PaidRun {
        PaidRun {
            run_id: self.id.clone(),
            title: self.title.clone(),
            state: self.state,
            price_usd: self.price,
            items: self
                .items
                .iter()
                .map(|i| PaidItem {
                    index: i.index,
                    kind: i.kind,
                    model_name: i.model_name.clone(),
                    prompt: i.prompt.clone(),
                    seconds: i.seconds,
                    resolution: i.resolution.clone(),
                    price_usd: i.price,
                    state: i.state,
                    path: i.path.clone(),
                    error: i.error.clone(),
                    started_at: i.started_at,
                    ended_at: i.ended_at,
                })
                .collect(),
        }
    }
}
