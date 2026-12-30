//! Alerts from other programs on the home network, on their way to a person's phone.
//!
//! A program that notices something (a leak sensor, a list of reminders, a photo server with
//! pictures to show) posts it to `POST /alert`, and the bot tells the person. The bot then knows
//! what it said, so the person can answer "done" and be understood.
//!
//! **Five levels**, by how much they may disturb:
//!
//! | level | how it arrives |
//! |---|---|
//! | `wake` | a new message that buzzes, with a button to say someone is on it; repeated every five minutes, three times at most, until someone taps the button or the person writes |
//! | `today` | a new message that buzzes |
//! | `soon` | Helm puts it on its own list of open things; with no Helm to take it, a silent message |
//! | `note` | Helm keeps it for its next digest; with no Helm to take it, a silent message |
//! | `message` | the person's own Telegram gate decides whether it goes now, later or never, and may reword it; with no Helm to take it, a silent message |
//!
//! A `message` with no `to` is for the person whose token posted it. One for anybody else has to
//! say in `asked` who asked for it and in what words, which goes with it to the gate.
//!
//! A fifth word, `over`, says that what an alert with the same topic was about has stopped: Helm
//! takes its line off the list. It is never a message, and is offered until a PC takes it.
//!
//! **Said once.** The sender names each alert, and the name is stored before anything is sent:
//! the same name again only answers what became of the first. `DELETE /alert/<id>` says what became
//! of an alert, and one that did not go is taken back with it. One a PC has been offered stays with
//! the hub, which sends it itself if no PC takes it. A sender that got no answer asks that first and
//! sends the text another way only when the hub says it did not go. One case stays open: the
//! Bot API took it and its answer was lost. That is told as `unknown`, and the sender decides.
//!
//! **Still true.** An alert about something already told names the earlier one in `onto`. While
//! that message is the newest in the chat it is edited where it stands, in silence; otherwise a
//! short reply goes under it. The whole text is never sent again.
//!
//! What was sent goes down the line with the person's next message (`alerts` on the `telegram`
//! frame), so Helm knows what "done" is about even when the PC was off.

use crate::auth::{Client, Scope};
use crate::relay::{Channel, Line};
use crate::server::{client_of, refused, unauthorized, AppState};
use crate::telegram::{now_ms, ApiError, Bridge, Handled, Outgoing, Telegram, MAX_TEXT};
use crate::tgapi::did_nothing;
use crate::tgformat::render;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post};
use axum::{Json, Router};
use base64::Engine as _;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a sender waits at most for an alert to go. The send itself carries on after that, and
/// a later question about the alert gets its outcome.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(8);
/// How long Helm has to take a `soon` or `note` alert before the bot sends it itself.
pub const TAKE_WITHIN_MS: i64 = 60_000;
/// The gap between the repeats of a `wake` alert nobody has answered, and how many there are.
pub const WAKE_EVERY_MS: i64 = 5 * 60_000;
pub const WAKE_REPEATS: i64 = 3;
/// A silent message that could not go is tried this often, this many times.
const RETRY_EVERY_MS: i64 = 60_000;
const RETRIES: i64 = 30;
/// An `over` is offered to a PC this often for a week.
const OVER_TRIES: i64 = 7 * 24 * 60;
/// What a person was told goes with their next message for this long, and this many at most.
const TOLD_FOR_MS: i64 = 48 * 3_600_000;
const TOLD_MAX: i64 = 10;
/// Alerts are forgotten after this long.
const KEEP_MS: i64 = 30 * 24 * 3_600_000;
/// The largest alert: a picture of 20 MB in base64, and its text.
const MAX_BODY: usize = 28 * 1024 * 1024;
/// The largest picture the Bot API shows as a photo; a larger one goes as a file.
const MAX_PHOTO: usize = 10 * 1024 * 1024;
const MAX_ID: usize = 120;
const MAX_TOPIC: usize = 200;
/// `asked` is one short sentence.
const MAX_ASKED: usize = 300;

/// The button under a `wake` alert, and what its message and the tapper are told.
pub const ON_IT: &str = "I'm on it";
const TAP_THANKS: &str = "Thanks. No more repeats.";
const TAP_OVER: &str = "This alert is over.";
const UNANSWERED: &str = "Nobody has answered this yet.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Wake,
    Today,
    Soon,
    Note,
    Message,
    Over,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        Some(match s {
            "wake" => Level::Wake,
            "today" => Level::Today,
            "soon" => Level::Soon,
            "note" => Level::Note,
            "message" => Level::Message,
            "over" => Level::Over,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Level::Wake => "wake",
            Level::Today => "today",
            Level::Soon => "soon",
            Level::Note => "note",
            Level::Message => "message",
            Level::Over => "over",
        }
    }

    pub fn buzzes(self) -> bool {
        matches!(self, Level::Wake | Level::Today)
    }

    /// The text with the level's marks: an alert that buzzes starts with a warning sign and a
    /// bold first line, unless the sender put them there.
    pub fn dress(self, text: &str) -> String {
        let text = text.trim();
        if !self.buzzes() {
            return text.to_owned();
        }
        let bare = text.trim_start_matches(['⚠', '🚨', '\u{fe0f}', ' ']);
        let (first, rest) = bare.split_once('\n').unwrap_or((bare, ""));
        let first = if first.contains("<b>") {
            first.to_owned()
        } else {
            format!("<b>{first}</b>")
        };
        let mark = if self == Level::Wake {
            "🚨"
        } else {
            "⚠️"
        };
        let gap = if rest.is_empty() { "" } else { "\n" };
        format!("{mark} {first}{gap}{rest}")
    }
}

