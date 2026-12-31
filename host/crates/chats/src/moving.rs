//! Moving a chat to another PC: packing it up, setting it up on the other side, and letting go.
//!
//! The PC that takes the chat does the work, and the PC that has it lets go last:
//!
//! 1. [`pack`] on the old PC: the chat's rows as a [`Parcel`], and the files it names.
//! 2. The new PC copies all of it into a folder of its own and [`check`]s it. Nothing shows yet.
//! 3. [`let_go`] on the old PC: refused when anything was written since the parcel was made, so
//!    the chat never goes with a message missing. Its files are kept aside for
//!    [`KEEP_ASIDE_MS`], and a repeat of the same request is answered again.
//! 4. [`unpack`] on the new PC. The files stay in its folder until this is done, so a stop in
//!    between is finished at the next start.
//!
//! A chat moves with every session of its roll-over stack and with its side chats, under the same
//! ids, so links, nesting and pins still find it. Message rows get new ids on the new PC;
//! `chat_moved_rows` keeps the old ones ([`row_here`]).
//!
//! The session log is the whole history: the message rows are projected from it again. Claude
//! Code's own session file goes along when it is found, so the chat resumes with its context;
//! without it the next prompt carries the conversation as text.
//!
//! What stays behind: approvals given on the old PC, its open panel tabs and its pinned pages,
//! which are all about that PC, and the schedules that send to the chat, which [`Look`] counts.
//!
//! What does not go at all: a chat that belongs to this PC ([`PcTies`]), one whose owner the new
//! PC does not know ([`owner_here`]), and for now one that works or waits for something.
//!
//! The devices crate carries the parcel between the PCs and keeps the taking side's record of how
//! far it got. [`look`] says beforehand whether the chat is at rest and where it works, [`went`]
//! whether a move has already happened, and [`left`] and [`landed`] tell the window.

use crate::archive::Refusal;
use crate::session_log::{self, ClaudeBinding};
use crate::store::{self, Boards};
use crate::types::ChatStatus;
use base64::Engine;
use helm_core::db::Database;
use helm_ipc::OpCtx;
use rusqlite::types::ValueRef;
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The parcel's own version: a PC refuses one it does not know.
pub const FORMAT: u32 = 1;
/// How long the old PC keeps the files of a chat that moved away.
pub const KEEP_ASIDE_MS: i64 = 30 * 24 * 3600 * 1000;
/// The most a chat may weigh in all.
pub const MAX_BYTES: u64 = 1024 * 1024 * 1024;
/// Claude Code shortens the folder names of longer paths in a way of its own.
const MAX_CLAUDE_FOLDER: usize = 200;

const BY_CHAT: &str = "chat_id = ?1";
const BY_SUBMISSION: &str = "submission_id IN (SELECT id FROM submissions WHERE chat_id = ?1)";

/// The tables that go with a chat, with the rows that are its own. A table one of the two PCs
/// does not have is left out, and so is a column — and so is a table that holds no rows per chat
/// (`picture_last_count` counts for the whole PC, not for a chat).
const TABLES: &[(&str, &str)] = &[
    ("submissions", BY_CHAT),
    ("submission_meta", BY_SUBMISSION),
    ("submission_sender", BY_SUBMISSION),
    ("runs", BY_CHAT),
    ("chat_titles", BY_CHAT),
    ("chat_succession", BY_CHAT),
    ("chat_summary", BY_CHAT),
    ("chat_completions", BY_CHAT),
    ("chat_mutes", BY_CHAT),
    ("chat_tags", BY_CHAT),
    ("chat_attention", BY_CHAT),
    ("chat_triage", BY_CHAT),
    ("chat_flags", BY_CHAT),
    ("chat_card_answers", BY_CHAT),
    ("chat_failures", BY_CHAT),
    ("chat_limit_moves", BY_CHAT),
    ("chat_attachments", BY_CHAT),
    ("chat_attachment_refs", BY_CHAT),
    ("chat_start_sizes", BY_CHAT),
    ("chat_verbosity", BY_CHAT),
    ("chat_gather_modes", BY_CHAT),
    ("chat_startup", BY_CHAT),
    ("chat_startup_sent", BY_CHAT),
    ("unread_marks", BY_CHAT),
    ("fork_carry", BY_CHAT),
    ("chat_folder_changes", BY_CHAT),
    ("chat_channels", BY_CHAT),
    ("shown_galleries", BY_CHAT),
    ("shown_images", BY_CHAT),
    ("shown_files", BY_CHAT),
    ("option_boards", BY_CHAT),
    ("picture_counts", BY_CHAT),
    ("picture_last_count", BY_CHAT),
    ("picture_picks", BY_CHAT),
    ("picture_variations", BY_CHAT),
    ("item_chat_links", BY_CHAT),
    ("review_comments", BY_CHAT),
    ("es_chat", BY_CHAT),
    ("panel_context", BY_CHAT),
    ("chat_turn_usage", BY_CHAT),
];

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_moved_rows (
             chat_id     TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
             row_id      INTEGER NOT NULL,
             source_key  TEXT NOT NULL,
             PRIMARY KEY (chat_id, row_id)
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS chat_moves_out (
             move_id    TEXT PRIMARY KEY,
             chat_id    TEXT NOT NULL,
             to_device  TEXT NOT NULL,
             moved_at   INTEGER NOT NULL
         );",
    )
}

/// The columns of a chat's row that say how it is shown or what it is doing: a change to one of
/// them alone does not make a copy out of date.
const PASSING: &[&str] = &[
    "status",
    "error",
    "updated_at",
    "draft_revision",
    "position",
    "scroll_anchor",
    "sidebar_state",
];

/// How a chat was when it was packed: how far its history went, and what else was written down.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mark {
    pub chat_id: String,
    pub entries: usize,
    pub last_entry: Option<String>,
    /// A digest of its row, without [`PASSING`], and of who it is shown to.
    pub row: String,
}

/// Someone a chat belongs to or is shown to: the profile's name, and the hub person it is
/// linked to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Person {
    pub id: Option<String>,
    pub name: String,
}

/// One chat of a parcel.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Carried {
    pub mark: Mark,
    /// The `chats` row.
    pub row: Map<String, Value>,
    pub tables: BTreeMap<String, Vec<Map<String, Value>>>,
    /// The parent it is nested under, on whichever PC that runs.
    pub parent: Option<String>,
    pub owner: Person,
    pub shared_with: Vec<Person>,
    /// Message row ids on the old PC and those from before it came there, with the key each row
    /// has on every PC.
    pub message_ids: Vec<(i64, String)>,
    pub binding: Option<ClaudeBinding>,
}

/// One file of a parcel: where it goes, under the profile or (`claude/`) to Claude Code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub rel: String,
    pub bytes: u64,
}

/// Where the chat worked, for the new PC to find the same place.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    /// The task board's own id for the board, the same on every PC.
    pub board: Option<String>,
    pub board_name: Option<String>,
    pub folder_name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Parcel {
    pub format: u32,
    pub chat_id: String,
    pub title: String,
    pub place: Place,
    /// Oldest session first, then side chats.
    pub chats: Vec<Carried>,
    pub files: Vec<Item>,
}

