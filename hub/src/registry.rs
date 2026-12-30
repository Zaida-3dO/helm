//! The client registry: people, their machines (clients), and pairing codes.
//!
//! It lives in the hub's SQLite file beside the memories, but through its own connection, so a
//! token check never waits for a memory query. The admin commands (`helm-hub person|client|pair`)
//! run in a second process against the same file, so every check reads the database: a revoke
//! takes effect on the next request and, for an open line, within [`crate::server::REVALIDATE_EVERY`].
//!
//! `HUB_TOKENS` entries are mirrored in as *legacy* clients (see [`Registry::sync_legacy`]); the
//! environment stays the only place they are added or removed.

use crate::auth::{bearer, ct_eq, digest, Client, Scopes, Tokens};
use crate::wake::WakeInfo;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::Path;

#[derive(Debug)]
pub enum RegistryError {
    Invalid(String),
    /// A pairing code that is wrong, expired or already used (deliberately one answer).
    BadCode,
    NotFound(String),
    Db(rusqlite::Error),
}

impl std::fmt::Display for RegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegistryError::Invalid(m) | RegistryError::NotFound(m) => write!(f, "{m}"),
            RegistryError::BadCode => write!(f, "that code is not valid or has expired"),
            RegistryError::Db(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for RegistryError {}

impl From<rusqlite::Error> for RegistryError {
    fn from(e: rusqlite::Error) -> Self {
        RegistryError::Db(e)
    }
}

pub type Result<T> = std::result::Result<T, RegistryError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Person {
    pub id: i64,
    pub name: String,
}

/// One machine, as the admin commands and the household list see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientRow {
    pub id: i64,
    pub person_id: i64,
    pub person: String,
    pub machine: String,
    pub scopes: Scopes,
    /// Added by `HUB_TOKENS`, so only the environment can remove it.
    pub legacy: bool,
    pub created_at: String,
    pub last_seen_at: Option<String>,
    pub revoked_at: Option<String>,
    /// The id this machine's Helm gave itself (see [`Registry::set_device`]); `None` until its
    /// first `device` frame.
    pub device_uid: Option<String>,
    pub device_name: Option<String>,
    /// Whether that Helm lets other devices run its chats, as it last said.
    pub run: bool,
}

/// What [`Registry::merge_person`] moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    pub from: Person,
    pub into: Person,
    /// Machines, revoked ones included.
    pub machines: usize,
    pub memories: usize,
    /// Rules, skills and agents.
    pub files: usize,
}

/// A machine just paired: its token is shown once and never stored in the clear.
#[derive(Debug, Clone)]
pub struct Paired {
    pub token: String,
    pub client: ClientRow,
}

/// One Telegram account and the person it belongs to.
#[derive(Debug, Clone)]
pub struct TelegramLink {
    pub telegram_id: i64,
    pub person_id: i64,
    /// What Telegram calls the account, when it gave one.
    pub handle: Option<String>,
    pub linked_at: String,
    /// `env` for an id the hub's settings list, `link` for one the person linked themselves.
    pub source: String,
}