/// Where an alert stands, for one person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// On its way to the Bot API.
    Sending,
    Sent,
    /// Offered to Helm, which has not said it has it.
    Offered,
    /// Helm has it on its list or in its digest.
    Taken,
    /// It did not go, for certain.
    Failed,
    /// It may have gone.
    Unknown,
    /// Taken back before it went.
    Withdrawn,
}

const STANDINGS: [(Standing, &str); 7] = [
    (Standing::Sending, "sending"),
    (Standing::Sent, "sent"),
    (Standing::Offered, "offered"),
    (Standing::Taken, "taken"),
    (Standing::Failed, "failed"),
    (Standing::Unknown, "unknown"),
    (Standing::Withdrawn, "withdrawn"),
];

impl Standing {
    fn label(self) -> &'static str {
        STANDINGS
            .iter()
            .find(|(s, _)| *s == self)
            .map_or("unknown", |(_, l)| l)
    }

    fn parse(s: &str) -> Standing {
        STANDINGS
            .iter()
            .find(|(_, l)| *l == s)
            .map_or(Standing::Unknown, |(s, _)| *s)
    }

    /// What the sender is told. Whether Helm has taken it yet is the hub's own business: the hub
    /// sees to it either way.
    fn told(self) -> &'static str {
        match self {
            Standing::Offered | Standing::Taken => "kept",
            Standing::Sending => "unknown",
            s => s.label(),
        }
    }
}

/// One alert for one person, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub key: i64,
    pub client: i64,
    pub id: String,
    pub person: i64,
    pub level: Level,
    pub text: String,
    pub topic: Option<String>,
    pub standing: Standing,
    pub chat: Option<i64>,
    pub message: Option<i64>,
    pub at: i64,
    /// Repeats of a `wake` alert, or tries of a silent message.
    pub tries: i64,
    /// The name of the picture that went with it.
    pub picture: Option<String>,
    /// Somebody tapped that they are on it.
    pub over: bool,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS alerts (
    key      INTEGER PRIMARY KEY,
    client   INTEGER NOT NULL,
    id       TEXT NOT NULL,
    person   INTEGER NOT NULL,
    level    TEXT NOT NULL,
    text     TEXT NOT NULL,
    topic    TEXT,
    picture  TEXT,
    standing TEXT NOT NULL,
    chat     INTEGER,
    message  INTEGER,
    at       INTEGER NOT NULL,
    tries    INTEGER NOT NULL DEFAULT 0,
    due      INTEGER,
    told     INTEGER NOT NULL DEFAULT 0,
    over     INTEGER NOT NULL DEFAULT 0,
    UNIQUE (client, id, person)
);
CREATE INDEX IF NOT EXISTS alerts_due ON alerts (due) WHERE due IS NOT NULL;
CREATE INDEX IF NOT EXISTS alerts_told ON alerts (person, told, at);
CREATE TABLE IF NOT EXISTS alert_repeats (alert INTEGER NOT NULL, message INTEGER NOT NULL);
";

const COLUMNS: &str =
    "key, client, id, person, level, text, topic, standing, chat, message, at, tries, picture, over";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        key: r.get(0)?,
        client: r.get(1)?,
        id: r.get(2)?,
        person: r.get(3)?,
        level: Level::parse(&r.get::<_, String>(4)?).unwrap_or(Level::Today),
        text: r.get(5)?,
        topic: r.get(6)?,
        standing: Standing::parse(&r.get::<_, String>(7)?),
        chat: r.get(8)?,
        message: r.get(9)?,
        at: r.get(10)?,
        tries: r.get(11)?,
        picture: r.get(12)?,
        over: r.get(13)?,
    })
}

/// The person number of a name taken back before it was ever posted.
const NOBODY: i64 = 0;

/// The alerts, in the hub's database.
pub struct AlertStore {
    conn: Mutex<Connection>,
}

type Stored<T> = rusqlite::Result<T>;