impl Parcel {
    pub fn marks(&self) -> Vec<Mark> {
        self.chats.iter().map(|c| c.mark.clone()).collect()
    }
}

fn refuse(msg: impl Into<String>) -> Refusal {
    Refusal::new("refused", msg)
}

fn too_large() -> Refusal {
    refuse(format!(
        "This chat and its files are larger than {} GB, the most that can move. Start a new chat on the other PC and carry on there.",
        MAX_BYTES >> 30
    ))
}

fn internal(e: impl std::fmt::Display) -> Refusal {
    Refusal::new("internal", format!("The chat could not be moved: {e}"))
}

fn is_uuid(s: &str) -> bool {
    uuid::Uuid::parse_str(s).is_ok_and(|u| u.to_string() == s)
}

/// The folder Claude Code keeps the sessions of `cwd` in, under its `projects` folder. `None` for
/// a path it would shorten.
pub(crate) fn claude_folder(cwd: &str) -> Option<String> {
    let cwd = cwd.strip_prefix(r"\\?\").unwrap_or(cwd);
    let name: String = cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    (!name.is_empty() && name.len() <= MAX_CLAUDE_FOLDER).then_some(name)
}

/// The columns a table has here; empty when there is no such table.
fn columns(tx: &Transaction<'_>, table: &str) -> rusqlite::Result<HashSet<String>> {
    let mut q = tx.prepare("SELECT name FROM pragma_table_info(?1)")?;
    let rows = q.query_map([table], |r| r.get(0))?;
    rows.collect()
}

fn to_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
        ValueRef::Blob(b) => {
            json!({ "base64": base64::engine::general_purpose::STANDARD.encode(b) })
        }
    }
}

fn to_sql(v: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as Sql;
    match v {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer((*b).into()),
        Value::Number(n) => n
            .as_i64()
            .map(Sql::Integer)
            .unwrap_or_else(|| Sql::Real(n.as_f64().unwrap_or_default())),
        Value::String(s) => Sql::Text(s.clone()),
        other => other["base64"]
            .as_str()
            .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
            .map_or(Sql::Null, Sql::Blob),
    }
}

fn read_rows(
    tx: &Transaction<'_>,
    table: &str,
    which: &str,
    chat_id: &str,
) -> rusqlite::Result<Vec<Map<String, Value>>> {
    let mut q = tx.prepare(&format!("SELECT * FROM {table} WHERE {which}"))?;
    let names: Vec<String> = q.column_names().iter().map(|s| (*s).to_owned()).collect();
    let rows = q.query_map([chat_id], |r| {
        names
            .iter()
            .enumerate()
            .map(|(i, n)| Ok((n.clone(), to_json(r.get_ref(i)?))))
            .collect()
    })?;
    rows.collect()
}

fn insert_row(
    tx: &Transaction<'_>,
    table: &str,
    have: &HashSet<String>,
    row: &Map<String, Value>,
) -> rusqlite::Result<()> {
    // A number the old database counted up itself means nothing here.
    let cells: Vec<(&String, &Value)> = row
        .iter()
        .filter(|(k, v)| have.contains(*k) && !(*k == "id" && v.is_i64()))
        .collect();
    let names: Vec<&str> = cells.iter().map(|(k, _)| k.as_str()).collect();
    let marks: Vec<String> = (1..=cells.len()).map(|i| format!("?{i}")).collect();
    tx.execute(
        &format!(
            "INSERT OR REPLACE INTO {table}({}) VALUES ({})",
            names.join(", "),
            marks.join(", ")
        ),
        rusqlite::params_from_iter(cells.iter().map(|(_, v)| to_sql(v))),
    )?;
    Ok(())
}

/// The profiles table belongs to the profiles crate; a database without it links nobody.
fn person_of(tx: &Transaction<'_>, profile: &str) -> Person {
    tx.query_row(
        "SELECT hub_person_id, name FROM profiles WHERE id = ?1",
        [profile],
        |r| {
            Ok(Person {
                id: r.get(0)?,
                name: r.get(1)?,
            })
        },
    )
    .unwrap_or_default()
}

fn owner_of(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<Person> {
    let profile: String = tx.query_row(
        "SELECT profile_id FROM chats WHERE id = ?1",
        [chat_id],
        |r| r.get(0),
    )?;
    Ok(person_of(tx, &profile))
}

fn shared_with(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<Vec<Person>> {
    let mut q =
        tx.prepare("SELECT profile_id FROM chat_shares WHERE chat_id = ?1 ORDER BY profile_id")?;
    let rows = q.query_map([chat_id], |r| r.get::<_, String>(0))?;
    rows.map(|p| Ok(person_of(tx, &p?))).collect()
}

/// The profile on this PC, called `here`, that a chat of `owner` belongs to. A chat never lands
/// under another person's: refused when there is none.
pub fn owner_here(tx: &Transaction<'_>, owner: &Person, here: &str) -> Result<String, Refusal> {
    let Some(id) = &owner.id else {
        return Err(refuse(format!(
            "This chat's profile is not linked to a person on the hub, so {here} cannot tell whose it is."
        )));
    };
    profile_of(tx, id).ok_or_else(|| {
        refuse(format!(
            "{} has no profile on {here}. Add it there, then try again.",
            owner.name
        ))
    })
}

/// Whether someone the chat is shown to can see it on this PC too.
pub fn is_here(tx: &Transaction<'_>, who: &Person) -> bool {
    who.id.as_ref().is_some_and(|p| profile_of(tx, p).is_some())
}

fn profile_of(tx: &Transaction<'_>, person: &str) -> Option<String> {
    tx.query_row(
        "SELECT id FROM profiles WHERE hub_person_id = ?1",
        [person],
        |r| r.get(0),
    )
    .ok()
}

/// Every chat that goes when `chat_id` moves: its stack oldest first, then their side chats.
fn members(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<Vec<String>> {
    let stack: Option<Option<String>> = tx
        .query_row("SELECT stack_id FROM chats WHERE id = ?1", [chat_id], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(stack) = stack else {
        return Ok(Vec::new());
    };
    let mut q = tx.prepare(
        "WITH s AS (SELECT id, created_at FROM chats
                    WHERE id = ?1 OR (?2 IS NOT NULL AND stack_id = ?2))
         SELECT id, 0, created_at FROM s
         UNION SELECT c.id, 1, c.created_at FROM chats c
             WHERE c.side_source_id IN (SELECT id FROM s) AND c.id NOT IN (SELECT id FROM s)
         ORDER BY 2, 3, 1",
    )?;
    let rows = q.query_map(params![chat_id, stack], |r| r.get(0))?;
    rows.collect()
}

/// Why the chat cannot go this minute, for the caller to try again: `busy`.
fn not_now(tx: &Transaction<'_>, chats: &[String]) -> rusqlite::Result<Option<Refusal>> {
    let waits = crate::triage::has_waits(tx)?;
    for id in chats {
        let (status, waiting): (String, bool) = tx.query_row(
            "SELECT status, EXISTS(SELECT 1 FROM submissions s WHERE s.chat_id = c.id
                 AND s.state IN ('saved', 'dispatching', 'accepted'))
                 OR EXISTS(SELECT 1 FROM pending_edits e WHERE e.chat_id = c.id)
             FROM chats c WHERE c.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if waiting || ChatStatus::parse(&status).is_busy() {
            return Ok(Some(busy()));
        }
        // A wait is about this PC and goes with the row: the chat would never be woken.
        let owed = waits
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_waits WHERE chat_id = ?1
                     AND (state = 'open' OR (state = 'fired' AND delivered = 0)))",
                [id],
                |r| r.get(0),
            )?;
        if owed {
            return Ok(Some(Refusal::new(
                "busy",
                "This chat is waiting for something on this PC. Move it when that has come, or cancel the wait.",
            )));
        }
    }
    Ok(None)
}

/// The chat is working, or a message is on its way to it.
pub fn busy() -> Refusal {
    Refusal::new(
        "busy",
        "This chat is working. Move it when its turn has ended.",
    )
}

/// Whether one of the chats runs something its worker started: at rest in the database, but
/// closing the worker would end it.
pub fn holds_work(ctx: &OpCtx, chats: &[String]) -> bool {
    ctx.services
        .get::<crate::runtime::ChatRuntime>()
        .is_some_and(|rt| chats.iter().any(|id| rt.holds_live_work(id)))
}

/// What keeps a chat on this PC, for the crate that knows: the hub sends a channel's messages here,
/// and what such a chat may do hangs on where it runs. Asked outside any transaction.
pub trait PcTies: Send + Sync {
    /// Why these chats, which go together, stay on this PC.
    fn stays(&self, chats: &[String]) -> Option<String>;

    /// Why this chat works in its own folder and no other.
    fn keeps_folder(&self, chat_id: &str) -> Option<String>;

    /// Whether `cwd` is one of Helm's own channel folders, whose chats' limits hang on it.
    fn own_folder(&self, _cwd: &str) -> bool {
        false
    }
}

/// The service wrapper for [`PcTies`]. Without one every chat may go.
pub struct Ties(pub Arc<dyn PcTies>);

/// What a PC says of a chat that can move.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Look {
    pub title: String,
    pub place: Place,
    /// Whose the chats are that go, and who else they are shown to.
    pub owners: Vec<Person>,
    pub shared_with: Vec<Person>,
    /// How many schedules send to it: they stay, and stop.
    pub schedules: i64,
}