/// How long a pairing code works.
pub const PAIR_CODE_MINUTES: i64 = 15;
pub const MAX_NAME: usize = 64;
/// How many room speakers one token keeps in the registry, and how long an unseen one is kept.
pub const MAX_SPEAKERS_PER_TOKEN: i64 = 16;
pub const SPEAKER_KEEP_MS: i64 = 30 * 24 * 60 * 60 * 1000;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS people (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL UNIQUE COLLATE NOCASE,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS clients (
    id           INTEGER PRIMARY KEY,
    person_id    INTEGER NOT NULL REFERENCES people(id),
    machine_name TEXT NOT NULL,
    scopes       TEXT NOT NULL,
    token_sha256 BLOB NOT NULL UNIQUE,
    legacy_name  TEXT UNIQUE,
    created_at   TEXT NOT NULL,
    last_seen_at TEXT,
    revoked_at   TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS clients_machine
    ON clients(person_id, machine_name COLLATE NOCASE) WHERE revoked_at IS NULL;
CREATE TABLE IF NOT EXISTS acts_for (
    client_id INTEGER NOT NULL REFERENCES clients(id),
    person_id INTEGER NOT NULL REFERENCES people(id),
    source    TEXT NOT NULL DEFAULT 'admin',
    PRIMARY KEY (client_id, person_id)
);
CREATE TABLE IF NOT EXISTS pairings (
    code_sha256  BLOB PRIMARY KEY,
    person_id    INTEGER NOT NULL REFERENCES people(id),
    machine_name TEXT NOT NULL,
    scopes       TEXT NOT NULL,
    created_at   TEXT NOT NULL,
    expires_ms   INTEGER NOT NULL,
    used_at      TEXT
);
CREATE TABLE IF NOT EXISTS routes (
    person_id INTEGER NOT NULL REFERENCES people(id),
    channel   TEXT NOT NULL,
    client_id INTEGER NOT NULL REFERENCES clients(id),
    PRIMARY KEY (person_id, channel)
);
CREATE TABLE IF NOT EXISTS telegram_users (
    telegram_id INTEGER PRIMARY KEY,
    person_id   INTEGER NOT NULL REFERENCES people(id),
    handle      TEXT,
    linked_at   TEXT NOT NULL,
    -- 'env' for an id the hub's own settings list, 'link' for one the person linked
    -- themselves. The first is rewritten from the settings on every start; the second stays.
    source      TEXT NOT NULL DEFAULT 'link'
);
-- The AI a person's voice line and new Telegram chats open with. `model` and `effort` are NULL
-- for Helm's usual new-chat setting; `updated_at` is the hub clock's milliseconds at the last
-- accepted write (0: never written); `options` is the list Helm last offered, as JSON.
CREATE TABLE IF NOT EXISTS voice_ai (
    person_id  INTEGER PRIMARY KEY REFERENCES people(id),
    model      TEXT,
    effort     TEXT,
    updated_at INTEGER NOT NULL DEFAULT 0,
    options    TEXT
);
CREATE TABLE IF NOT EXISTS speakers (
    token_id      INTEGER NOT NULL REFERENCES clients(id),
    device        TEXT NOT NULL,
    room          TEXT,
    area          TEXT,
    presence_json TEXT,
    first_seen_ms INTEGER NOT NULL,
    last_seen_ms  INTEGER NOT NULL,
    last_turn_ms  INTEGER,
    PRIMARY KEY (token_id, device)
);
"#;

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";
const CLIENT_COLS: &str = "c.id, c.person_id, p.name, c.machine_name, c.scopes, \
    c.legacy_name IS NOT NULL, c.created_at, c.last_seen_at, c.revoked_at, \
    c.device_uid, c.device_name, c.run";

/// Longest device name a Helm may announce.
pub const MAX_DEVICE_NAME: usize = 40;
/// A device uid is what the Helm made for itself: letters, digits and dashes, 8 to 64 of them.
pub const MAX_DEVICE_UID: usize = 64;

/// One room speaker the hub has heard of: what its calls named it, and when it last spoke.
#[derive(Debug, Clone)]
pub struct SpeakerRow {
    pub token_id: i64,
    pub device: String,
    pub room: Option<String>,
    pub area: Option<String>,
    pub presence_json: Option<String>,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
    pub last_turn_ms: Option<i64>,
    /// The person whose token the speaker speaks through.
    pub person: String,
}

/// What the hub keeps of one person's AI choice for the voice line and new Telegram chats.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceAiRow {
    /// The model id, or `None` for Helm's usual new-chat model.
    pub model: Option<String>,
    /// The effort, or `None` for Helm's usual new-chat effort.
    pub effort: Option<String>,
    /// Hub clock, milliseconds, at the last accepted write; 0 when none was ever made.
    pub updated_at: i64,
    /// The models and efforts Helm last offered, as JSON text.
    pub options: Option<String>,
}

/// Pairing codes avoid look-alike characters (no 0, 1, I or O).
const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub struct Registry {
    conn: Connection,
}

impl Registry {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    /// An in-memory registry holding the clients of a `HUB_TOKENS` string, for tests and tools.
    pub fn from_legacy_spec(spec: &str, person: &str) -> std::result::Result<Self, String> {
        let tokens = Tokens::parse(spec)?;
        let mut r = Self::open_in_memory().map_err(|e| e.to_string())?;
        r.sync_legacy(&tokens, person).map_err(|e| e.to_string())?;
        Ok(r)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.execute_batch(SCHEMA)?;
        // A registry made before devices existed gains their columns.
        let has_device = conn
            .prepare("SELECT 1 FROM pragma_table_info('clients') WHERE name = 'device_uid'")?
            .exists([])?;
        if !has_device {
            conn.execute_batch(
                "ALTER TABLE clients ADD COLUMN device_uid TEXT;
                 ALTER TABLE clients ADD COLUMN device_name TEXT;
                 ALTER TABLE clients ADD COLUMN run INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        // A registry made before a PC's launcher could report how to wake it gains those columns.
        let has_wake = conn
            .prepare("SELECT 1 FROM pragma_table_info('clients') WHERE name = 'wake_mac'")?
            .exists([])?;
        if !has_wake {
            conn.execute_batch(
                "ALTER TABLE clients ADD COLUMN wake_mac TEXT;
                 ALTER TABLE clients ADD COLUMN wake_broadcast TEXT;
                 ALTER TABLE clients ADD COLUMN wake_seen_at TEXT;",
            )?;
        }
        // A registry made before acting for others existed gains the pairing's list of people.
        let has_acts_for = conn
            .prepare("SELECT 1 FROM pragma_table_info('pairings') WHERE name = 'acts_for'")?
            .exists([])?;
        if !has_acts_for {
            conn.execute_batch(
                "ALTER TABLE pairings ADD COLUMN acts_for TEXT NOT NULL DEFAULT '';",
            )?;
        }
        // A registry made before a Helm could announce its people gains the acts-for source.
        let has_source = conn
            .prepare("SELECT 1 FROM pragma_table_info('acts_for') WHERE name = 'source'")?
            .exists([])?;
        if !has_source {
            conn.execute_batch(
                "ALTER TABLE acts_for ADD COLUMN source TEXT NOT NULL DEFAULT 'admin';",
            )?;
        }
        // A registry made before a person could link their own account gains the link's source,
        // which is what lets the settings revoke the ids they no longer list.
        let has_link_source = conn
            .prepare("SELECT 1 FROM pragma_table_info('telegram_users') WHERE name = 'source'")?
            .exists([])?;
        if !has_link_source {
            conn.execute_batch(
                "ALTER TABLE telegram_users ADD COLUMN source TEXT NOT NULL DEFAULT 'env';",
            )?;
        }
        Ok(Registry { conn })
    }

    // ---- people ----

    /// The person called `name`, made if there is none. Names are unique ignoring case.
    pub fn ensure_person(&mut self, name: &str) -> Result<Person> {
        Ok(self.ensure_person_created(name)?.0)
    }

    /// [`Self::ensure_person`], saying whether this call is the one that made the person.
    pub fn ensure_person_created(&mut self, name: &str) -> Result<(Person, bool)> {
        let name = clean_name(name, "a person's name")?;
        if let Some(p) = self.person_by_name(&name)? {
            return Ok((p, false));
        }
        self.conn.execute(
            &format!("INSERT INTO people (name, created_at) VALUES (?1, {NOW})"),
            [&name],
        )?;
        Ok((
            Person {
                id: self.conn.last_insert_rowid(),
                name,
            },
            true,
        ))
    }

    pub fn person_by_name(&self, name: &str) -> Result<Option<Person>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, name FROM people WHERE name = ?1",
                [name.trim()],
                person_from_row,
            )
            .optional()?)
    }

    pub fn person_by_id(&self, id: i64) -> Result<Option<Person>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, name FROM people WHERE id = ?1",
                [id],
                person_from_row,
            )
            .optional()?)
    }

    /// A person by name or by numeric id.
    pub fn find_person(&self, who: &str) -> Result<Person> {
        let found = match who.trim().parse::<i64>() {
            Ok(id) => self.person_by_id(id)?,
            Err(_) => None,
        };
        match found {
            Some(p) => Ok(p),
            None => self
                .person_by_name(who)?
                .ok_or_else(|| RegistryError::NotFound(format!("no person called {who:?}"))),
        }
    }

    pub fn people(&self) -> Result<Vec<Person>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name FROM people ORDER BY id")?;
        let rows = stmt.query_map([], person_from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    // ---- clients ----

    /// Register a machine for `person` (made if new) and return its token, shown once.
    pub fn add_client(&mut self, person: &str, machine: &str, scopes: &Scopes) -> Result<Paired> {
        let person = self.ensure_person(person)?;
        let machine = clean_name(machine, "a machine name")?;
        let token = new_token();
        self.insert_client(&person, &machine, scopes, &token, None)
    }

    fn insert_client(
        &mut self,
        person: &Person,
        machine: &str,
        scopes: &Scopes,
        token: &str,
        legacy_name: Option<&str>,
    ) -> Result<Paired> {
        if self.active_machine(person.id, machine)?.is_some() {
            return Err(RegistryError::Invalid(format!(
                "{} already has a machine called {machine:?}; revoke it first or pick another name",
                person.name
            )));
        }
        self.conn.execute(
            &format!(
                "INSERT INTO clients (person_id, machine_name, scopes, token_sha256, legacy_name,
                 created_at) VALUES (?1, ?2, ?3, ?4, ?5, {NOW})"
            ),
            params![
                person.id,
                machine,
                scopes.to_csv(),
                digest(token).to_vec(),
                legacy_name
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        Ok(Paired {
            token: token.to_owned(),
            client: self
                .client_by_id(id)?
                .ok_or_else(|| RegistryError::NotFound("the new client vanished".into()))?,
        })
    }

    fn active_machine(&self, person_id: i64, machine: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM clients WHERE person_id = ?1 AND machine_name = ?2 COLLATE NOCASE
                 AND revoked_at IS NULL",
                params![person_id, machine],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn client_by_id(&self, id: i64) -> Result<Option<ClientRow>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {CLIENT_COLS} FROM clients c JOIN people p ON p.id = c.person_id
                     WHERE c.id = ?1"
                ),
                [id],
                client_from_row,
            )
            .optional()?)
    }

    /// Every client, revoked ones included, oldest first.
    pub fn clients(&self) -> Result<Vec<ClientRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {CLIENT_COLS} FROM clients c JOIN people p ON p.id = c.person_id ORDER BY c.id"
        ))?;
        let rows = stmt.query_map([], client_from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The active machines of every person that hold a relay line of their own.
    pub fn relay_machines(&self) -> Result<Vec<ClientRow>> {
        Ok(self
            .clients()?
            .into_iter()
            .filter(|c| c.revoked_at.is_none() && c.scopes.has(crate::auth::Scope::Relay))
            .collect())
    }

    /// The active client picked out by a machine name or a numeric id; `person` narrows a name
    /// that two people share.
    pub fn find_client(&self, selector: &str, person: Option<&str>) -> Result<ClientRow> {
        let selector = selector.trim();
        let person = match person {
            Some(p) => Some(self.find_person(p)?),
            None => None,
        };
        let active: Vec<ClientRow> = self
            .clients()?
            .into_iter()
            .filter(|c| c.revoked_at.is_none())
            .filter(|c| person.as_ref().is_none_or(|p| p.id == c.person_id))
            .collect();
        if let Ok(id) = selector.parse::<i64>() {
            if let Some(c) = active.iter().find(|c| c.id == id) {
                return Ok(c.clone());
            }
        }
        let mut named = active
            .into_iter()
            .filter(|c| c.machine.eq_ignore_ascii_case(selector));
        match (named.next(), named.next()) {
            (Some(c), None) => Ok(c),
            (Some(_), Some(_)) => Err(RegistryError::Invalid(format!(
                "more than one machine is called {selector:?}; add --person or use its id"
            ))),
            _ => Err(RegistryError::NotFound(format!(
                "no active machine {selector:?}"
            ))),
        }
    }

    /// Revoke a machine: its token stops working at once.
    pub fn revoke(&mut self, selector: &str, person: Option<&str>) -> Result<ClientRow> {
        let c = self.find_client(selector, person)?;
        if c.legacy {
            return Err(RegistryError::Invalid(format!(
                "{:?} comes from HUB_TOKENS; remove it there and restart the hub",
                c.machine
            )));
        }
        self.conn.execute(
            &format!("UPDATE clients SET revoked_at = {NOW} WHERE id = ?1 AND revoked_at IS NULL"),
            [c.id],
        )?;
        self.client_by_id(c.id)?
            .ok_or_else(|| RegistryError::NotFound("the client vanished".into()))
    }

    /// Record the device a machine's Helm announced: its own id and name, and whether other
    /// devices may run its chats. A uid already held by another person's machine is refused; the
    /// same person's older machine gives it up (a Helm paired again keeps its device id).
    pub fn set_device(
        &mut self,
        client_id: i64,
        uid: &str,
        name: &str,
        run: bool,
    ) -> Result<ClientRow> {
        if !valid_device_uid(uid) {
            return Err(RegistryError::Invalid(
                "a device id is 8 to 64 letters, digits or dashes".into(),
            ));
        }
        let name = clean_name(name, "a device name")?;
        if name.chars().count() > MAX_DEVICE_NAME {
            return Err(RegistryError::Invalid(format!(
                "a device name is at most {MAX_DEVICE_NAME} characters"
            )));
        }
        let me = self
            .client_by_id(client_id)?
            .ok_or_else(|| RegistryError::NotFound("the client vanished".into()))?;
        let other: Option<i64> = self
            .conn
            .query_row(
                "SELECT person_id FROM clients
                 WHERE device_uid = ?1 AND id <> ?2 AND revoked_at IS NULL AND person_id <> ?3",
                params![uid, client_id, me.person_id],
                |r| r.get(0),
            )
            .optional()?;
        if other.is_some() {
            return Err(RegistryError::Invalid(
                "that device id belongs to another person's machine".into(),
            ));
        }
        self.conn.execute(
            "UPDATE clients SET device_uid = NULL, device_name = NULL, run = 0
             WHERE device_uid = ?1 AND id <> ?2",
            params![uid, client_id],
        )?;
        self.conn.execute(
            "UPDATE clients SET device_uid = ?2, device_name = ?3, run = ?4 WHERE id = ?1",
            params![client_id, uid, name, run],
        )?;
        self.client_by_id(client_id)?
            .ok_or_else(|| RegistryError::NotFound("the client vanished".into()))
    }

    /// Keep how to wake a machine, as its launcher reported it. The hardware address must be six
    /// hex pairs, and the broadcast address a private IPv4 address; a bad broadcast address is
    /// dropped, and a bad hardware address keeps nothing (what was stored stays). Returns whether
    /// anything was stored. It is kept when the machine's line drops: that is when it is needed.
    pub fn store_wake(&self, client_id: i64, mac: &str, broadcast: Option<&str>) -> Result<bool> {
        let Some(info) = WakeInfo::parse(mac, broadcast) else {
            return Ok(false);
        };
        let changed = self.conn.execute(
            &format!(
                "UPDATE clients SET wake_mac = ?2, wake_broadcast = ?3, wake_seen_at = {NOW}
                 WHERE id = ?1 AND revoked_at IS NULL"
            ),
            params![
                client_id,
                info.mac_text(),
                info.broadcast.map(|b| b.to_string())
            ],
        )?;
        Ok(changed > 0)
    }

    /// How to wake a machine, if its launcher ever said. Read back through the same checks.
    pub fn wake_of(&self, client_id: i64) -> Option<WakeInfo> {
        let (mac, broadcast): (Option<String>, Option<String>) = self
            .conn
            .query_row(
                "SELECT wake_mac, wake_broadcast FROM clients
                 WHERE id = ?1 AND revoked_at IS NULL",
                [client_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten()?;
        WakeInfo::parse(&mac?, broadcast.as_deref())
    }

    /// The active machines that announced a device, oldest first.
    pub fn devices(&self) -> Result<Vec<ClientRow>> {
        Ok(self
            .clients()?
            .into_iter()
            .filter(|c| c.revoked_at.is_none() && c.device_uid.is_some())
            .collect())
    }

    /// The active machine that announced the device `uid`.
    pub fn client_by_device(&self, uid: &str) -> Result<Option<ClientRow>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {CLIENT_COLS} FROM clients c JOIN people p ON p.id = c.person_id
                     WHERE c.device_uid = ?1 AND c.revoked_at IS NULL"
                ),
                [uid],
                client_from_row,
            )
            .optional()?)
    }

    /// Note a speaker that a speaker-line call named. A speaker already known keeps its first
    /// sighting; a room, area or presence report the call left out leaves what is known alone.
    /// The times are epoch milliseconds, from the call.
    pub fn upsert_speaker(
        &self,
        token_id: i64,
        device: &str,
        room: Option<&str>,
        area: Option<&str>,
        presence_json: Option<&str>,
        now_ms: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO speakers
                 (token_id, device, room, area, presence_json, first_seen_ms, last_seen_ms, last_turn_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?6)
             ON CONFLICT (token_id, device) DO UPDATE SET
                 room = COALESCE(excluded.room, room),
                 area = COALESCE(excluded.area, area),
                 presence_json = COALESCE(excluded.presence_json, presence_json),
                 last_seen_ms = excluded.last_seen_ms,
                 last_turn_ms = excluded.last_turn_ms",
            params![token_id, device, room, area, presence_json, now_ms],
        )?;
        // Names are the client's own, so the table is kept small: a token keeps its most recent
        // `MAX_SPEAKERS_PER_TOKEN` devices, and a device not seen for `SPEAKER_KEEP_MS` goes.
        self.conn.execute(
            "DELETE FROM speakers WHERE token_id = ?1 AND device NOT IN
                 (SELECT device FROM speakers WHERE token_id = ?1
                  ORDER BY last_seen_ms DESC, device LIMIT ?2)",
            params![token_id, MAX_SPEAKERS_PER_TOKEN],
        )?;
        self.conn.execute(
            "DELETE FROM speakers WHERE last_seen_ms < ?1",
            params![now_ms - SPEAKER_KEEP_MS],
        )?;
        Ok(())
    }

    /// The speakers the hub has heard of, most recently seen first.
    pub fn speakers(&self) -> Result<Vec<SpeakerRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.token_id, s.device, s.room, s.area, s.presence_json,
                        s.first_seen_ms, s.last_seen_ms, s.last_turn_ms, p.name
                 FROM speakers s JOIN clients c ON c.id = s.token_id
                 JOIN people p ON p.id = c.person_id
                 WHERE c.revoked_at IS NULL
                 ORDER BY s.last_seen_ms DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SpeakerRow {
                    token_id: r.get(0)?,
                    device: r.get(1)?,
                    room: r.get(2)?,
                    area: r.get(3)?,
                    presence_json: r.get(4)?,
                    first_seen_ms: r.get(5)?,
                    last_seen_ms: r.get(6)?,
                    last_turn_ms: r.get(7)?,
                    person: r.get(8)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()?;
        Ok(rows)
    }

    /// Whether the client may still be used: it exists and is not revoked.
    pub fn is_active(&self, id: i64) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM clients WHERE id = ?1 AND revoked_at IS NULL",
                [id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// Remember when a machine was last connected (or dropped), for "offline since".
    pub fn touch(&self, id: i64) {
        let _ = self.conn.execute(
            &format!("UPDATE clients SET last_seen_at = {NOW} WHERE id = ?1"),
            [id],
        );
    }

    /// The client a presented `Authorization` header belongs to. Every active digest is visited
    /// so the time taken does not depend on which one matched.
    pub fn authenticate(&self, header: Option<&str>) -> Option<Client> {
        let presented = digest(bearer(header?)?);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT c.id, c.legacy_name, c.machine_name, c.scopes, c.token_sha256,
                        p.id, p.name
                 FROM clients c JOIN people p ON p.id = c.person_id WHERE c.revoked_at IS NULL",
            )
            .ok()?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Vec<u8>>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })
            .ok()?;
        let mut found = None;
        for (id, legacy, machine, scopes, d, person_id, person) in rows.flatten() {
            if ct_eq(&d, &presented) {
                found = Some(Client {
                    id,
                    name: legacy.unwrap_or_else(|| machine.clone()),
                    person_id,
                    person,
                    machine,
                    scopes: Scopes::parse_list(&scopes).unwrap_or_default(),
                });
            }
        }
        found
    }

    /// Mirror `HUB_TOKENS` into the registry as clients of `person`: new entries are added,
    /// changed ones updated, and entries no longer listed are revoked. The environment is the
    /// authority for these.
    pub fn sync_legacy(&mut self, tokens: &Tokens, person: &str) -> Result<()> {
        let person = self.ensure_person(person)?;
        let listed: Vec<&str> = tokens.entries().iter().map(|e| e.name.as_str()).collect();
        let stale: Vec<i64> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, legacy_name FROM clients
                 WHERE legacy_name IS NOT NULL AND revoked_at IS NULL",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            let rows: Vec<(i64, String)> = rows.collect::<std::result::Result<_, _>>()?;
            rows.into_iter()
                .filter(|(_, n)| !listed.contains(&n.as_str()))
                .map(|(id, _)| id)
                .collect()
        };
        for id in stale {
            self.conn.execute(
                &format!("UPDATE clients SET revoked_at = {NOW} WHERE id = ?1"),
                [id],
            )?;
        }
        for e in tokens.entries() {
            let existing: Option<i64> = self
                .conn
                .query_row(
                    "SELECT id FROM clients WHERE legacy_name = ?1",
                    [&e.name],
                    |r| r.get(0),
                )
                .optional()?;
            match existing {
                Some(id) => {
                    self.conn.execute(
                        "UPDATE clients SET person_id = ?2, machine_name = ?3, scopes = ?4,
                         token_sha256 = ?5, revoked_at = NULL WHERE id = ?1",
                        params![id, person.id, e.name, e.scopes.to_csv(), e.digest.to_vec()],
                    )?;
                }
                None => {
                    self.conn.execute(
                        &format!(
                            "INSERT INTO clients (person_id, machine_name, scopes, token_sha256,
                             legacy_name, created_at) VALUES (?1, ?2, ?3, ?4, ?5, {NOW})"
                        ),
                        params![
                            person.id,
                            e.name,
                            e.scopes.to_csv(),
                            e.digest.to_vec(),
                            e.name
                        ],
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Fold the person `from` into `into` (names or ids): their machines, pairing codes, the
    /// people their machines act for, their memories and their rules, skills and agents become
    /// `into`'s, and `from` is removed. All in one transaction; refused, with nothing changed,
    /// when both have an active machine, a memory name or a knowledge path in common.
    pub fn merge_person(&mut self, from: &str, into: &str) -> Result<Merged> {
        let from = self.find_person(from)?;
        let into = self.find_person(into)?;
        if from.id == into.id {
            return Err(RegistryError::Invalid(
                "a person cannot be merged into themselves".into(),
            ));
        }
        let tx = self.conn.transaction()?;
        let has_table = |name: &str| -> rusqlite::Result<bool> {
            tx.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?
                .exists([name])
        };
        let machines: Vec<String> = tx
            .prepare(
                "SELECT f.machine_name FROM clients f JOIN clients t
                     ON t.machine_name = f.machine_name COLLATE NOCASE
                 WHERE f.person_id = ?1 AND t.person_id = ?2
                     AND f.revoked_at IS NULL AND t.revoked_at IS NULL",
            )?
            .query_map(params![from.id, into.id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if !machines.is_empty() {
            return Err(RegistryError::Invalid(format!(
                "both people have a machine called {}; revoke one first",
                machines.join(", ")
            )));
        }
        let memories = if has_table("memories")? {
            crate::store::move_owner(&tx, from.id, into.id)?.map_err(RegistryError::Invalid)?
        } else {
            0
        };
        let files = if has_table("knowledge_files")? {
            crate::knowledge::move_layer(&tx, from.id, into.id)?.map_err(RegistryError::Invalid)?
        } else {
            0
        };
        let moved = tx.execute(
            "UPDATE clients SET person_id = ?2 WHERE person_id = ?1",
            params![from.id, into.id],
        )?;
        tx.execute(
            "UPDATE pairings SET person_id = ?2 WHERE person_id = ?1",
            params![from.id, into.id],
        )?;
        // A grant made by an admin outlives a merge: where the machine already had a row for the
        // person that stays, an admin source wins over one the machine announced.
        tx.execute(
            "INSERT INTO acts_for (client_id, person_id, source)
             SELECT client_id, ?2, source FROM acts_for WHERE person_id = ?1
             ON CONFLICT(client_id, person_id) DO UPDATE SET
                 source = CASE WHEN acts_for.source = 'admin' THEN 'admin' ELSE excluded.source END",
            params![from.id, into.id],
        )?;
        tx.execute("DELETE FROM acts_for WHERE person_id = ?1", [from.id])?;
        tx.execute("DELETE FROM routes WHERE person_id = ?1", [from.id])?;
        // The person that stays keeps their own AI choice; the one folded in only brings theirs
        // when the other never made one.
        tx.execute(
            "UPDATE OR IGNORE voice_ai SET person_id = ?2 WHERE person_id = ?1",
            params![from.id, into.id],
        )?;
        tx.execute("DELETE FROM voice_ai WHERE person_id = ?1", [from.id])?;
        // A linked Telegram account keeps working: it moves to the person that stays.
        tx.execute(
            "UPDATE OR IGNORE telegram_users SET person_id = ?2 WHERE person_id = ?1",
            params![from.id, into.id],
        )?;
        tx.execute("DELETE FROM telegram_users WHERE person_id = ?1", [from.id])?;
        tx.execute("DELETE FROM people WHERE id = ?1", [from.id])?;
        tx.commit()?;
        Ok(Merged {
            from,
            into,
            machines: moved,
            memories,
            files,
        })
    }

    // ---- acting for other people ----

    /// Whether the machine `client_id` may act for `person_id`: it is that person's own machine,
    /// or it was allowed to with `--acts-for`. Only then may it read the person's private
    /// memories or change their rules, skills and agents.
    pub fn may_act_for(&self, client_id: i64, person_id: i64) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM clients c WHERE c.id = ?1 AND c.revoked_at IS NULL AND
                 (c.person_id = ?2 OR EXISTS
                     (SELECT 1 FROM acts_for a WHERE a.client_id = c.id AND a.person_id = ?2))",
                params![client_id, person_id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// Let the machine `client_id` act for `person` (a name or an id), or stop it (`allow`
    /// false). Returns the person. Rows set this way are `admin` rows.
    pub fn set_acts_for(&mut self, client_id: i64, person: &str, allow: bool) -> Result<Person> {
        let person = self.find_person(person)?;
        if allow {
            self.conn.execute(
                // The source is rewritten, not only inserted: if the machine had already
                // announced this person, the row must stop being one the machine may take away
                // with its next announcement.
                "INSERT INTO acts_for (client_id, person_id, source) VALUES (?1, ?2, 'admin')
                 ON CONFLICT(client_id, person_id) DO UPDATE SET source = 'admin'",
                params![client_id, person.id],
            )?;
        } else {
            self.conn.execute(
                "DELETE FROM acts_for WHERE client_id = ?1 AND person_id = ?2",
                params![client_id, person.id],
            )?;
        }
        Ok(person)
    }

    /// The people the machine `client_id`'s last `device` frame announced it acts for: its
    /// device rows, replaced whole, are set aside and the announced ones put in their place.
    /// `admin` rows (from `helm-hub client acts-for` or a pairing code) are never touched, and
    /// the client's own person never needs a row, so it is skipped. Returns the ids it passed
    /// over because no such person exists.
    pub fn set_device_people(&mut self, client_id: i64, people: &[i64]) -> Result<Vec<i64>> {
        let me = self
            .client_by_id(client_id)?
            .ok_or_else(|| RegistryError::NotFound("the client vanished".into()))?;
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM acts_for WHERE client_id = ?1 AND source = 'device'",
            [client_id],
        )?;
        let mut unknown = Vec::new();
        for id in people {
            if *id == me.person_id {
                continue;
            }
            let exists = tx
                .query_row("SELECT 1 FROM people WHERE id = ?1", [id], |_| Ok(()))
                .optional()?
                .is_some();
            if exists {
                tx.execute(
                    "INSERT OR IGNORE INTO acts_for (client_id, person_id, source)
                     VALUES (?1, ?2, 'device')",
                    params![client_id, id],
                )?;
            } else {
                unknown.push(*id);
            }
        }
        tx.commit()?;
        Ok(unknown)
    }

    /// The other people the machine `client_id` may act for, each with where the allowance
    /// came from (`admin` or `device`).
    pub fn acts_for(&self, client_id: i64) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.name, a.source FROM acts_for a JOIN people p ON p.id = a.person_id
             WHERE a.client_id = ?1 ORDER BY p.name",
        )?;
        let rows = stmt.query_map([client_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Every person each machine acts for — its own person first, then its acts-for rows —
    /// keyed by client id, for the `devices` list.
    pub fn device_people(&self) -> Result<std::collections::HashMap<i64, Vec<Person>>> {
        let mut out: std::collections::HashMap<i64, Vec<Person>> = self
            .clients()?
            .into_iter()
            .map(|c| {
                (
                    c.id,
                    vec![Person {
                        id: c.person_id,
                        name: c.person,
                    }],
                )
            })
            .collect();
        let mut stmt = self.conn.prepare(
            "SELECT a.client_id, p.id, p.name FROM acts_for a JOIN people p ON p.id = a.person_id
             ORDER BY a.client_id, p.id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                Person {
                    id: r.get(1)?,
                    name: r.get(2)?,
                },
            ))
        })?;
        let rows = rows.collect::<std::result::Result<Vec<(i64, Person)>, _>>()?;
        for (client_id, person) in rows {
            if let Some(list) = out.get_mut(&client_id) {
                if list.first().is_none_or(|own| own.id != person.id) {
                    list.push(person);
                }
            }
        }
        Ok(out)
    }

    // ---- channel routing ----

    /// The machine the person `person_id` pinned for `channel` (a [`crate::relay::Channel`]
    /// label), if any. The pin survives a hub restart; whether the machine is still a live
    /// candidate is for [`crate::lines::Lines::route_for`] to decide.
    pub fn pinned_client(&self, person_id: i64, channel: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT client_id FROM routes WHERE person_id = ?1 AND channel = ?2",
                params![person_id, channel],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Pin `client_id` as the machine that receives `person_id`'s `channel`.
    pub fn pin_route(&mut self, person_id: i64, channel: &str, client_id: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO routes (person_id, channel, client_id) VALUES (?1, ?2, ?3)",
            params![person_id, channel, client_id],
        )?;
        Ok(())
    }

    /// Drop the person's pin for `channel`, returning to automatic routing.
    pub fn clear_route(&mut self, person_id: i64, channel: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM routes WHERE person_id = ?1 AND channel = ?2",
            params![person_id, channel],
        )?;
        Ok(())
    }

    // ---- the AI choice of the voice line ----

    /// The person's AI choice, or `None` when nothing was ever stored for them.
    pub fn voice_ai(&self, person_id: i64) -> Result<Option<VoiceAiRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT model, effort, updated_at, options FROM voice_ai WHERE person_id = ?1",
                [person_id],
                |r| {
                    Ok(VoiceAiRow {
                        model: r.get(0)?,
                        effort: r.get(1)?,
                        updated_at: r.get(2)?,
                        options: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Store the person's choice (`None` is Helm's usual) as written at `updated_at`, keeping
    /// the options list as it was.
    pub fn set_voice_ai(
        &mut self,
        person_id: i64,
        model: Option<&str>,
        effort: Option<&str>,
        updated_at: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO voice_ai (person_id, model, effort, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(person_id) DO UPDATE SET
                 model = excluded.model, effort = excluded.effort,
                 updated_at = excluded.updated_at",
            params![person_id, model, effort, updated_at],
        )?;
        Ok(())
    }

    /// Keep the list of models and efforts Helm last offered, leaving the choice as it was.
    pub fn set_voice_ai_options(&mut self, person_id: i64, options: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO voice_ai (person_id, options) VALUES (?1, ?2)
             ON CONFLICT(person_id) DO UPDATE SET options = excluded.options",
            params![person_id, options],
        )?;
        Ok(())
    }

    // ---- Telegram accounts ----

    /// Every Telegram account linked to a person on this hub. This is the bot's allow-list: an
    /// id that is not here gets nothing at all.
    pub fn telegram_links(&self) -> Result<Vec<TelegramLink>> {
        let mut st = self.conn.prepare(
            "SELECT telegram_id, person_id, handle, linked_at, source FROM telegram_users
             ORDER BY telegram_id",
        )?;
        let rows = st.query_map([], |r| {
            Ok(TelegramLink {
                telegram_id: r.get(0)?,
                person_id: r.get(1)?,
                handle: r.get(2)?,
                linked_at: r.get(3)?,
                source: r.get(4)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// The person a Telegram account belongs to, if it is linked at all.
    pub fn telegram_link(&self, telegram_id: i64) -> Result<Option<TelegramLink>> {
        Ok(self
            .conn
            .query_row(
                "SELECT telegram_id, person_id, handle, linked_at, source FROM telegram_users
                 WHERE telegram_id = ?1",
                [telegram_id],
                |r| {
                    Ok(TelegramLink {
                        telegram_id: r.get(0)?,
                        person_id: r.get(1)?,
                        handle: r.get(2)?,
                        linked_at: r.get(3)?,
                        source: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// Link a Telegram account to a person, replacing whoever had it before. `handle` is what
    /// Telegram calls the account, when it says. `source` is `env` for an id the hub's settings
    /// list and `link` for one a person linked themselves; see [`Self::prune_env_links`].
    pub fn link_telegram(
        &mut self,
        telegram_id: i64,
        person_id: i64,
        handle: Option<&str>,
        source: &str,
    ) -> Result<()> {
        self.conn.execute(
            &format!(
                "INSERT INTO telegram_users (telegram_id, person_id, handle, linked_at, source)
                 VALUES (?1, ?2, ?3, {NOW}, ?4)
                 ON CONFLICT(telegram_id) DO UPDATE SET person_id = ?2,
                     handle = COALESCE(?3, handle), source = ?4"
            ),
            params![telegram_id, person_id, handle, source],
        )?;
        Ok(())
    }

    /// Drop every link the hub's settings made for an id they no longer list, and return how many
    /// went. Taking an id out of `HUB_TELEGRAM_ALLOWED_USERS` is how an account is cut off, so the
    /// row written on an earlier start must not outlive the setting that wrote it. A link the
    /// person made themselves is nobody's to revoke this way.
    pub fn prune_env_links(&mut self, keep: &[i64]) -> Result<usize> {
        if keep.is_empty() {
            return Ok(self
                .conn
                .execute("DELETE FROM telegram_users WHERE source = 'env'", [])?);
        }
        let marks = vec!["?"; keep.len()].join(",");
        Ok(self.conn.execute(
            &format!(
                "DELETE FROM telegram_users WHERE source = 'env' AND telegram_id NOT IN ({marks})"
            ),
            rusqlite::params_from_iter(keep),
        )?)
    }

    /// Unlink a Telegram account whoever it belongs to, for the hub's own admin command. Returns
    /// the person it was linked to.
    pub fn unlink_telegram_by_id(&mut self, telegram_id: i64) -> Result<Option<i64>> {
        let person = self
            .conn
            .query_row(
                "SELECT person_id FROM telegram_users WHERE telegram_id = ?1",
                [telegram_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        let Some(person) = person else {
            return Ok(None);
        };
        self.conn.execute(
            "DELETE FROM telegram_users WHERE telegram_id = ?1",
            [telegram_id],
        )?;
        Ok(Some(person))
    }

    /// Unlink a Telegram account. Only the link of `person_id` is removed: another person's
    /// account is nobody else's to drop.
    pub fn unlink_telegram(&mut self, telegram_id: i64, person_id: i64) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM telegram_users WHERE telegram_id = ?1 AND person_id = ?2",
            params![telegram_id, person_id],
        )?;
        Ok(n > 0)
    }

    // ---- pairing ----

    /// A one-time code for a machine that does not exist yet. Returns the code (shown once) and
    /// when it expires, in ms since the epoch.
    pub fn create_pairing(
        &mut self,
        person: &str,
        machine: &str,
        scopes: &Scopes,
        now_ms: i64,
    ) -> Result<(String, i64)> {
        self.create_pairing_acting(person, machine, scopes, &[], now_ms)
    }

    /// [`Registry::create_pairing`] for a machine that may also act for the people `acts_for`
    /// (names or ids, who must exist).
    pub fn create_pairing_acting(
        &mut self,
        person: &str,
        machine: &str,
        scopes: &Scopes,
        acts_for: &[&str],
        now_ms: i64,
    ) -> Result<(String, i64)> {
        let others = acts_for
            .iter()
            .map(|who| self.find_person(who).map(|p| p.id.to_string()))
            .collect::<Result<Vec<_>>>()?
            .join(",");
        let person = self.ensure_person(person)?;
        let machine = clean_name(machine, "a machine name")?;
        if self.active_machine(person.id, &machine)?.is_some() {
            return Err(RegistryError::Invalid(format!(
                "{} already has a machine called {machine:?}; revoke it first or pick another name",
                person.name
            )));
        }
        // Codes that can no longer be used are dropped as new ones are made.
        self.conn.execute(
            "DELETE FROM pairings WHERE used_at IS NOT NULL OR expires_ms < ?1",
            [now_ms - 86_400_000],
        )?;
        let code = new_code();
        let expires = now_ms + PAIR_CODE_MINUTES * 60_000;
        self.conn.execute(
            &format!(
                "INSERT INTO pairings (code_sha256, person_id, machine_name, scopes, created_at,
                 expires_ms, acts_for) VALUES (?1, ?2, ?3, ?4, {NOW}, ?5, ?6)"
            ),
            params![
                digest(&code).to_vec(),
                person.id,
                machine,
                scopes.to_csv(),
                expires,
                others
            ],
        )?;
        Ok((code, expires))
    }

    /// Spend a pairing code. Single use: the second try, an expired code and a wrong code all
    /// answer the same way, so nothing tells a guesser which codes exist. The code is claimed and
    /// the machine added in one transaction, so a machine that cannot be added leaves the code
    /// unspent.
    pub fn redeem_pairing(&mut self, code: &str, now_ms: i64) -> Result<Paired> {
        let code = normalize_code(code).ok_or(RegistryError::BadCode)?;
        let hash = digest(&code).to_vec();
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let paired = self.redeem_claimed(&hash, now_ms);
        match &paired {
            Ok(_) => self.conn.execute_batch("COMMIT")?,
            Err(_) => {
                let _ = self.conn.execute_batch("ROLLBACK");
            }
        }
        paired
    }

    /// [`Registry::redeem_pairing`] inside its transaction.
    fn redeem_claimed(&mut self, hash: &[u8], now_ms: i64) -> Result<Paired> {
        let claimed = self.conn.execute(
            &format!(
                "UPDATE pairings SET used_at = {NOW}
                 WHERE code_sha256 = ?1 AND used_at IS NULL AND expires_ms >= ?2"
            ),
            params![hash, now_ms],
        )?;
        if claimed != 1 {
            return Err(RegistryError::BadCode);
        }
        let (person_id, machine, scopes, acts_for): (i64, String, String, String) =
            self.conn.query_row(
                "SELECT person_id, machine_name, scopes, acts_for FROM pairings
                 WHERE code_sha256 = ?1",
                [hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
        let person = self
            .person_by_id(person_id)?
            .ok_or_else(|| RegistryError::NotFound("the person is gone".into()))?;
        let scopes = Scopes::parse_list(&scopes).map_err(RegistryError::Invalid)?;
        let token = new_token();
        let paired = self.insert_client(&person, &machine, &scopes, &token, None)?;
        for other in acts_for.split(',').filter_map(|id| id.parse::<i64>().ok()) {
            // A person removed since the code was made is passed over.
            self.conn.execute(
                "INSERT OR IGNORE INTO acts_for (client_id, person_id, source)
                 SELECT ?1, id, 'admin' FROM people WHERE id = ?2",
                params![paired.client.id, other],
            )?;
        }
        Ok(paired)
    }
}

fn person_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Person> {
    Ok(Person {
        id: r.get(0)?,
        name: r.get(1)?,
    })
}

fn client_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClientRow> {
    Ok(ClientRow {
        id: r.get(0)?,
        person_id: r.get(1)?,
        person: r.get(2)?,
        machine: r.get(3)?,
        scopes: Scopes::parse_list(&r.get::<_, String>(4)?).unwrap_or_default(),
        legacy: r.get(5)?,
        created_at: r.get(6)?,
        last_seen_at: r.get(7)?,
        revoked_at: r.get(8)?,
        device_uid: r.get(9)?,
        device_name: r.get(10)?,
        run: r.get(11)?,
    })
}

/// A device uid as a Helm makes it: 8 to [`MAX_DEVICE_UID`] letters, digits or dashes.
pub fn valid_device_uid(uid: &str) -> bool {
    (8..=MAX_DEVICE_UID).contains(&uid.len())
        && uid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A person or machine name: trimmed, 1 to [`MAX_NAME`] characters, no control characters.
fn clean_name(name: &str, what: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(RegistryError::Invalid(format!("{what} must not be empty")));
    }
    if name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(RegistryError::Invalid(format!(
            "{what} must be at most {MAX_NAME} characters, without control characters"
        )));
    }
    Ok(name.to_owned())
}

/// 64 random hex characters after a recognisable prefix.
fn new_token() -> String {
    format!(
        "hub_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Eight characters from [`CODE_ALPHABET`]. The alphabet has 32 symbols, so a random byte maps
/// onto it without bias. Also what the Telegram link codes are made of.
pub(crate) fn new_code() -> String {
    let (a, b) = (
        uuid::Uuid::new_v4().into_bytes(),
        uuid::Uuid::new_v4().into_bytes(),
    );
    a[..4]
        .iter()
        .chain(&b[..4])
        .map(|byte| CODE_ALPHABET[(*byte % 32) as usize] as char)
        .collect()
}

/// A code as typed (any case, with a dash or spaces) in the form it is stored: eight symbols
/// from the alphabet, or `None`.
pub fn normalize_code(input: &str) -> Option<String> {
    let code: String = input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (code.len() == 8 && code.bytes().all(|b| CODE_ALPHABET.contains(&b))).then_some(code)
}

/// A code shown to a person: `ABCD-EFGH`.
pub fn display_code(code: &str) -> String {
    format!("{}-{}", &code[..4], &code[4..])
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000_000;

    #[test]
    fn the_speakers_table_keeps_a_token_to_its_recent_devices_and_drops_the_long_unseen() {
        let mut r = Registry::open_in_memory().unwrap();
        let scopes = Scopes::parse_list("speaker").unwrap();
        let id = r
            .add_client("Sam", "ha-speaker", &scopes)
            .unwrap()
            .client
            .id;
        let old = NOW;
        r.upsert_speaker(id, "gone", None, None, None, old).unwrap();
        // Twenty new devices arrive well after the first one is past its 30 days.
        let later = old + SPEAKER_KEEP_MS + 1_000;
        for n in 0..20 {
            r.upsert_speaker(id, &format!("d{n:02}"), None, None, None, later + n)
                .unwrap();
        }
        let rows = r.speakers().unwrap();
        assert_eq!(rows.len(), MAX_SPEAKERS_PER_TOKEN as usize);
        assert!(rows.iter().all(|s| s.device != "gone"));
        // The most recently seen are the ones kept.
        assert!(rows.iter().any(|s| s.device == "d19"));
        assert!(rows.iter().all(|s| s.device != "d00"));
    }

    #[test]
    fn pairing_is_single_use_timed_and_uniform_in_its_refusals() {
        let mut r = Registry::open_in_memory().unwrap();
        let scopes = Scopes::parse_list(crate::auth::DEFAULT_PAIRED_SCOPES).unwrap();
        let (code, expires) = r.create_pairing("Sam", "laptop", &scopes, NOW).unwrap();
        assert_eq!(expires, NOW + 15 * 60_000);
        assert_eq!(code.len(), 8);
        assert_eq!(
            normalize_code(&display_code(&code).to_lowercase()),
            Some(code.clone())
        );

        // A wrong code and an expired one are refused alike; neither spends the real one.
        let wrong = r.redeem_pairing("AAAA-AAAA", NOW).unwrap_err().to_string();
        let late = r
            .redeem_pairing(&code, expires + 1)
            .unwrap_err()
            .to_string();
        assert_eq!(wrong, late);
        assert!(r.redeem_pairing("short", NOW).is_err());

        let paired = r.redeem_pairing(&display_code(&code), NOW + 1000).unwrap();
        assert_eq!(paired.client.person, "Sam");
        assert_eq!(paired.client.machine, "laptop");
        assert!(paired.token.starts_with("hub_") && paired.token.len() == 68);
        // The second use fails with the same words.
        let again = r.redeem_pairing(&code, NOW + 2000).unwrap_err().to_string();
        assert_eq!(again, wrong);

        // The token authenticates; the stored form is a digest only.
        let c = r
            .authenticate(Some(&format!("Bearer {}", paired.token)))
            .unwrap();
        assert_eq!((c.person.as_str(), c.machine.as_str()), ("Sam", "laptop"));
        assert!(c.scopes.has(crate::auth::Scope::Relay));
        // A machine name is taken while it is active, free once it is revoked.
        assert!(r.create_pairing("sam", "Laptop", &scopes, NOW).is_err());
        r.revoke("laptop", None).unwrap();
        assert!(r
            .authenticate(Some(&format!("Bearer {}", paired.token)))
            .is_none());
        assert!(!r.is_active(c.id));
        assert!(r.create_pairing("sam", "Laptop", &scopes, NOW).is_ok());
    }

    #[test]
    fn merging_a_person_moves_everything_or_nothing() {
        use crate::knowledge::{put, Put};
        use crate::store::{NewMemory, Store};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let mut store = Store::open(&path).unwrap();
        let mut r = Registry::open(&path).unwrap();
        let scopes = Scopes::parse_list(crate::auth::DEFAULT_PAIRED_SCOPES).unwrap();
        let owner = r.ensure_person("owner").unwrap();
        let sam = r.ensure_person("Sam").unwrap();
        let phone = r.add_client("owner", "phone", &scopes).unwrap().client.id;
        r.add_client("Sam", "pc", &scopes).unwrap();
        let memory = |store: &mut Store, owner: i64, name: &str| {
            store
                .insert(NewMemory {
                    title: name.into(),
                    body: "synthetic".into(),
                    name: Some(name.into()),
                    owner: Some(owner),
                    ..Default::default()
                })
                .unwrap()
        };
        let old = memory(&mut store, owner.id, "a");
        memory(&mut store, sam.id, "b");
        let file = |store: &mut Store, person: i64, path: &str| {
            let layer = format!("person:{person}");
            put(
                store.conn_mut(),
                &Put {
                    layer: &layer,
                    path,
                    base_seq: 0,
                    sha256: "",
                    deleted: false,
                    body: Some("eA=="),
                    device_uid: None,
                },
            )
            .unwrap()
        };
        file(&mut store, owner.id, "rules/x.md");
        file(&mut store, sam.id, "rules/y.md");

        let m = r.merge_person("owner", "Sam").unwrap();
        assert_eq!((m.machines, m.memories, m.files), (1, 1, 1));
        assert!(r.find_person("owner").is_err());
        assert_eq!(r.client_by_id(phone).unwrap().unwrap().person, "Sam");
        assert_eq!(store.get(old).unwrap().owner_person, Some(sam.id));
        let (files, _, _) = crate::knowledge::pull(store.conn(), 2, 10).unwrap();
        let moved: Vec<(&str, &str, bool)> = files
            .iter()
            .map(|f| {
                (
                    f["layer"].as_str().unwrap(),
                    f["path"].as_str().unwrap(),
                    f["deleted"].as_bool().unwrap(),
                )
            })
            .collect();
        let (old_layer, new_layer) = (format!("person:{}", owner.id), format!("person:{}", sam.id));
        assert_eq!(
            moved,
            [
                (new_layer.as_str(), "rules/x.md", false),
                (old_layer.as_str(), "rules/x.md", true)
            ],
            "the new copy and the old one's deletion both take new seqs"
        );

        // A memory name, a knowledge path or a machine name both use stops the merge whole.
        let kit = r.ensure_person("Kit").unwrap();
        memory(&mut store, kit.id, "b");
        let clash = r.merge_person("Kit", "Sam").unwrap_err().to_string();
        assert!(clash.contains("memories named b"), "{clash}");
        assert_eq!(r.find_person("Kit").unwrap().id, kit.id);
        let ivy = r.ensure_person("Ivy").unwrap();
        file(&mut store, ivy.id, "rules/X.md");
        let clash = r.merge_person("Ivy", "Sam").unwrap_err().to_string();
        assert!(clash.contains("rules/X.md"), "{clash}");
        r.add_client("Ivy", "PC", &scopes).unwrap();
        assert!(r.merge_person("Ivy", "Sam").is_err());
        assert!(r.merge_person("Sam", "sam").is_err(), "not into themselves");
    }

    #[test]
    fn announced_people_replace_only_device_rows_and_pins_survive() {
        let mut r = Registry::open_in_memory().unwrap();
        let scopes = Scopes::parse_list(crate::auth::DEFAULT_PAIRED_SCOPES).unwrap();
        let (sam, kit, ivy) = (
            r.ensure_person("Sam").unwrap().id,
            r.ensure_person("Kit").unwrap().id,
            r.ensure_person("Ivy").unwrap().id,
        );
        let pc = r.add_client("Sam", "pc", &scopes).unwrap().client.id;

        // A device announcement adds rows of source `device`, skipping the machine's own
        // person and unknown ids.
        let unknown = r.set_device_people(pc, &[kit, sam, 999]).unwrap();
        assert_eq!(unknown, vec![999]);
        assert!(r.may_act_for(pc, kit) && !r.may_act_for(pc, ivy));
        assert_eq!(
            r.acts_for(pc).unwrap(),
            vec![("Kit".into(), "device".into())]
        );

        // An `admin` row survives; the device rows are replaced whole.
        r.set_acts_for(pc, "Ivy", true).unwrap();
        r.set_device_people(pc, &[ivy]).unwrap();
        assert_eq!(
            r.acts_for(pc).unwrap(),
            vec![("Ivy".into(), "admin".into())],
            "the admin row stays and the Kit device row is gone"
        );
        assert!(r.may_act_for(pc, ivy));
        // Announcing nobody drops the device rows; the admin row stays.
        r.set_device_people(pc, &[kit]).unwrap();
        r.set_device_people(pc, &[]).unwrap();
        assert!(!r.may_act_for(pc, kit));
        assert!(r.may_act_for(pc, ivy));
        assert!(r.may_act_for(pc, sam), "its own person always");

        // The people a device shows in the list: its own person first.
        let people = r.device_people().unwrap().remove(&pc).unwrap();
        assert_eq!(
            people.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["Sam", "Ivy"]
        );

        // Allowing someone the machine had already announced turns that row into an admin one, so
        // the next announcement cannot take the grant away again.
        r.set_acts_for(pc, "Ivy", false).unwrap();
        r.set_device_people(pc, &[kit]).unwrap();
        assert_eq!(
            r.acts_for(pc).unwrap(),
            vec![("Kit".into(), "device".into())]
        );
        r.set_acts_for(pc, "Kit", true).unwrap();
        assert_eq!(
            r.acts_for(pc).unwrap(),
            vec![("Kit".into(), "admin".into())],
            "the grant became an admin one, not a second row"
        );
        r.set_device_people(pc, &[]).unwrap();
        assert!(
            r.may_act_for(pc, kit),
            "an announcement that named nobody took the admin grant away"
        );

        // A merge keeps the admin source where the machine already had a row for the person that
        // stays.
        r.set_device_people(pc, &[ivy]).unwrap();
        r.merge_person("Kit", "Ivy").unwrap();
        assert_eq!(
            r.acts_for(pc).unwrap(),
            vec![("Ivy".into(), "admin".into())],
            "the merged grant came out as the device row"
        );

        // Pins survive a reopen of the same file, and a merge drops the folded person's.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reg.db");
        {
            let mut disk = Registry::open(&path).unwrap();
            let sam = disk.ensure_person("Sam").unwrap().id;
            let pc = disk.add_client("Sam", "pc2", &scopes).unwrap().client.id;
            disk.pin_route(sam, "telegram", pc).unwrap();
            assert_eq!(disk.pinned_client(sam, "telegram").unwrap(), Some(pc));
            disk.clear_route(sam, "voice").unwrap();
            assert_eq!(disk.pinned_client(sam, "voice").unwrap(), None);
            // The AI choice and the list of models are kept apart: setting one leaves the other.
            assert_eq!(disk.voice_ai(sam).unwrap(), None);
            disk.set_voice_ai_options(sam, r#"{"options":[]}"#).unwrap();
            disk.set_voice_ai(sam, Some("model-a"), None, 7).unwrap();
        }
        let mut disk = Registry::open(&path).unwrap();
        let sam_id = disk.find_person("Sam").unwrap().id;
        assert!(
            disk.pinned_client(sam_id, "telegram").unwrap().is_some(),
            "a pin survives a reopen"
        );
        assert_eq!(
            disk.voice_ai(sam_id).unwrap(),
            Some(VoiceAiRow {
                model: Some("model-a".into()),
                effort: None,
                updated_at: 7,
                options: Some(r#"{"options":[]}"#.into()),
            }),
            "the choice and the models survive a reopen"
        );
        let kit = disk.ensure_person("Kit").unwrap().id;
        disk.pin_route(kit, "app", disk.find_client("pc2", None).unwrap().id)
            .unwrap();
        disk.set_voice_ai(kit, Some("model-b"), Some("high"), 9)
            .unwrap();
        disk.merge_person("Kit", "Sam").unwrap();
        assert_eq!(
            disk.pinned_client(kit, "app").unwrap(),
            None,
            "the folded person's pins go with them"
        );
        assert_eq!(disk.voice_ai(kit).unwrap(), None);
        assert_eq!(
            disk.voice_ai(sam_id).unwrap().unwrap().model.as_deref(),
            Some("model-a"),
            "the person that stays keeps their own choice"
        );
    }

    #[test]
    fn legacy_tokens_mirror_the_environment() {
        let a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let mut r =
            Registry::from_legacy_spec(&format!("helm:{a}, remote:{b}:ro+app"), "owner").unwrap();
        let c = r.authenticate(Some(&format!("Bearer {b}"))).unwrap();
        assert_eq!((c.name.as_str(), c.person.as_str()), ("remote", "owner"));
        assert!(c.scopes.can_read_memory() && !c.scopes.can_write_memory());
        // They cannot be revoked from the command line...
        assert!(r.revoke("remote", None).is_err());
        // ...and drop out when the environment drops them.
        let only_helm = Tokens::parse(&format!("helm:{a}")).unwrap();
        r.sync_legacy(&only_helm, "owner").unwrap();
        assert!(r.authenticate(Some(&format!("Bearer {b}"))).is_none());
        assert!(r.authenticate(Some(&format!("Bearer {a}"))).is_some());
        // The same names bring the same ids back.
        let id = r.authenticate(Some(&format!("Bearer {a}"))).unwrap().id;
        r.sync_legacy(&only_helm, "owner").unwrap();
        assert_eq!(r.authenticate(Some(&format!("Bearer {a}"))).unwrap().id, id);
    }
}