impl AlertStore {
    pub fn open(path: &Path) -> Stored<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Stored<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Stored<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.execute_batch(SCHEMA)?;
        // A send the last run did not see the end of may have gone.
        conn.execute(
            "UPDATE alerts SET standing = 'unknown', due = NULL WHERE standing = 'sending'",
            [],
        )?;
        // One Helm had not taken yet is looked at again.
        conn.execute(
            "UPDATE alerts SET due = at WHERE standing = 'offered' AND due IS NULL",
            [],
        )?;
        Ok(AlertStore {
            conn: Mutex::new(conn),
        })
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn select(&self, tail: &str, values: impl rusqlite::Params) -> Stored<Vec<Row>> {
        let db = self.db();
        let mut q = db.prepare(&format!("SELECT {COLUMNS} FROM alerts {tail}"))?;
        let rows = q.query_map(values, row)?.collect();
        rows
    }

    /// Store an alert before anything is done with it. `Err` with the row already there when its
    /// name was used before (or taken back before it was posted).
    fn begin(&self, client: i64, person: i64, ask: &Ask, at: i64) -> Stored<Result<Row, Row>> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let held = tx
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM alerts
                     WHERE client = ?1 AND id = ?2 AND person IN (?3, {NOBODY})"
                ),
                params![client, ask.id, person],
                row,
            )
            .optional()?;
        if let Some(held) = held {
            return Ok(Err(held));
        }
        tx.execute(
            "INSERT INTO alerts (client, id, person, level, text, topic, standing, at, picture)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'sending', ?7, ?8)",
            params![
                client,
                ask.id,
                person,
                ask.level.label(),
                ask.text,
                ask.topic,
                at,
                ask.picture.as_ref().map(|p| &p.name)
            ],
        )?;
        let new = tx.query_row(
            &format!("SELECT {COLUMNS} FROM alerts WHERE key = ?1"),
            [tx.last_insert_rowid()],
            row,
        )?;
        tx.commit()?;
        Ok(Ok(new))
    }

    fn named(&self, client: i64, id: &str) -> Stored<Vec<Row>> {
        self.select(
            "WHERE client = ?1 AND id = ?2 ORDER BY person",
            params![client, id],
        )
    }

    fn by_key(&self, key: i64) -> Stored<Option<Row>> {
        Ok(self.select("WHERE key = ?1", [key])?.pop())
    }

    /// Move an alert on, unless it no longer stands where the caller last saw it. `due` is when
    /// the clock should look at it again.
    fn step(&self, key: i64, from: Standing, to: Standing, due: Option<i64>) -> Stored<bool> {
        let n = self.db().execute(
            "UPDATE alerts SET standing = ?3, due = ?4 WHERE key = ?1 AND standing = ?2",
            params![key, from.label(), to.label(), due],
        )?;
        Ok(n == 1)
    }

    fn went(&self, key: i64, chat: i64, message: i64, due: Option<i64>) -> Stored<()> {
        self.db().execute(
            "UPDATE alerts SET standing = 'sent', chat = ?2, message = ?3, due = ?4 WHERE key = ?1",
            params![key, chat, message, due],
        )?;
        Ok(())
    }

    /// Take back an alert that did not go, and keep its name from being used later. One a PC was
    /// offered may be on its list already, so it stays.
    fn withdraw(&self, client: i64, id: &str, at: i64) -> Stored<()> {
        let db = self.db();
        db.execute(
            "UPDATE alerts SET standing = 'withdrawn', due = NULL
             WHERE client = ?1 AND id = ?2 AND standing = 'failed'",
            params![client, id],
        )?;
        db.execute(
            "INSERT INTO alerts (client, id, person, level, text, standing, at)
             SELECT ?1, ?2, ?3, 'note', '', 'withdrawn', ?4
             WHERE NOT EXISTS (SELECT 1 FROM alerts WHERE client = ?1 AND id = ?2)",
            params![client, id, NOBODY, at],
        )?;
        Ok(())
    }

    /// The alerts whose time has come, each counted as one more try before anything is sent, so
    /// a hub that stops halfway never sends a repeat too many.
    fn due(&self, now: i64) -> Stored<Vec<Row>> {
        let due = self.select("WHERE due <= ?1 ORDER BY due LIMIT 20", [now])?;
        for r in &due {
            let next = match (r.level, r.standing) {
                (Level::Wake, Standing::Sent) if r.tries + 1 < WAKE_REPEATS => {
                    Some(now + WAKE_EVERY_MS)
                }
                (Level::Over, Standing::Offered) if r.tries + 1 < OVER_TRIES => {
                    Some(now + RETRY_EVERY_MS)
                }
                _ => None,
            };
            self.db().execute(
                "UPDATE alerts SET tries = tries + 1, due = ?2 WHERE key = ?1",
                params![r.key, next],
            )?;
        }
        Ok(due)
    }

    /// The person wrote, so they have seen their phone: nothing repeats for them.
    fn wrote(&self, person: i64) -> Stored<()> {
        self.db().execute(
            "UPDATE alerts SET due = NULL
             WHERE person = ?1 AND level = 'wake' AND standing = 'sent'",
            [person],
        )?;
        Ok(())
    }

    /// Somebody is on it, so nothing repeats for anyone who got the alert of row `key`. Every
    /// message of it, or none when it was already over.
    fn answered(&self, key: i64) -> Stored<Vec<Row>> {
        const SAME: &str = "level = 'wake' AND standing = 'sent' AND over = 0 AND
             (client, id) = (SELECT client, id FROM alerts WHERE key = ?1)";
        let all = self.select(&format!("WHERE {SAME} ORDER BY key"), [key])?;
        self.db().execute(
            &format!("UPDATE alerts SET due = NULL, over = 1 WHERE {SAME}"),
            [key],
        )?;
        Ok(all)
    }

    /// A repeat went as `message`: its button has to be taken off with the first one's.
    fn repeated(&self, key: i64, message: i64) -> Stored<()> {
        self.db().execute(
            "INSERT INTO alert_repeats (alert, message) VALUES (?1, ?2)",
            [key, message],
        )?;
        Ok(())
    }

    fn repeats(&self, key: i64) -> Stored<Vec<i64>> {
        let db = self.db();
        let mut q = db.prepare("SELECT message FROM alert_repeats WHERE alert = ?1")?;
        let messages = q.query_map([key], |r| r.get(0))?.collect();
        messages
    }

    /// A `wake` alert that goes out as one for `today`.
    fn lower(&self, key: i64) -> Stored<()> {
        self.db()
            .execute("UPDATE alerts SET level = 'today' WHERE key = ?1", [key])?;
        Ok(())
    }

    /// What `person` was told since they last wrote, oldest first. Pictures have their own count,
    /// so a run of them never pushes a reminder out.
    pub fn untold(&self, person: i64, now: i64) -> Stored<Vec<Row>> {
        let mut rows = Vec::new();
        for pictures in [false, true] {
            rows.extend(self.select(
                "WHERE person = ?1 AND told = 0 AND standing IN ('sent', 'unknown') AND at >= ?2
                   AND (picture IS NOT NULL) = ?4
                 ORDER BY at DESC, key DESC LIMIT ?3",
                params![person, now - TOLD_FOR_MS, TOLD_MAX, pictures],
            )?);
        }
        rows.sort_by_key(|r| (r.at, r.key));
        Ok(rows)
    }

    /// Helm has these with a message of the person's: they do not go again, and neither does an
    /// older one of the same kind that the count left out.
    pub fn told(&self, keys: &[i64]) -> Stored<()> {
        let db = self.db();
        for k in keys {
            db.execute(
                "UPDATE alerts SET told = 1
                 WHERE told = 0 AND standing IN ('sent', 'unknown') AND key <= ?1
                   AND (person, picture IS NULL) =
                       (SELECT person, picture IS NULL FROM alerts WHERE key = ?1)",
                [k],
            )?;
        }
        Ok(())
    }

    fn sweep(&self, now: i64) -> Stored<()> {
        let db = self.db();
        db.execute("DELETE FROM alerts WHERE at < ?1", [now - KEEP_MS])?;
        db.execute(
            "DELETE FROM alert_repeats WHERE alert NOT IN (SELECT key FROM alerts)",
            [],
        )?;
        Ok(())
    }
}