/// The schedules that send to one of `chats`. Their table belongs to another crate; a database
/// without it has none.
fn schedules(tx: &Transaction<'_>, chats: &[String]) -> rusqlite::Result<i64> {
    if columns(tx, "schedules")?.is_empty() {
        return Ok(0);
    }
    let mut q = tx.prepare(
        "SELECT COUNT(*) FROM schedules
         WHERE state = 'active' AND definition ->> '$.chatId' = ?1
           AND COALESCE(definition ->> '$.destination', 'chat') = 'chat'
           AND (COALESCE(definition ->> '$.kind', 'prompt') = 'prompt'
                OR (definition ->> '$.kind' = 'script' AND trim(definition ->> '$.message') <> ''))",
    )?;
    let mut n = 0;
    for id in chats {
        n += q.query_row([id], |r| r.get::<_, i64>(0))?;
    }
    Ok(n)
}

/// What the other PC needs to know before the chat goes, or why it cannot.
pub fn look(ctx: &OpCtx, db: &Database, chat_id: &str) -> Result<Look, Refusal> {
    let seen = db
        .snapshot(|tx| {
            let ids = members(tx, chat_id)?;
            if ids.is_empty() {
                return Ok(None);
            }
            let (title, beside): (String, Option<String>) = tx.query_row(
                "SELECT c.title, s.title FROM chats c LEFT JOIN chats s ON s.id = c.side_source_id
                 WHERE c.id = ?1",
                [chat_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if let Some(source) = beside {
                return Ok(Some(Err(refuse(format!(
                    "This is a side chat of “{source}” and moves with it. Move that chat instead."
                )))));
            }
            let (mut owners, mut shared) = (Vec::new(), Vec::new());
            for id in &ids {
                owners.push(owner_of(tx, id)?);
                shared.extend(shared_with(tx, id)?);
            }
            for people in [&mut owners, &mut shared] {
                let mut seen = HashSet::new();
                people.retain(|p| seen.insert((p.id.clone(), p.name.clone())));
            }
            let look = Look {
                title,
                place: place(tx, chat_id)?,
                owners,
                shared_with: shared,
                schedules: schedules(tx, &ids)?,
            };
            let wait = not_now(tx, &ids)?;
            Ok::<_, rusqlite::Error>(Some(Ok((look, ids, wait))))
        })
        .map_err(internal)?;
    let (look, ids, wait) =
        seen.unwrap_or_else(|| Err(Refusal::new("not_found", "That chat does not exist.")))?;
    if let Some(why) = ctx.services.get::<Ties>().and_then(|t| t.0.stays(&ids)) {
        return Err(refuse(why));
    }
    if let Some(r) = wait {
        return Err(r);
    }
    if holds_work(ctx, &ids) {
        return Err(busy());
    }
    Ok(look)
}

/// Claude Code's `projects` folder on this PC. A debug build may name another one for its tests.
pub fn claude_projects() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("HELM_TEST_CLAUDE_PROJECTS") {
        return Some(PathBuf::from(p));
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    Some(PathBuf::from(home).join(".claude").join("projects"))
}

/// How far the chat's log goes. Its row is [`digest`]'s.
fn mark(sessions: &Path, chat_id: &str) -> Result<Mark, Refusal> {
    let path = session_log::log_path(sessions, chat_id);
    let entries = if path.exists() {
        session_log::read(&path).map_err(internal)?.entries
    } else {
        Vec::new()
    };
    Ok(Mark {
        chat_id: chat_id.to_owned(),
        entries: entries.len(),
        last_entry: entries
            .last()
            .and_then(|e| e.get("id").and_then(Value::as_str))
            .map(str::to_owned),
        row: String::new(),
    })
}

fn digest(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<String> {
    let mut row = read_rows(tx, "chats", "id = ?1", chat_id)?;
    for r in &mut row {
        r.retain(|k, _| !PASSING.contains(&k.as_str()));
    }
    let shares = read_rows(
        tx,
        "chat_shares",
        "chat_id = ?1 ORDER BY profile_id",
        chat_id,
    )?;
    Ok(helm_core::sha256_hex(
        json!([row, shares]).to_string().as_bytes(),
    ))
}

/// The chat ready to go, with the path of each file in the parcel's order. `claude` is Claude
/// Code's `projects` folder. Whether it may go at all is [`look`]'s to say, first.
pub fn pack(
    db: &Database,
    root: &Path,
    claude: Option<&Path>,
    chat_id: &str,
) -> Result<(Parcel, Vec<PathBuf>), Refusal> {
    let sessions = root.join("sessions");
    let attachments = root.join("attachments");
    let ids = db.snapshot(|tx| members(tx, chat_id)).map_err(internal)?;
    if ids.is_empty() {
        return Err(Refusal::new("not_found", "That chat does not exist."));
    }
    // The marks are read before the rows: what is written in between shows at `let_go`.
    let marks = ids
        .iter()
        .map(|id| mark(&sessions, id))
        .collect::<Result<Vec<_>, _>>()?;
    let read = db
        .snapshot(|tx| {
            if let Some(r) = not_now(tx, &ids)? {
                return Ok(Err(r));
            }
            let mut chats = Vec::new();
            for (id, mut mark) in ids.iter().zip(marks) {
                let Some(row) = read_rows(tx, "chats", "id = ?1", id)?.pop() else {
                    return Ok(Err(busy()));
                };
                mark.row = digest(tx, id)?;
                let mut tables = BTreeMap::new();
                for (table, which) in TABLES {
                    let have = columns(tx, table)?;
                    if have.is_empty() {
                        continue;
                    }
                    // A table that holds no rows per chat (or per submission) is not this chat's
                    // to carry, and neither is one whose shape has changed since.
                    let selector = if *which == BY_SUBMISSION {
                        "submission_id"
                    } else {
                        "chat_id"
                    };
                    if !have.contains(selector) {
                        continue;
                    }
                    let rows = read_rows(tx, table, which, id)?;
                    if !rows.is_empty() {
                        tables.insert((*table).to_owned(), rows);
                    }
                }
                let elsewhere: Option<String> = tx
                    .query_row(
                        "SELECT parent_chat_id FROM chat_parents_elsewhere WHERE chat_id = ?1",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()?;
                // Its own rows last: where an old id is also one of theirs, theirs counts.
                let message_ids = tx
                    .prepare(
                        "SELECT row_id, source_key, 0 AS own FROM chat_moved_rows WHERE chat_id = ?1
                         UNION ALL SELECT id, source_key, 1 FROM messages WHERE chat_id = ?1
                         ORDER BY own, 1",
                    )?
                    .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                chats.push(Carried {
                    mark,
                    parent: row["parent_chat_id"]
                        .as_str()
                        .map(str::to_owned)
                        .or(elsewhere),
                    owner: owner_of(tx, id)?,
                    shared_with: shared_with(tx, id)?,
                    message_ids,
                    binding: ClaudeBinding::load(&sessions, id),
                    row,
                    tables,
                });
            }
            Ok::<_, rusqlite::Error>(Ok((chats, place(tx, chat_id)?)))
        })
        .map_err(internal)?;
    let (chats, place) = read?;

    let mut files = Vec::new();
    let mut paths = Vec::new();
    let mut add = |rel: String, path: PathBuf| {
        if let Ok(m) = std::fs::metadata(&path) {
            if m.is_file() {
                files.push(Item {
                    rel,
                    bytes: m.len(),
                });
                paths.push(path);
            }
        }
    };
    for c in &chats {
        let id = &c.mark.chat_id;
        for ext in ["jsonl", "jsonl.torn"] {
            let name = format!("{id}.{ext}");
            add(format!("sessions/{name}"), sessions.join(&name));
        }
        for row in c.tables.get("chat_attachments").into_iter().flatten() {
            if let Some(a) = row["id"].as_str() {
                add(format!("attachments/{a}"), attachments.join(a));
            }
        }
        for row in c.tables.get("chat_attachment_refs").into_iter().flatten() {
            let (Some(a), Some(target)) = (row["id"].as_str(), row["target"].as_str()) else {
                continue;
            };
            let name = Path::new(target).file_name().and_then(|n| n.to_str());
            if let (Some(folder), Some(name)) = (
                crate::attachments::saved_folder(a, target, &attachments),
                name,
            ) {
                add(format!("{folder}/{name}"), PathBuf::from(target));
            }
        }
        // Only the newest session runs again, and a fork that has not run yet needs its source's.
        let newest = c.row.get("next_session_id").is_none_or(Value::is_null);
        if let (Some(claude), Some(b), true) = (claude, &c.binding, newest) {
            for native in [&b.native_session_id, &b.fork_of].into_iter().flatten() {
                if let Some(path) = claude_file(claude, &b.cwd, native) {
                    add(format!("claude/{native}.jsonl"), path);
                }
            }
        }
    }
    if files.iter().map(|f| f.bytes).sum::<u64>() > MAX_BYTES {
        return Err(too_large());
    }
    let title = chats
        .iter()
        .find(|c| c.mark.chat_id == chat_id)
        .and_then(|c| c.row["title"].as_str())
        .unwrap_or_default()
        .to_owned();
    let parcel = Parcel {
        format: FORMAT,
        chat_id: chat_id.to_owned(),
        title,
        place,
        chats,
        files,
    };
    Ok((parcel, paths))
}

fn claude_file(claude: &Path, cwd: &str, native: &str) -> Option<PathBuf> {
    if !is_uuid(native) {
        return None;
    }
    let path = claude
        .join(claude_folder(cwd)?)
        .join(format!("{native}.jsonl"));
    path.is_file().then_some(path)
}

fn place(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<Place> {
    let folder_name = tx.query_row(
        "SELECT p.name FROM chats c JOIN projects p ON p.id = c.project_id WHERE c.id = ?1",
        [chat_id],
        |r| r.get(0),
    )?;
    // Boards belong to the projects crate; a database without them has none.
    let board: Option<(Option<String>, String)> = tx
        .query_row(
            "SELECT b.board_project_id, p.name FROM chat_groups g
             JOIN projects p ON p.id = g.project_id
             LEFT JOIN board_projects b ON b.project_id = p.id WHERE g.chat_id = ?1",
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    let (board, board_name) = board.map_or((None, None), |(id, name)| (id, Some(name)));
    Ok(Place {
        board,
        board_name,
        folder_name,
    })
}

/// Whether a parcel names only files a moved chat may bring, each once.
fn names_are_safe(parcel: &Parcel) -> bool {
    let mut seen = HashSet::new();
    let own: HashSet<&str> = parcel
        .chats
        .iter()
        .map(|c| c.mark.chat_id.as_str())
        .collect();
    own.iter().all(|id| is_uuid(id))
        && parcel.files.iter().all(|f| {
            let parts: Vec<&str> = f.rel.split('/').collect();
            let fits = match parts.as_slice() {
                ["sessions", name] => [".jsonl", ".jsonl.torn"]
                    .iter()
                    .any(|e| name.strip_suffix(e).is_some_and(|id| own.contains(id))),
                ["claude", name] => name.strip_suffix(".jsonl").is_some_and(is_uuid),
                ["attachments", id] => is_uuid(id),
                ["attachments", id, name] => {
                    is_uuid(id) && crate::attachments::safe_file_name(name) == *name
                }
                _ => false,
            };
            fits && seen.insert(f.rel.to_lowercase())
        })
}

/// Before anything is copied: a parcel this build understands, with nothing out of place.
pub fn accept(parcel: &Parcel) -> Result<(), Refusal> {
    if parcel.format != FORMAT {
        return Err(refuse("Update Helm on both PCs, then move the chat again."));
    }
    if !names_are_safe(parcel)
        || !parcel
            .chats
            .iter()
            .any(|c| c.mark.chat_id == parcel.chat_id)
    {
        return Err(internal("the other PC sent something unexpected"));
    }
    if parcel.files.iter().map(|f| f.bytes).sum::<u64>() > MAX_BYTES {
        return Err(too_large());
    }
    Ok(())
}

/// The copy in `dir` is whole: every file its full size, every history up to its mark.
pub fn check(parcel: &Parcel, dir: &Path) -> Result<(), Refusal> {
    for f in &parcel.files {
        if std::fs::metadata(dir.join(&f.rel)).map(|m| m.len()).ok() != Some(f.bytes) {
            return Err(internal("a file did not arrive whole"));
        }
    }
    for c in &parcel.chats {
        let came = mark(&dir.join("sessions"), &c.mark.chat_id)?;
        if (came.entries, &came.last_entry) != (c.mark.entries, &c.mark.last_entry) {
            return Err(internal("its history did not arrive whole"));
        }
    }
    Ok(())
}

/// The old PC's last step. Refused as `busy` while the chat works or waits, and as `changed` when
/// it is no longer as it was when the parcel was made. Returns the chats that left; empty for a repeat.
pub fn let_go(
    db: &Database,
    root: &Path,
    move_id: &str,
    chat_id: &str,
    marks: &[Mark],
    to_device: &str,
) -> Result<Vec<String>, Refusal> {
    let sessions = root.join("sessions");
    let now = helm_core::now_ms();
    let r = db
        .write(|tx| {
            let done: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_moves_out WHERE move_id = ?1)",
                [move_id],
                |r| r.get(0),
            )?;
            if done {
                return Ok(Ok(Vec::new()));
            }
            let ids = members(tx, chat_id)?;
            if ids.is_empty() {
                return Ok(Err(Refusal::new("not_found", "That chat does not exist.")));
            }
            if let Some(r) = not_now(tx, &ids)? {
                return Ok(Err(r));
            }
            // Under the write lock nothing can start a turn, so the logs stand still.
            let mut now_at = Vec::new();
            for id in &ids {
                match mark(&sessions, id) {
                    Ok(m) => now_at.push(Mark {
                        row: digest(tx, id)?,
                        ..m
                    }),
                    Err(e) => return Ok(Err(e)),
                }
            }
            if now_at != marks {
                return Ok(Err(Refusal::new(
                    "changed",
                    "The chat went on while it was being copied.",
                )));
            }
            // Its files go aside before the rows: a failure here leaves the chat as it was.
            if let Err(e) = keep_aside(tx, root, move_id, &ids) {
                return Ok(Err(internal(e)));
            }
            for id in &ids {
                // Chats of this PC nested under it stay nested, now under a chat elsewhere.
                tx.execute(
                    "INSERT OR REPLACE INTO chat_parents_elsewhere(chat_id, parent_chat_id)
                     SELECT id, ?1 FROM chats WHERE parent_chat_id = ?1",
                    [id],
                )?;
            }
            for id in &ids {
                tx.execute("DELETE FROM chats WHERE id = ?1", [id])?;
            }
            tx.execute(
                "INSERT INTO chat_moves_out(move_id, chat_id, to_device, moved_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![move_id, chat_id, to_device, now],
            )?;
            Ok::<_, rusqlite::Error>(Ok(ids))
        })
        .map_err(internal)?;
    let gone = r?;
    for id in &gone {
        // The copies aside are whole, so these are spare. A file still held open stays; nothing
        // reads the log of a chat that is not here.
        for name in [
            format!("{id}.jsonl"),
            format!("{id}.jsonl.torn"),
            format!("{id}.claude.json"),
        ] {
            let _ = std::fs::remove_file(sessions.join(name));
        }
    }
    Ok(gone)
}

/// Whether this move has happened: the chat went to `to_device`, whatever came of the answer.
pub fn went(db: &Database, move_id: &str, to_device: &str) -> Result<bool, Refusal> {
    db.snapshot(|tx| {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_moves_out WHERE move_id = ?1 AND to_device = ?2)",
            [move_id, to_device],
            |r| r.get(0),
        )
    })
    .map_err(internal)
}

/// The window's news on the old PC, once [`let_go`] has returned `chats`; their workers close.
pub fn left(ctx: &OpCtx, db: &Database, chats: &[String]) {
    for id in chats {
        crate::manage::after_delete(ctx, db, id);
    }
}

/// The window's news on the new PC, once [`unpack`] has returned `chats`.
pub fn landed(ctx: &OpCtx, chats: &[String]) {
    for id in chats {
        if let Err(e) = crate::manage::changed(ctx, id) {
            log::warn!("chat {id}: moved here, but not announced: {}", e.message);
        }
    }
}

fn aside(root: &Path) -> PathBuf {
    root.join("moved-away")
}

/// Copy a leaving chat's files to `moved-away/<move id>/`: a link where the disk allows, so it
/// takes no time or room. The attachments themselves are cleared by the usual sweep.
fn keep_aside(
    tx: &Transaction<'_>,
    root: &Path,
    move_id: &str,
    ids: &[String],
) -> std::io::Result<()> {
    if !is_uuid(move_id) {
        return Err(std::io::Error::other("not a move"));
    }
    let to = aside(root).join(move_id);
    helm_core::privfs::create_private_dir_all(&to)?;
    let mut keep: Vec<(PathBuf, String)> = Vec::new();
    for id in ids {
        for ext in ["jsonl", "jsonl.torn", "claude.json"] {
            let name = format!("{id}.{ext}");
            keep.push((root.join("sessions").join(&name), name));
        }
        let images: Vec<String> = tx
            .prepare("SELECT id FROM chat_attachments WHERE chat_id = ?1")
            .and_then(|mut q| q.query_map([id], |r| r.get(0))?.collect())
            .map_err(std::io::Error::other)?;
        for a in images {
            keep.push((root.join("attachments").join(&a), a));
        }
    }
    for (from, name) in keep {
        let dest = to.join(name);
        if !from.is_file() || dest.exists() {
            continue;
        }
        std::fs::hard_link(&from, &dest).or_else(|_| std::fs::copy(&from, &dest).map(|_| ()))?;
    }
    Ok(())
}

/// Clear what has been kept aside long enough. Run at start-up.
pub fn drop_old(db: &Database, root: &Path) {
    let old: Vec<String> = db
        .snapshot(|tx| {
            tx.prepare("SELECT move_id FROM chat_moves_out WHERE moved_at < ?1")?
                .query_map([helm_core::now_ms() - KEEP_ASIDE_MS], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()
        })
        .unwrap_or_default();
    for id in old.iter().filter(|id| is_uuid(id)) {
        let dir = aside(root).join(id);
        if dir.exists() {
            if let Err(e) = std::fs::remove_dir_all(&dir) {
                log::warn!("a moved chat's old files stay for now: {e}");
            }
        }
    }
}

/// Where the chat goes on this PC.
#[derive(Clone, Debug)]
pub struct Landing {
    pub cwd: String,
    /// The board here to show it under, when it was on one.
    pub board: Option<String>,
    /// This PC's device id and name, and the name of the PC it comes from.
    pub device: String,
    pub name: String,
    pub from_name: String,
}

/// Set the chat up here from its checked copy in `dir`. Safe to run again after a stop: a chat
/// that is already here is left as it is. `forget` clears what this PC held of the chat as
/// another PC's, in the same step. Returns the chats, for their news.
#[allow(clippy::too_many_arguments)]
pub fn unpack(
    db: &Database,
    root: &Path,
    claude: Option<&Path>,
    parcel: &Parcel,
    dir: &Path,
    to: &Landing,
    boards: &Boards,
    revision: i64,
    forget: &dyn Fn(&Transaction<'_>, &str) -> rusqlite::Result<()>,
) -> Result<Vec<String>, Refusal> {
    accept(parcel)?;
    let sessions = root.join("sessions");
    let attachments = root.join("attachments");
    let ids: Vec<String> = parcel
        .chats
        .iter()
        .map(|c| c.mark.chat_id.clone())
        .collect();
    let (here, owners) = db
        .snapshot(|tx| {
            let here: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM chats WHERE id = ?1)",
                [&parcel.chat_id],
                |r| r.get(0),
            )?;
            let owners: Result<Vec<_>, _> = parcel
                .chats
                .iter()
                .map(|c| owner_here(tx, &c.owner, &to.name))
                .collect();
            Ok::<_, rusqlite::Error>((here, owners))
        })
        .map_err(internal)?;
    if here {
        return Ok(ids);
    }
    let owners = owners?;
    let mut resumes = HashSet::new();
    for f in &parcel.files {
        let from = dir.join(&f.rel);
        let dest = match f.rel.strip_prefix("claude/") {
            Some(name) => {
                let Some(folder) = claude.zip(claude_folder(&to.cwd)).map(|(c, f)| c.join(f))
                else {
                    continue;
                };
                resumes.insert(name.trim_end_matches(".jsonl").to_owned());
                folder.join(name)
            }
            None => root.join(&f.rel),
        };
        place_file(&from, &dest).map_err(internal)?;
    }
    for c in &parcel.chats {
        // A session Claude Code cannot be given here is started afresh, from the text below.
        let path = session_log::binding_path(&sessions, &c.mark.chat_id);
        let known = |s: &Option<String>| s.as_ref().is_none_or(|s| resumes.contains(s));
        match &c.binding {
            Some(b)
                if (b.native_session_id.is_some() || b.fork_of.is_some())
                    && known(&b.native_session_id)
                    && known(&b.fork_of) =>
            {
                ClaudeBinding {
                    cwd: to.cwd.clone(),
                    ..b.clone()
                }
                .save(&sessions, &c.mark.chat_id)
                .map_err(internal)?;
            }
            _ => {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    db.write(|tx| {
        let folder = store::upsert_folder_project(tx, &to.cwd, helm_core::now_ms())?;
        let have = columns(tx, "chats")?;
        for (c, owner) in parcel.chats.iter().zip(&owners) {
            forget(tx, &c.mark.chat_id)?;
            let mut row = c.row.clone();
            row.insert("project_id".into(), json!(folder));
            for k in ["parent_chat_id", "position", "scroll_anchor", "error"] {
                row.insert(k.into(), Value::Null);
            }
            // The identity columns are set below, after the insert has filled in its defaults.
            row.remove("profile_id");
            row.remove("host_device_id");
            // `chats.id` is text, so it is kept.
            insert_row(tx, "chats", &have, &row)?;
            tx.execute(
                "UPDATE chats SET host_device_id = ?2, profile_id = ?3 WHERE id = ?1",
                params![c.mark.chat_id, to.device, owner],
            )?;
            for person in c.shared_with.iter().filter_map(|p| p.id.as_deref()) {
                if let Some(p) = profile_of(tx, person) {
                    tx.execute(
                        "INSERT OR IGNORE INTO chat_shares(chat_id, profile_id) VALUES (?1, ?2)",
                        [&c.mark.chat_id, &p],
                    )?;
                }
            }
            for (table, _) in TABLES {
                let Some(rows) = c.tables.get(*table) else {
                    continue;
                };
                let have = columns(tx, table)?;
                if have.is_empty() {
                    continue;
                }
                for row in rows {
                    let mut row = row.clone();
                    if *table == "chat_attachment_refs" {
                        land_saved_file(&mut row, parcel, &attachments);
                    }
                    insert_row(tx, table, &have, &row)?;
                }
            }
            let mut q = tx.prepare(
                "INSERT OR REPLACE INTO chat_moved_rows(chat_id, row_id, source_key)
                 VALUES (?1, ?2, ?3)",
            )?;
            for (row, key) in &c.message_ids {
                q.execute(params![c.mark.chat_id, row, key])?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO fork_carry(chat_id, text) VALUES (?1, ?2)",
                [
                    &c.mark.chat_id,
                    &carry(c, &sessions, &resumes, &to.from_name, &to.cwd),
                ],
            )?;
            if let Some(b) = &to.board {
                if c.row.get("side_source_id").is_none_or(Value::is_null) {
                    boards.put_on_board(tx, &c.mark.chat_id, b)?;
                }
            }
        }
        // Nesting, both ways: its own parent, and the chats here that were under it from afar.
        for c in &parcel.chats {
            if let Some(p) = &c.parent {
                let local: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM chats WHERE id = ?1)",
                    [p],
                    |r| r.get(0),
                )?;
                store::set_parent(tx, &c.mark.chat_id, Some(p), local)?;
            }
            tx.execute(
                "UPDATE chats SET parent_chat_id = ?1 WHERE id IN
                     (SELECT chat_id FROM chat_parents_elsewhere WHERE parent_chat_id = ?1)",
                [&c.mark.chat_id],
            )?;
            tx.execute(
                "DELETE FROM chat_parents_elsewhere WHERE parent_chat_id = ?1",
                [&c.mark.chat_id],
            )?;
        }
        Ok::<_, rusqlite::Error>(())
    })
    .map_err(internal)?;

    for id in &ids {
        if !session_log::log_path(&sessions, id).exists() {
            continue;
        }
        // The full check at a later start projects what this could not.
        if let Err(e) = session_log::catch_up(db, &sessions, &root.join("artifacts"), id, revision)
        {
            log::error!("chat {id}: moved here, but its history was not shown: {e}");
        }
    }
    Ok(ids)
}

pub(crate) fn place_file(from: &Path, dest: &Path) -> std::io::Result<()> {
    if let Some(dir) = dest.parent() {
        helm_core::privfs::create_private_dir_all(dir)?;
    }
    // Copied beside and renamed, so a stop halfway never leaves half a file under its name.
    let part = dest.with_extension("arriving");
    std::fs::copy(from, &part)?;
    helm_platform::fs::restrict_to_owner(&part)?;
    std::fs::rename(&part, dest)
}

/// A file saved for the chat on the old PC lies in this PC's own folder now.
fn land_saved_file(row: &mut Map<String, Value>, parcel: &Parcel, attachments: &Path) {
    let Some(id) = row["id"].as_str() else {
        return;
    };
    let start = format!("attachments/{id}/");
    if let Some(name) = parcel.files.iter().find_map(|f| f.rel.strip_prefix(&start)) {
        let target = attachments.join(id).join(name);
        row.insert("target".into(), json!(target.to_string_lossy()));
    }
}

/// What the chat's next prompt tells its agent: where it is now, then anything the chat still owed
/// that prompt, or the whole conversation when Claude Code's session did not come along.
fn carry(c: &Carried, sessions: &Path, resumes: &HashSet<String>, from: &str, cwd: &str) -> String {
    let mut text = format!(
        "This chat has moved here from another PC ({from}) and now works in {cwd}. Files outside \
         a shared repository did not come along, and programs it started there are not running \
         here: check before relying on either."
    );
    let owed = c
        .tables
        .get("fork_carry")
        .and_then(|rows| rows.first())
        .and_then(|r| r["text"].as_str())
        .map(str::to_owned);
    let resumed = c.binding.as_ref().is_some_and(|b| {
        [&b.native_session_id, &b.fork_of]
            .into_iter()
            .flatten()
            .any(|s| resumes.contains(s))
    });
    let history = || {
        let read = session_log::read(&session_log::log_path(sessions, &c.mark.chat_id)).ok()?;
        crate::fork::carry_text(&read.entries)
    };
    if let Some(more) = owed.or_else(|| if resumed { None } else { history() }) {
        text.push_str("\n\n");
        text.push_str(&more);
    }
    text
}

/// The row a message link names: itself, or for a link made before the chat moved here, the same
/// message's row on this PC.
pub fn row_here(tx: &Transaction<'_>, chat_id: &str, row_id: i64) -> rusqlite::Result<i64> {
    let moved: Option<i64> = tx
        .query_row(
            "SELECT m.id FROM chat_moved_rows o
             JOIN messages m ON m.chat_id = o.chat_id AND m.source_key = o.source_key
             WHERE o.chat_id = ?1 AND o.row_id = ?2
               AND NOT EXISTS(SELECT 1 FROM messages k WHERE k.id = ?2 AND k.chat_id = ?1)",
            params![chat_id, row_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(moved.unwrap_or(row_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;

    fn carried(chat_id: &str) -> Carried {
        Carried {
            mark: Mark {
                chat_id: chat_id.to_owned(),
                entries: 0,
                last_entry: None,
                row: String::new(),
            },
            row: Map::new(),
            tables: BTreeMap::new(),
            parent: None,
            owner: Person::default(),
            shared_with: Vec::new(),
            message_ids: Vec::new(),
            binding: None,
        }
    }

    fn parcel(chat_id: &str, files: Vec<Item>) -> Parcel {
        Parcel {
            format: FORMAT,
            chat_id: chat_id.to_owned(),
            title: "T".to_owned(),
            place: Place {
                board: None,
                board_name: None,
                folder_name: "F".to_owned(),
            },
            chats: vec![carried(chat_id)],
            files,
        }
    }

    fn item(rel: &str, bytes: u64) -> Item {
        Item {
            rel: rel.to_owned(),
            bytes,
        }
    }

    /// What a parcel may name, and how far Claude Code's folder naming goes.
    #[test]
    fn a_parcel_is_accepted_only_when_it_names_only_its_own_files() {
        let id = uuid::Uuid::new_v4().to_string();
        let other = uuid::Uuid::new_v4().to_string();
        let mut wrong_format = parcel(&id, vec![]);
        wrong_format.format = FORMAT + 1;
        let mut elsewhere = parcel(&id, vec![]);
        elsewhere.chat_id = other.clone();
        let stray = parcel(&id, vec![item(&format!("sessions/{other}.jsonl"), 1)]);
        let cases: Vec<(&str, Parcel, Result<(), ()>)> = vec![
            (
                "a whole parcel",
                parcel(&id, vec![item(&format!("sessions/{id}.jsonl"), 1)]),
                Ok(()),
            ),
            ("another build's format", wrong_format.clone(), Err(())),
            ("a chat that is not in the parcel", elsewhere, Err(())),
            ("a session of a chat that stays", stray, Err(())),
            (
                "a path that leaves the folder",
                parcel(&id, vec![item("../evil.jsonl", 1)]),
                Err(()),
            ),
            (
                "a Claude session that is not an id",
                parcel(&id, vec![item("claude/abc.jsonl", 1)]),
                Err(()),
            ),
            (
                "a Claude session named by an id",
                parcel(&id, vec![item(&format!("claude/{other}.jsonl"), 1)]),
                Ok(()),
            ),
            (
                "an attachment folder",
                parcel(&id, vec![item(&format!("attachments/{other}"), 1)]),
                Ok(()),
            ),
            (
                "a saved file under a safe name",
                parcel(&id, vec![item(&format!("attachments/{other}/pic.png"), 1)]),
                Ok(()),
            ),
            (
                "a saved file under a name Windows refuses",
                parcel(&id, vec![item(&format!("attachments/{other}/a<b.png"), 1)]),
                Err(()),
            ),
            (
                "the same file twice",
                parcel(
                    &id,
                    vec![
                        item(&format!("sessions/{id}.jsonl"), 1),
                        item(&format!("sessions/{id}.jsonl"), 2),
                    ],
                ),
                Err(()),
            ),
            (
                "more than a chat may weigh",
                parcel(
                    &id,
                    vec![item(&format!("sessions/{id}.jsonl"), MAX_BYTES + 1)],
                ),
                Err(()),
            ),
        ];
        for (what, p, want) in cases {
            let got = accept(&p).is_ok();
            assert_eq!(
                got,
                want.is_ok(),
                "{what}: expected {}, got {}",
                if want.is_ok() { "accept" } else { "refuse" },
                if got { "accept" } else { "refuse" }
            );
        }
        // The refusal codes say what to do about it.
        assert_eq!(accept(&wrong_format).unwrap_err().code, "refused");
        assert_eq!(
            accept(&parcel(&id, vec![item("../evil.jsonl", 1)]))
                .unwrap_err()
                .code,
            "internal"
        );

        // Claude Code's folder for a cwd: every character that is not a letter or a digit becomes
        // a dash, a `\\?\` prefix dropped, and anything too long is left to start afresh.
        assert_eq!(
            claude_folder(r"C:\work\proj").as_deref(),
            Some("C--work-proj")
        );
        assert_eq!(claude_folder(r"\\?\C:\a").as_deref(), Some("C--a"));
        assert_eq!(claude_folder(&"C:\\".repeat(120)), None);
    }

    /// The whole journey: packed on one PC, checked and let go of there, set up on another, with
    /// the old message ids still leading somewhere.
    #[test]
    fn a_chat_moves_whole_from_one_pc_to_another() {
        let (_old_dir, old) = schema::tests::temp_db();
        let (_new_dir, new) = schema::tests::temp_db();
        let old_root = tempfile::tempdir().unwrap();
        let new_root = tempfile::tempdir().unwrap();
        let chat_id = uuid::Uuid::new_v4().to_string();

        // The profiles are another crate's: just enough of them. The owner is on both PCs under
        // different profiles.
        for (db, sam) in [(&old, "sam-old"), (&new, "sam-new")] {
            db.write(|tx| {
                tx.execute_batch(&format!(
                    "CREATE TABLE profiles (id TEXT PRIMARY KEY, hub_person_id TEXT, name TEXT);
                     INSERT INTO profiles VALUES ('{sam}', 'person-sam', 'Sam');"
                ))
            })
            .unwrap();
        }
        old.write(|tx| {
            tx.execute_batch("INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 0)")?;
            tx.execute(
                "INSERT INTO chats(id, project_id, title, status, profile_id, created_at, updated_at)
                 VALUES (?1, 'p', 'Old chat', 'idle', 'sam-old', 5, 5)",
                params![chat_id],
            )?;
            // It has moved before: this one is from the PC it came from.
            tx.execute(
                "INSERT INTO chat_moved_rows(chat_id, row_id, source_key) VALUES (?1, 3, 'k1')",
                params![chat_id],
            )?;
            tx.execute(
                "INSERT INTO messages(id, chat_id, source_key, role, timestamp)
                 VALUES (7, ?1, 'k1', 'user', 6)",
                params![chat_id],
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

        let (parcel, _paths) = pack(&old, old_root.path(), None, &chat_id).unwrap();
        assert_eq!(parcel.title, "Old chat");
        assert_eq!(
            parcel.files.len(),
            0,
            "no files: no session log, no attachments"
        );

        // What was written down since the copy was made is not lost: the old PC keeps the chat, and
        // it is copied again. What only passes (its place in the list, its status) does not count.
        let try_let_go = |parcel: &Parcel| {
            let id = uuid::Uuid::new_v4().to_string();
            let marks = parcel.marks();
            let_go(&old, old_root.path(), &id, &chat_id, &marks, "device-b")
        };
        let sql = |sql: &str| old.write(|tx| tx.execute_batch(sql)).unwrap();
        for change in [
            "UPDATE chats SET draft = 'half a thought'",
            "UPDATE chats SET title = 'New name'",
            "INSERT INTO chat_shares SELECT id, 'kim' FROM chats",
            "DELETE FROM chat_shares",
        ] {
            let (before, _) = pack(&old, old_root.path(), None, &chat_id).unwrap();
            sql(change);
            assert_eq!(try_let_go(&before).unwrap_err().code, "changed", "{change}");
        }
        sql("UPDATE chats SET title = 'Old chat'");
        // A wait goes with the row, so the chat stays until it has been told.
        sql("CREATE TABLE agent_waits (chat_id TEXT, state TEXT, delivered INTEGER);");
        for (state, delivered, goes) in [
            ("open", 0, false),
            ("fired", 0, false),
            ("fired", 1, true),
            ("cancelled", 0, true),
        ] {
            sql(&format!(
                "DELETE FROM agent_waits;
                 INSERT INTO agent_waits VALUES ('{chat_id}', '{state}', {delivered});"
            ));
            let packed = pack(&old, old_root.path(), None, &chat_id);
            assert_eq!(packed.is_ok(), goes, "{state} {delivered}");
            if !goes {
                for e in [packed.unwrap_err(), try_let_go(&parcel).unwrap_err()] {
                    assert_eq!(e.code, "busy");
                    assert!(e.message.contains("waiting for something"), "{}", e.message);
                }
            }
        }
        let (parcel, _paths) = pack(&old, old_root.path(), None, &chat_id).unwrap();
        sql("UPDATE chats SET position = 4, scroll_anchor = 'x', updated_at = 9");

        // The new PC copies the parcel into a folder of its own and checks it.
        let copy_dir = tempfile::tempdir().unwrap();
        check(&parcel, copy_dir.path()).unwrap();

        // The old PC lets go; a repeat of the same request is answered again, empty.
        let move_id = uuid::Uuid::new_v4().to_string();
        let marks = parcel.marks();
        let gone = let_go(
            &old,
            old_root.path(),
            &move_id,
            &chat_id,
            &marks,
            "device-b",
        )
        .unwrap();
        assert_eq!(gone, vec![chat_id.clone()]);
        assert!(let_go(
            &old,
            old_root.path(),
            &move_id,
            &chat_id,
            &marks,
            "device-b"
        )
        .unwrap()
        .is_empty());
        assert!(old_root.path().join("moved-away").join(&move_id).is_dir());
        let left: bool = old
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM chats WHERE id = ?1)",
                    params![chat_id],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert!(!left, "the chat is gone from the old PC");

        // The new PC sets the chat up.
        let to = Landing {
            cwd: r"C:\somewhere\else".to_owned(),
            board: None,
            device: "device-b".to_owned(),
            name: "the new PC".to_owned(),
            from_name: "the old PC".to_owned(),
        };
        let boards = store::Boards::from_gates(None);
        let arrive = |parcel: &Parcel| {
            unpack(
                &new,
                new_root.path(),
                None,
                parcel,
                copy_dir.path(),
                &to,
                &boards,
                0,
                &|_tx, _id| Ok(()),
            )
        };
        // Never under whoever's profile happens to be shown there.
        for (id, want) in [
            (Some("person-kim"), "Kim has no profile on the new PC"),
            (None, "not linked to a person on the hub, so the new PC"),
        ] {
            let mut foreign = parcel.clone();
            foreign.chats[0].owner = Person {
                id: id.map(str::to_owned),
                name: "Kim".to_owned(),
            };
            let e = arrive(&foreign).unwrap_err();
            assert!(e.message.contains(want), "{}", e.message);
        }
        assert_eq!(arrive(&parcel).unwrap(), vec![chat_id.clone()]);

        // A write, because the block below puts a message row of its own in to check against.
        new.write(|tx| {
            let (title, device, owner): (String, String, String) = tx.query_row(
                "SELECT title, host_device_id, profile_id FROM chats WHERE id = ?1",
                params![chat_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(owner, "sam-new");
            assert_eq!(title, "Old chat");
            assert_eq!(device, "device-b", "the chat runs here now");
            let carry: String = tx.query_row(
                "SELECT text FROM fork_carry WHERE chat_id = ?1",
                params![chat_id],
                |r| r.get(0),
            )?;
            assert!(carry.contains("moved here from another PC"));
            assert!(carry.contains("the old PC"));
            // The next prompt says where it now works, and that the old files did not come.
            assert!(carry.contains(r"C:\somewhere\else"));
            // A message re-projected here under another id is found by its key; an id that was
            // never here is left as it is.
            tx.execute(
                "INSERT INTO messages(id, chat_id, source_key, role, timestamp)
                 VALUES (99, ?1, 'k1', 'user', 1)",
                params![chat_id],
            )?;
            assert_eq!(row_here(tx, &chat_id, 7)?, 99);
            assert_eq!(row_here(tx, &chat_id, 3)?, 99, "from before the first move");
            assert_eq!(row_here(tx, &chat_id, 123)?, 123);
            // Reading around a link made before the move lands on that message.
            let around = serde_json::from_value(json!({ "chatId": chat_id, "around": 7 }))
                .expect("page arguments");
            let page = crate::store::transcript_page(tx, &around, 1)?.expect("a page");
            assert!(page.messages.iter().any(|m| m.id == 99));
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    }
}