impl Row {
    /// What Helm is told of an alert the person has seen.
    pub fn said(&self) -> Value {
        json!({ "text": self.text, "level": self.level.label(), "topic": self.topic,
                "picture": self.picture, "sentAt": self.at })
    }

    /// The first line, bare, for a repeat.
    fn headline(&self) -> String {
        let plain = render(self.level.dress(&self.text).lines().next().unwrap_or("")).plain;
        plain
            .trim_start_matches(['⚠', '🚨', '\u{fe0f}', ' '])
            .to_owned()
    }
}

/// A picture that goes with an alert.
#[derive(Debug, Clone)]
pub struct Picture {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

impl Picture {
    /// Shown as a photo where Telegram can, else sent as a file.
    pub fn method(&self) -> &'static str {
        let shown = matches!(
            self.mime.as_str(),
            "image/jpeg" | "image/png" | "image/webp"
        );
        if shown && self.bytes.len() <= MAX_PHOTO {
            "sendPhoto"
        } else {
            "sendDocument"
        }
    }
}

/// One `POST /alert`.
#[derive(Debug, Clone)]
pub struct Ask {
    pub id: String,
    /// A person's name, or `everyone`. Empty only for a `message` to the token's own person.
    pub to: String,
    pub level: Level,
    pub text: String,
    /// The earlier alert this one is about, and the short text for a reply under it.
    pub onto: Option<String>,
    pub again: Option<String>,
    /// Buzz whatever the level.
    pub buzz: bool,
    /// What the alert is about, for Helm: a reminder's title, a sensor's name.
    pub topic: Option<String>,
    /// The number of the bot the sender means. Another bot's hub refuses, so that two programs
    /// that may both speak to a person never do so in two chats.
    pub bot: Option<String>,
    pub picture: Option<Picture>,
    /// Who asked for a `message` and in what words.
    pub asked: Option<String>,
    /// The name of the client that posted it, for the gate that reads a `message`.
    pub from: String,
}

impl Ask {
    pub fn parse(v: &Value) -> Result<Ask, String> {
        let text = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let id = text("id").ok_or("id is missing: name the alert, so it is never sent twice")?;
        if id.chars().count() > MAX_ID {
            return Err(format!("id is longer than {MAX_ID} characters"));
        }
        let level = text("level").unwrap_or_default();
        let level =
            Level::parse(&level).ok_or("level must be wake, today, soon, note, message or over")?;
        let picture = match v.get("picture") {
            None | Some(Value::Null) => None,
            Some(p) => {
                let part = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or_default();
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(part("data"))
                    .ok()
                    .filter(|b| !b.is_empty())
                    .ok_or("the picture did not arrive whole")?;
                let name = part("name").rsplit(['/', '\\']).next().unwrap_or_default();
                Some(Picture {
                    name: if name.is_empty() { "picture" } else { name }.to_owned(),
                    mime: part("mediaType").to_owned(),
                    bytes,
                })
            }
        };
        let said = text("text").unwrap_or_default();
        if level == Level::Over {
            if text("topic").is_none() {
                return Err("topic is missing: say what is over".into());
            }
        } else if said.is_empty() && picture.is_none() {
            return Err("text is missing".into());
        }
        if said.chars().count() > MAX_TEXT - 100 {
            return Err(format!("text is longer than {} characters", MAX_TEXT - 100));
        }
        let buzz = v.get("buzz").and_then(Value::as_bool).unwrap_or(false);
        let gated = level == Level::Message;
        // Either would have to go straight from the hub, past the gate.
        if gated && (buzz || picture.is_some()) {
            return Err("a message goes through the person's gate: no buzz and no picture".into());
        }
        let asked = text("asked").filter(|_| gated);
        if asked
            .as_ref()
            .is_some_and(|a| a.chars().count() > MAX_ASKED)
        {
            return Err(format!("asked is longer than {MAX_ASKED} characters"));
        }
        let to = match text("to") {
            Some(to) => to,
            None if gated => String::new(),
            None => return Err("to is missing: a person's name, or everyone".into()),
        };
        Ok(Ask {
            id,
            to,
            level,
            text: said,
            onto: text("onto"),
            again: text("again"),
            buzz,
            topic: text("topic").map(|t| t.chars().take(MAX_TOPIC).collect()),
            bot: match v.get("bot") {
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => text("bot"),
            },
            picture,
            asked,
            from: String::new(),
        })
    }
}

/// Why an alert was not taken at all: the sender says it another way.
pub type Refusal = (StatusCode, String);

fn broken(e: rusqlite::Error) -> Refusal {
    eprintln!("alerts: {e}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "the alerts could not be stored; nothing was sent".into(),
    )
}

fn on_it_button(key: i64) -> Value {
    json!({ "inline_keyboard": [[{ "text": ON_IT, "callback_data": format!("w:{key}") }]] })
}

impl Telegram {
    /// Tell people something. The answer says, for each, what became of it.
    pub async fn alert(self: &Arc<Self>, by: &Client, mut ask: Ask) -> Result<Value, Refusal> {
        let client = by.id;
        ask.from = by.name.clone();
        let conflict = |why: &str| (StatusCode::CONFLICT, why.to_owned());
        let (Some(store), Some(_)) = (self.alerts.clone(), self.lines()) else {
            return Err(conflict("alerts are off on this hub; nothing was sent"));
        };
        if let Some(wanted) = &ask.bot {
            let mine = self.all_bridges().iter().find_map(|(_, b)| b.bot_id());
            if mine.map(|n| n.to_string()).as_ref() != Some(wanted) {
                return Err(conflict(
                    "this hub speaks through another bot; nothing was sent",
                ));
            }
        }
        if ask.to.is_empty() {
            ask.to = by.person.clone();
        }
        let people = self.people_named(&ask.to)?;
        let others = ask.to == "everyone" || people.iter().any(|(p, _)| *p != by.person_id);
        if ask.level == Level::Message && others && ask.asked.is_none() {
            let why = "a message to anyone but the token's own person needs asked: one sentence \
                       saying who asked for it and in what words; nothing was sent";
            return Err((StatusCode::BAD_REQUEST, why.to_owned()));
        }
        let ask = Arc::new(ask);
        let mut going = Vec::new();
        for (person, bridge) in people {
            // A name used before is not sent again: its row says what became of it.
            if let Ok(new) = store
                .begin(client, person, &ask, now_ms())
                .map_err(broken)?
            {
                let (me, ask) = (self.clone(), ask.clone());
                going.push(tokio::spawn(async move {
                    me.carry(&bridge, new, &ask).await;
                }));
            }
        }
        let until = Instant::now() + ANSWER_WITHIN;
        for one in going {
            let _ = tokio::time::timeout_at(until.into(), one).await;
        }
        self.alert_standing(client, &ask.id)
    }

    /// Take an alert back, or say what became of it. Its name cannot be used after this.
    pub async fn withdraw_alert(&self, client: i64, id: &str) -> Result<Value, Refusal> {
        let Some(store) = self.alerts.clone() else {
            return Err((StatusCode::CONFLICT, "alerts are off on this hub".into()));
        };
        let until = Instant::now() + ANSWER_WITHIN;
        while store
            .named(client, id)
            .map_err(broken)?
            .iter()
            .any(|r| r.standing == Standing::Sending)
            && Instant::now() < until
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        store.withdraw(client, id, now_ms()).map_err(broken)?;
        self.alert_standing(client, id)
    }

    /// The people an alert is for who have a phone to send it to. Somebody who has unlinked
    /// theirs is not one of them.
    fn people_named(&self, to: &str) -> Result<Vec<(i64, Arc<Bridge>)>, Refusal> {
        if to == "everyone" {
            let mut all = self.all_bridges();
            all.retain(|(_, b)| b.reply_chat().is_some());
            return if all.is_empty() {
                Err((
                    StatusCode::CONFLICT,
                    "nobody has a linked Telegram account; nothing was sent".into(),
                ))
            } else {
                Ok(all)
            };
        }
        let person = self
            .registry_lock()
            .and_then(|r| r.person_by_name(to).ok().flatten())
            .ok_or_else(|| {
                let why = format!("the hub knows nobody called {to:?}; nothing was sent");
                (StatusCode::NOT_FOUND, why)
            })?;
        let linked = self.bridge_for_person(person.id);
        let bridge = linked.filter(|b| b.reply_chat().is_some()).ok_or_else(|| {
            let why = format!(
                "{} has no linked Telegram account; nothing was sent",
                person.name
            );
            (StatusCode::CONFLICT, why)
        })?;
        Ok(vec![(person.id, bridge)])
    }

    fn person_name(&self, person: i64) -> Option<String> {
        let found = self.registry_lock()?.person_by_id(person).ok()??;
        Some(found.name)
    }

    fn alert_standing(&self, client: i64, id: &str) -> Result<Value, Refusal> {
        let rows = match &self.alerts {
            Some(store) => store.named(client, id).map_err(broken)?,
            None => vec![],
        };
        // The one that needs the sender most speaks for all.
        const ORDER: [&str; 5] = ["failed", "unknown", "withdrawn", "kept", "sent"];
        let state = ORDER
            .iter()
            .find(|s| rows.iter().any(|r| r.standing.told() == **s));
        let people: Vec<Value> = rows
            .iter()
            .filter(|r| r.person != NOBODY)
            .map(|r| {
                json!({ "person": self.person_name(r.person), "state": r.standing.told(),
                        "messageId": r.message })
            })
            .collect();
        Ok(json!({ "id": id, "state": state, "people": people }))
    }

    /// See one new alert on its way: to Helm when it can wait and a PC takes it, else to the phone.
    async fn carry(&self, bridge: &Bridge, row: Row, ask: &Ask) {
        let Some(store) = &self.alerts else { return };
        let earlier = ask.onto.as_deref().and_then(|onto| {
            let rows = store.named(row.client, onto).ok()?;
            rows.into_iter().find(|r| r.person == row.person)
        });
        let mut row = row;
        // Somebody has been on this one already: said once more, it wakes nobody again.
        if row.level == Level::Wake && earlier.as_ref().is_some_and(|e| e.over) {
            row.level = Level::Today;
            let _ = store.lower(row.key);
        }
        if row.level == Level::Over {
            let due = Some(now_ms() + RETRY_EVERY_MS);
            if store
                .step(row.key, Standing::Sending, Standing::Offered, due)
                .unwrap_or(false)
            {
                self.to_helm(&row, None, false, None);
            }
            return;
        }
        if !row.level.buzzes() && !ask.buzz && ask.picture.is_none() {
            // Stored before it is offered, so an answer that comes at once finds it.
            let due = Some(now_ms() + TAKE_WITHIN_MS);
            let moved = store.step(row.key, Standing::Sending, Standing::Offered, due);
            if moved.unwrap_or(false) && self.to_helm(&row, earlier.as_ref(), false, Some(ask)) {
                return;
            }
            let _ = store.step(row.key, Standing::Offered, Standing::Sending, None);
        }
        let silent = !row.level.buzzes() && !ask.buzz;
        let text = row.level.dress(&row.text);
        let button = (row.level == Level::Wake).then(|| on_it_button(row.key));
        let told = earlier
            .as_ref()
            .filter(|e| e.standing == Standing::Sent)
            .and_then(|e| e.chat.zip(e.message));
        let sent = match told {
            Some((chat, message)) if ask.picture.is_none() => {
                if !ask.buzz
                    && bridge.is_newest(message)
                    && bridge.edit_alert(chat, message, &text).await.is_ok()
                {
                    Ok((chat, message))
                } else {
                    let again = ask.again.clone().unwrap_or_else(|| row.headline());
                    let again = row.level.dress(&again);
                    bridge
                        .send_alert(Outgoing {
                            text: &again,
                            silent,
                            reply_to: Some(message),
                            button,
                            picture: None,
                        })
                        .await
                }
            }
            _ => {
                bridge
                    .send_alert(Outgoing {
                        text: &text,
                        silent,
                        reply_to: told.map(|(_, m)| m),
                        button,
                        picture: ask.picture.as_ref(),
                    })
                    .await
            }
        };
        self.landed(&row, sent, None);
    }

    /// Write down how a send ended. `again` is when to try a failed one once more.
    fn landed(&self, row: &Row, sent: Result<(i64, i64), ApiError>, again: Option<i64>) {
        let Some(store) = &self.alerts else { return };
        let stored = match &sent {
            Ok((chat, message)) => {
                let wakes = row.level == Level::Wake;
                let due = wakes.then(|| now_ms() + WAKE_EVERY_MS);
                store.went(row.key, *chat, *message, due)
            }
            Err(e) => {
                eprintln!("alerts: {} did not go: {}", row.id, e.description);
                let to = match again {
                    _ if !did_nothing(e) => Standing::Unknown,
                    Some(_) => Standing::Offered,
                    None => Standing::Failed,
                };
                let due = again.filter(|_| to == Standing::Offered);
                store.step(row.key, Standing::Sending, to, due).map(|_| ())
            }
        };
        if let Err(e) = stored {
            eprintln!("alerts: {e}");
        }
        if sent.is_ok() {
            if let Ok(Some(row)) = store.by_key(row.key) {
                self.to_helm(&row, None, true, None);
            }
        }
    }

    /// Hand an alert to the PC that takes this person's Telegram, when it understands them.
    /// `ask` comes with one that PC is asked to keep, for what only the post says.
    fn to_helm(&self, row: &Row, onto: Option<&Row>, sent: bool, ask: Option<&Ask>) -> bool {
        let gated = ask.filter(|_| row.level == Level::Message);
        let line: Option<Arc<Line>> = self
            .lines()
            .and_then(|l| l.route_for(row.person, Channel::Telegram))
            .filter(|l| l.takes_alerts());
        line.is_some_and(|l| {
            l.send(&json!({
                "type": "telegram_alert", "id": row.key.to_string(),
                "personId": row.person.to_string(), "level": row.level.label(),
                "text": row.text, "topic": row.topic, "picture": row.picture,
                "onto": onto.map(|o| o.key.to_string()),
                "sentAt": row.at, "sent": sent, "messageId": row.message,
                "from": gated.map(|a| &a.from), "asked": gated.and_then(|a| a.asked.as_ref()),
            }))
        })
    }

    /// Helm keeps alert `id`.
    pub(crate) fn alert_taken(&self, person: i64, id: &str) {
        let (Some(store), Ok(key)) = (&self.alerts, id.parse::<i64>()) else {
            return;
        };
        if store
            .by_key(key)
            .is_ok_and(|r| r.is_some_and(|r| r.person == person))
        {
            let _ = store.step(key, Standing::Offered, Standing::Taken, None);
        }
    }

    /// What an update means for the alerts: a tap on "I'm on it" is dealt with here, and a
    /// message only stops the repeats before it goes on its way.
    pub(crate) async fn on_alert_update(&self, by: &Bridge, update: &Value) -> Option<Handled> {
        let (store, person) = (self.alerts.as_ref()?, by.person_id()?);
        let private = |at: &str| update.pointer(at).and_then(Value::as_str) == Some("private");
        if private("/message/chat/type") {
            let _ = store.wrote(person);
            return None;
        }
        let tap = update
            .get("callback_query")
            .filter(|_| private("/callback_query/message/chat/type"))?;
        let key: i64 = tap
            .get("data")?
            .as_str()?
            .strip_prefix("w:")?
            .parse()
            .ok()?;
        let messages = store.answered(key).unwrap_or_default();
        if let Some(query) = tap.get("id").and_then(Value::as_str) {
            let said = if messages.is_empty() {
                TAP_OVER
            } else {
                TAP_THANKS
            };
            by.answer_query(query, Some(said)).await;
        }
        let name = self.person_name(person).unwrap_or("Someone".into());
        for m in messages {
            let Some((bridge, chat)) = self.bridge_for_person(m.person).zip(m.chat) else {
                continue;
            };
            let closed = |said: &str| format!("{}\n\n→ {name} is on it", m.level.dress(said));
            let mut shown: Vec<(i64, String)> = m
                .message
                .map(|n| (n, closed(&m.text)))
                .into_iter()
                .collect();
            let repeats = store.repeats(m.key).unwrap_or_default();
            shown.extend(repeats.into_iter().map(|n| (n, closed(&m.headline()))));
            for (message, text) in shown {
                // An edit without a keyboard takes the button away.
                if let Err(e) = bridge.edit_alert(chat, message, &text).await {
                    eprintln!("alerts: closing one failed: {}", e.description);
                }
            }
        }
        Some(Handled::Button)
    }

    /// Repeat what nobody answered, and send what no Helm took.
    pub async fn tick_alerts(&self, now: i64) {
        let Some(store) = &self.alerts else { return };
        for row in store.due(now).unwrap_or_default() {
            let Some(bridge) = self.bridge_for_person(row.person) else {
                continue;
            };
            match row.standing {
                Standing::Sent => {
                    let text = Level::Wake.dress(&format!("{}\n{UNANSWERED}", row.headline()));
                    let out = Outgoing {
                        text: &text,
                        silent: false,
                        reply_to: row.message,
                        button: Some(on_it_button(row.key)),
                        picture: None,
                    };
                    match bridge.send_alert(out).await {
                        Ok((_, message)) => {
                            if let Err(e) = store.repeated(row.key, message) {
                                eprintln!("alerts: {e}");
                            }
                        }
                        Err(e) => eprintln!("alerts: a repeat did not go: {}", e.description),
                    }
                }
                Standing::Offered if row.level == Level::Over => {
                    self.to_helm(&row, None, false, None);
                }
                Standing::Offered => {
                    let moved = store.step(row.key, Standing::Offered, Standing::Sending, None);
                    if !moved.unwrap_or(false) {
                        continue;
                    }
                    let out = Outgoing {
                        text: &row.level.dress(&row.text),
                        silent: true,
                        reply_to: None,
                        button: None,
                        picture: None,
                    };
                    let sent = bridge.send_alert(out).await;
                    let again = (row.tries + 1 < RETRIES).then_some(now + RETRY_EVERY_MS);
                    self.landed(&row, sent, again);
                }
                _ => {}
            }
        }
    }

    /// Keep the alerts' clock running for as long as the bot does.
    pub(crate) fn start_alerts(self: &Arc<Self>) {
        let Some(store) = self.alerts.clone() else {
            return;
        };
        let me = self.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(2));
            let mut n: u32 = 0;
            loop {
                every.tick().await;
                me.tick_alerts(now_ms()).await;
                if n.is_multiple_of(1800) {
                    let _ = store.sweep(now_ms());
                }
                n = n.wrapping_add(1);
            }
        });
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/alert", post(post_alert))
        .route("/alert/{id}", delete(delete_alert))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

/// The bot, and the caller when it may post alerts.
fn may_alert(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(Arc<Telegram>, Client), Box<Response>> {
    let client = client_of(state, headers).ok_or_else(|| Box::new(unauthorized()))?;
    if !client.has(Scope::Alert) {
        return Err(Box::new(refused(
            StatusCode::FORBIDDEN,
            "only an alert token may post alerts",
        )));
    }
    let bot = state.telegram.clone().ok_or_else(|| {
        Box::new(refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "the Telegram bot is off on this hub; nothing was sent",
        ))
    })?;
    Ok((bot, client))
}

fn answer(what: &str, r: Result<Value, Refusal>) -> Response {
    match r {
        Ok(v) => {
            eprintln!("alerts: {what} {}: {}", v["id"], v["state"]);
            Json(v).into_response()
        }
        Err((code, why)) => {
            eprintln!("alerts: {what} refused: {why}");
            refused(code, &why)
        }
    }
}

async fn post_alert(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (bot, client) = match may_alert(&state, &headers) {
        Ok(ok) => ok,
        Err(no) => return *no,
    };
    let ask = serde_json::from_slice::<Value>(&body)
        .map_err(|_| "the body is not JSON".to_owned())
        .and_then(|v| Ask::parse(&v));
    match ask {
        Ok(ask) => answer("post", bot.alert(&client, ask).await),
        Err(why) => refused(StatusCode::BAD_REQUEST, &format!("{why}; nothing was sent")),
    }
}

async fn delete_alert(
    State(state): State<Arc<AppState>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    match may_alert(&state, &headers) {
        Ok((bot, client)) => answer("withdraw", bot.withdraw_alert(client.id, &id).await),
        Err(no) => *no,
    }
}
