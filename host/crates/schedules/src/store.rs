//! The `schedules` and `schedule_runs` tables and the rules on them
//! (prompts into an existing chat only).
//!
//! A schedule is one JSON [`Definition`] plus its state, next run and a revision that bumps on every
//! write. A run is a *receipt*: one row per claimed slot, unique per (schedule, slot), so a slot
//! is claimed once however many ticks or retries see it.

use crate::check;
use crate::timing::{self, Zone};
use crate::types::*;
use helm_ipc::ApiError;
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Active or paused schedules, at most.
pub const MAX_SCHEDULES: i64 = 256;
/// Occurrences claimed per tick, at most.
pub const MAX_CLAIMS_PER_TICK: usize = 8;
/// Receipts kept per schedule.
pub const KEEP_RUNS: i64 = 100;
const MAX_TITLE: usize = 160;
const MAX_MESSAGE: usize = 8000;
const MAX_DESCRIPTION: usize = 200;
const MAX_REQUEST_ID: usize = 256;
const MAX_ERROR: usize = 240;

/// A store failure: a database error or an error the caller should see as is.
#[derive(Debug)]
pub enum SErr {
    Db(rusqlite::Error),
    Api(ApiError),
}
impl From<rusqlite::Error> for SErr {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(e)
    }
}
impl From<ApiError> for SErr {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}
impl From<SErr> for ApiError {
    fn from(e: SErr) -> Self {
        match e {
            SErr::Db(e) => ApiError::internal(e.to_string()),
            SErr::Api(e) => e,
        }
    }
}

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS schedules (
             id               TEXT PRIMARY KEY,
             request_key      TEXT NOT NULL UNIQUE,
             definition       TEXT NOT NULL,
             state            TEXT NOT NULL CHECK (state IN ('active', 'paused', 'completed', 'cancelled')),
             next_run_at      INTEGER,
             calendar_offset  INTEGER NOT NULL DEFAULT 0,
             revision         INTEGER NOT NULL,
             created_at       INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS schedules_due ON schedules(state, next_run_at);
         CREATE TABLE IF NOT EXISTS schedule_runs (
             schedule_id    TEXT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
             scheduled_at   INTEGER NOT NULL,
             started_at     INTEGER NOT NULL,
             status         TEXT NOT NULL,
             chat_id        TEXT NOT NULL,
             submission_id  TEXT NOT NULL,
             error          TEXT,
             started_chat   INTEGER NOT NULL DEFAULT 0,
             PRIMARY KEY (schedule_id, scheduled_at)
         );
         CREATE TABLE IF NOT EXISTS schedule_reminders (
             id            TEXT PRIMARY KEY,
             schedule_id   TEXT NOT NULL,
             title         TEXT NOT NULL,
             message       TEXT NOT NULL,
             chat_id       TEXT,
             created_at    INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS schedule_progress (
             schedule_id   TEXT PRIMARY KEY REFERENCES schedules(id) ON DELETE CASCADE,
             run_count     INTEGER NOT NULL DEFAULT 0,
             ended_reason  TEXT,
             ended_at      INTEGER,
             checked_slot  INTEGER,
             warned        INTEGER NOT NULL DEFAULT 0
         );",
    )?;
    // `broken`: its program does not work and the user has been told; it goes once it works again.
    let told: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('schedule_progress') WHERE name = 'broken')",
        [],
        |r| r.get(0),
    )?;
    if !told {
        tx.execute_batch(
            "ALTER TABLE schedule_progress ADD COLUMN broken INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    // Receipts written before the mark existed carry no answer to "did this run start its own
    // chat?" and keep being read by the clock rule they were written under (see `run_chats`).
    let marked: i64 = tx.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('schedule_runs') WHERE name = 'started_chat'",
        [],
        |r| r.get(0),
    )?;
    if marked == 0 {
        tx.execute(
            "ALTER TABLE schedule_runs ADD COLUMN started_chat INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    mark_old(tx)
}

/// A schedule a chat made before [`Definition::unasked`] existed says nothing of who wanted it.
/// The question is asked as of the day it was made, where the maker's messages from then are
/// still here; one that cannot be answered stays as it was.
fn mark_old(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let open: Vec<(String, String, i64)> = {
        let mut st = tx.prepare(
            "SELECT id, json_extract(definition, '$.createdByChat'), created_at FROM schedules
             WHERE json_extract(definition, '$.createdByChat') IS NOT NULL
               AND json_type(definition, '$.unasked') IS NULL
             ORDER BY created_at",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (id, maker, made) in open {
        let known: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM submissions WHERE chat_id = ?1 AND created_at <= ?2)",
            params![maker, made],
            |r| r.get(0),
        )?;
        if !known {
            continue;
        }
        let unasked = !person_asked_by(tx, &maker, made)?;
        tx.execute(
            "UPDATE schedules SET definition = json_set(definition, '$.unasked', json(?2))
             WHERE id = ?1",
            params![id, unasked.to_string()],
        )?;
    }
    Ok(())
}

/// The submission id for one slot of one schedule: the same id every time it is asked for, so a
/// coalesced or retried run can never be delivered twice (the chat's send is idempotent per id).
/// It has the shape of a version-5 UUID, which the worker expects of a message id.
pub fn submission_id(schedule_id: &str, scheduled_at: i64) -> String {
    let digest = Sha256::digest(format!("helm-schedule:{schedule_id}:{scheduled_at}").as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest[..16]);
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(b).to_string()
}

/// The refusal text for a title or message that cannot be saved, or `None`.
pub fn check_text(kind: ScheduleKind, title: &str, message: &str) -> Option<String> {
    let t = title.trim();
    // Characters, not bytes: an accented name is not shorter than its letters.
    if t.is_empty() || t.chars().count() > MAX_TITLE || t.chars().any(char::is_control) {
        return Some("The name must be 1 to 160 characters with no control characters.".into());
    }
    let empty = message.trim().is_empty();
    if (empty && kind != ScheduleKind::Script)
        || message.len() > MAX_MESSAGE
        || message
            .chars()
            .any(|c| c.is_control() && !c.is_whitespace())
    {
        return Some("The message must be 1 to 8000 bytes of text.".into());
    }
    None
}

/// The refusal text for a description that cannot be saved, or `None`. A description is checked
/// when given; the schedule tools and the editor are what require one when a schedule is made. A
/// schedule saved before the field keeps working without it, and an update may take one away.
pub fn check_description(description: Option<&str>) -> Option<String> {
    let d = description.map(str::trim).filter(|d| !d.is_empty())?;
    // Characters, not bytes: an accented description is not shorter than its letters.
    if d.chars().count() > MAX_DESCRIPTION || d.chars().any(char::is_control) {
        return Some(
            "The description must be 1 to 200 characters with no control characters.".into(),
        );
    }
    None
}

fn bad(m: impl Into<String>) -> SErr {
    SErr::Api(ApiError::bad_args(m))
}
fn conflict(m: impl Into<String>) -> SErr {
    SErr::Api(ApiError::conflict(m))
}
fn not_found() -> SErr {
    SErr::Api(ApiError::new("not_found", "That schedule does not exist."))
}

struct Row {
    id: String,
    def: Definition,
    state: ScheduleState,
    next_run_at: Option<i64>,
    calendar_offset: i32,
    revision: i64,
    created_at: i64,
}

const COLS: &str = "id, definition, state, next_run_at, calendar_offset, revision, created_at";

fn row_of(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let json: String = r.get(1)?;
    let def: Definition = serde_json::from_str(&json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(Row {
        id: r.get(0)?,
        def,
        state: ScheduleState::parse(&r.get::<_, String>(2)?),
        next_run_at: r.get(3)?,
        calendar_offset: r.get(4)?,
        revision: r.get(5)?,
        created_at: r.get(6)?,
    })
}

fn load(tx: &Transaction<'_>, id: &str) -> Result<Row, SErr> {
    tx.query_row(
        &format!("SELECT {COLS} FROM schedules WHERE id = ?1"),
        [id],
        row_of,
    )
    .optional()?
    .ok_or_else(not_found)
}

fn chat_title(tx: &Transaction<'_>, chat_id: &str) -> String {
    if chat_id.is_empty() {
        return String::new();
    }
    helm_chats::store::get_chat(tx, chat_id, 0)
        .ok()
        .flatten()
        .map(|c| c.title)
        .unwrap_or_default()
}

fn project_name(tx: &Transaction<'_>, project_id: &str) -> String {
    tx.query_row(
        "SELECT name FROM projects WHERE id = ?1",
        [project_id],
        |r| r.get(0),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// What a schedule has done so far: the runs that started and why it finished, if it did.
fn progress(tx: &Transaction<'_>, id: &str) -> (u32, Option<String>) {
    tx.query_row(
        "SELECT run_count, ended_reason FROM schedule_progress WHERE schedule_id = ?1",
        [id],
        |r| Ok((r.get::<_, i64>(0)?.max(0) as u32, r.get(1)?)),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or((0, None))
}

fn view(tx: &Transaction<'_>, r: Row) -> Schedule {
    let (run_count, ended_reason) = progress(tx, &r.id);
    // A reason belongs to a finished schedule only.
    let ended_reason = ended_reason.filter(|_| r.state == ScheduleState::Completed);
    let dest_name = match (&r.def.destination, &r.def.project_id) {
        (Destination::NewChat, Some(p)) if r.def.kind != ScheduleKind::Reminder => {
            project_name(tx, p)
        }
        _ => chat_title(tx, &r.def.chat_id),
    };
    Schedule {
        chat_title: dest_name,
        id: r.id,
        definition: r.def,
        state: r.state,
        next_run_at: r.next_run_at,
        revision: r.revision,
        created_at: r.created_at,
        ended_reason,
        run_count,
    }
}

fn save(tx: &Transaction<'_>, r: &Row) -> Result<(), SErr> {
    let json =
        serde_json::to_string(&r.def).map_err(|e| SErr::Api(ApiError::internal(e.to_string())))?;
    tx.execute(
        "UPDATE schedules SET definition = ?2, state = ?3, next_run_at = ?4, calendar_offset = ?5, \
         revision = ?6 WHERE id = ?1",
        params![r.id, json, r.state.as_str(), r.next_run_at, r.calendar_offset, r.revision],
    )?;
    Ok(())
}

/// The most runs a schedule may be limited to.
const MAX_RUNS_LIMIT: u32 = 100_000;
const MAX_END_WORDS: usize = 1000;

/// Check and tidy the end fields. `new_end` is true when the end time is being set now, so it must
/// still be ahead; an unchanged one that has passed is left for the next tick to act on.
fn check_ends(def: &mut Definition, now: i64, new_end: bool) -> Result<(), SErr> {
    if new_end && def.end_at.is_some_and(|t| t <= now) {
        return Err(bad(
            "The end time has already passed. Pick a time in the future.",
        ));
    }
    if def.max_runs == Some(0) || def.max_runs.is_some_and(|n| n > MAX_RUNS_LIMIT) {
        return Err(bad("The most runs must be between 1 and 100000."));
    }
    def.end_script = def
        .end_script
        .take()
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty());
    if let Some(m) = def.end_script.as_deref().and_then(check::problem) {
        return Err(bad(m));
    }
    def.end_words = def
        .end_words
        .take()
        .map(|w| w.trim().to_owned())
        .filter(|w| !w.is_empty());
    if let Some(w) = &def.end_words {
        if w.len() > MAX_END_WORDS || w.chars().any(|c| c.is_control() && !c.is_whitespace()) {
            return Err(bad("The end condition must be 1 to 1000 bytes of text."));
        }
        if !sends(def) {
            return Err(bad(
                "This schedule sends nothing, so no chat can judge a condition in words. Use an end time, a number of runs or a check program.",
            ));
        }
    }
    Ok(())
}

/// The most chats a request is followed back through.
const ASK_HOPS: usize = 8;

/// Whether a person's request is behind what `chat` is doing: the newest message put to it, Helm's
/// own notes and a roll over's words aside, is a person's, or a schedule's that a person asked
/// for. A chat that a chat wrote to last answers for the chat that made it, and one that has only
/// Helm's words for the chat it carries on from.
pub(crate) fn person_asked(tx: &Transaction<'_>, chat: &str) -> rusqlite::Result<bool> {
    person_asked_by(tx, chat, i64::MAX)
}

/// [`person_asked`] as it stood at `until`.
fn person_asked_by(tx: &Transaction<'_>, chat: &str, until: i64) -> rusqlite::Result<bool> {
    use helm_chats::types::SubmissionOrigin as O;
    let mut chat = chat.to_owned();
    for _ in 0..ASK_HOPS {
        let newest: Option<(String, String)> = tx
            .query_row(
                "SELECT CASE WHEN m.origin = 'remote' AND COALESCE(m.kind, '') <> ''
                             THEN 'other_chat' ELSE m.origin END, s.id
                 FROM submissions s JOIN submission_meta m ON m.submission_id = s.id
                 WHERE s.chat_id = ?1 AND m.origin <> 'app'
                   AND COALESCE(m.kind, '') <> 'roll-over' AND s.created_at <= ?2
                 ORDER BY s.created_at DESC, s.rowid DESC LIMIT 1",
                params![chat, until],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let back = match newest {
            Some((origin, submission)) => match O::parse(&origin) {
                O::Schedule => {
                    return tx.query_row(
                        "SELECT NOT EXISTS(SELECT 1 FROM schedule_runs r
                             JOIN schedules s ON s.id = r.schedule_id
                             WHERE r.submission_id = ?1
                               AND json_extract(s.definition, '$.unasked'))",
                        [submission],
                        |r| r.get(0),
                    )
                }
                O::OtherChat => "SELECT created_by_chat FROM chats WHERE id = ?1",
                o => {
                    return Ok(o.is_users_own() || matches!(o, O::Telegram | O::Voice | O::Speaker))
                }
            },
            None => "SELECT predecessor_id FROM chat_succession WHERE chat_id = ?1",
        };
        let from: Option<Option<String>> = tx.query_row(back, [&chat], |r| r.get(0)).optional()?;
        match from.flatten() {
            Some(next) => chat = next,
            None => break,
        }
    }
    Ok(false)
}

/// The destination must be an existing chat that is not archived.
fn check_chat(tx: &Transaction<'_>, chat_id: &str) -> Result<(), SErr> {
    match helm_chats::store::get_chat(tx, chat_id, 0)? {
        None => Err(bad("That chat does not exist.")),
        Some(c) if c.archived => Err(bad("That chat is archived. Restore it first.")),
        Some(_) => Ok(()),
    }
}

/// A new-chat destination needs a folder project (one with a folder to work in).
fn check_project(tx: &Transaction<'_>, project_id: Option<&str>) -> Result<(), SErr> {
    let Some(p) = project_id.filter(|p| !p.is_empty()) else {
        return Err(bad("Pick the project the new chats start in."));
    };
    let row: Option<(String, Option<String>)> = tx
        .query_row("SELECT kind, path FROM projects WHERE id = ?1", [p], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    match row {
        None => Err(bad("That project does not exist.")),
        Some((kind, path))
            if kind == "folder" && path.as_deref().is_some_and(|p| !p.is_empty()) =>
        {
            Ok(())
        }
        Some(_) => Err(bad("That project has no folder to start a chat in.")),
    }
}

/// Whether a run may send a message: a reminder never does, nor does a program with no message.
fn sends(def: &Definition) -> bool {
    match def.kind {
        ScheduleKind::Prompt => true,
        ScheduleKind::Reminder => false,
        ScheduleKind::Script => !def.message.trim().is_empty(),
    }
}

/// Make the destination fields agree with the kind and check them: a reminder only names an
/// optional chat to open; a prompt goes to an existing chat or starts one in a project, and so does
/// what a program finds, when the schedule has a message for it. A program with no message needs
/// neither: the chat or project then only names the folder it runs in.
fn settle_destination(tx: &Transaction<'_>, def: &mut Definition) -> Result<(), SErr> {
    if def.kind != ScheduleKind::Script {
        def.script = None;
    }
    if def.kind == ScheduleKind::Reminder || def.destination == Destination::Chat {
        def.models.clear();
        def.muted = false;
        def.board_id = None;
    }
    match (def.kind, def.destination) {
        (ScheduleKind::Script, Destination::Chat) if def.chat_id.is_empty() && !sends(def) => {
            def.project_id = None;
        }
        (ScheduleKind::Reminder, _) => {
            def.destination = Destination::Chat;
            def.project_id = None;
            if !def.chat_id.is_empty() {
                check_chat(tx, &def.chat_id)?;
            }
        }
        (_, Destination::Chat) => {
            def.project_id = None;
            check_chat(tx, &def.chat_id)?;
        }
        (_, Destination::NewChat) => {
            def.chat_id.clear();
            check_project(tx, def.project_id.as_deref())?;
        }
    }
    // A schedule that sends into the chat that made it has nothing to say about where it came from.
    if def.kind == ScheduleKind::Reminder
        || (def.destination == Destination::Chat
            && def.created_by_chat.as_deref() == Some(def.chat_id.as_str()))
    {
        def.created_by_chat = None;
    }
    Ok(())
}

/// The shortest repeat for a schedule that starts a new chat on every run: each run makes a chat
/// the user then has to tidy, so a short interval would flood the sidebar.
pub const MIN_NEW_CHAT_SECONDS: u64 = 3600;

/// The most models a schedule may list, and the longest a model id may be.
const MAX_MODELS: usize = 4;
const MAX_MODEL_ID: usize = 200;

/// Check a schedule's program and its list of models.
fn check_work(def: &mut Definition) -> Result<(), SErr> {
    def.script = def
        .script
        .take()
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty());
    if let Some(m) = def.script.as_deref().and_then(check::problem) {
        return Err(bad(m));
    }
    if def.models.len() > MAX_MODELS {
        return Err(bad("List at most 4 models."));
    }
    for (i, m) in def.models.iter().enumerate() {
        let id = m.model.as_str();
        if id.trim().starts_with(helm_chats::local::PAID_PREFIX) {
            return Err(bad(
                "A schedule cannot start chats on a pay-as-you-go model: a run nobody asked for would cost money each time. List a Claude model id or local/<server>/<model>.",
            ));
        }
        let known_shape = !id.trim().is_empty()
            && id.len() <= MAX_MODEL_ID
            && !id.chars().any(char::is_control)
            && !id.starts_with(helm_chats::local::PICTURE_PREFIX)
            && helm_chats::local::columns(Some(id)).is_ok();
        if !known_shape {
            return Err(bad(format!(
                "\"{id}\" is not a model a chat can open on. Use a Claude model id or local/<server>/<model>."
            )));
        }
        if def.models[..i].iter().any(|o| o.model == m.model) {
            return Err(bad(format!("{id} is on the list twice.")));
        }
        if m.effort
            .as_deref()
            .is_some_and(|e| !helm_chats::catalogue::is_effort(e))
        {
            return Err(bad("The effort is low, medium, high, xhigh or max."));
        }
    }
    Ok(())
}

/// Models may only be named for a schedule that starts its own chats.
fn refuse_models(def: &Definition, models: &[ModelChoice]) -> Result<(), SErr> {
    if !models.is_empty()
        && (def.kind == ScheduleKind::Reminder || def.destination == Destination::Chat)
    {
        return Err(bad(
            "Only a schedule that starts a new chat each time can list models: an existing chat keeps its own.",
        ));
    }
    Ok(())
}

fn refuse_board(def: &Definition) -> Result<(), SErr> {
    if def.kind == ScheduleKind::Reminder || def.destination == Destination::Chat {
        return Err(bad(
            "Only a schedule that starts a new chat each time has a project to show them in: an existing chat stays where it is.",
        ));
    }
    Ok(())
}

fn check_pace(def: &Definition) -> Result<(), SErr> {
    match (&def.timing, def.kind, def.destination) {
        (Timing::Interval { seconds, .. }, ScheduleKind::Prompt, Destination::NewChat)
            if *seconds < MIN_NEW_CHAT_SECONDS =>
        {
            Err(bad(
                "A schedule that starts a new chat each time must repeat at most once an hour.",
            ))
        }
        _ => Ok(()),
    }
}

fn live_count(tx: &Transaction<'_>) -> Result<i64, SErr> {
    Ok(tx.query_row(
        "SELECT count(*) FROM schedules WHERE state IN ('active', 'paused')",
        [],
        |r| r.get(0),
    )?)
}

pub struct NewSchedule {
    /// The caller's request id (at most 256 characters); repeating it returns the saved schedule.
    pub request_id: String,
    pub definition: Definition,
}

/// Create a schedule. Idempotent: the same request id with the same definition returns the saved
/// schedule; the same id with a different one is refused.
pub fn create(
    tx: &Transaction<'_>,
    zone: &dyn Zone,
    now: i64,
    new: NewSchedule,
) -> Result<Schedule, SErr> {
    if new.request_id.is_empty() || new.request_id.len() > MAX_REQUEST_ID {
        return Err(bad("The request id must be 1 to 256 characters."));
    }
    let mut def = new.definition;
    def.title = def.title.trim().to_owned();
    def.description = def
        .description
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty());
    let key = format!("ui:{}", new.request_id);
    if let Some(existing) = tx
        .query_row(
            &format!("SELECT {COLS} FROM schedules WHERE request_key = ?1"),
            [&key],
            row_of,
        )
        .optional()?
    {
        // Whether it was asked for is read at the time, so a retry may find otherwise.
        def.unasked = existing.def.unasked;
        if existing.def == def {
            return Ok(view(tx, existing));
        }
        return Err(conflict(
            "That request id was already used for a different schedule. List schedules before retrying.",
        ));
    }
    if let Some(m) = check_text(def.kind, &def.title, &def.message) {
        return Err(bad(m));
    }
    // A description is checked when given; the schedule tools and the editor are what require one.
    if let Some(m) = check_description(def.description.as_deref()) {
        return Err(bad(m));
    }
    if let Some(m) = timing::check(&def.timing) {
        return Err(bad(m));
    }
    refuse_models(&def, &def.models)?;
    if def.board_id.is_some() {
        refuse_board(&def)?;
    }
    check_work(&mut def)?;
    settle_destination(tx, &mut def)?;
    check_pace(&def)?;
    check_ends(&mut def, now, true)?;
    if live_count(tx)? >= MAX_SCHEDULES {
        return Err(bad("There are already 256 schedules. Cancel one first."));
    }
    let next = timing::first_run(&def.timing, now, zone)
        .ok_or_else(|| bad("That time has already passed. Pick a time in the future."))?;
    let row = Row {
        id: uuid::Uuid::new_v4().to_string(),
        def,
        state: ScheduleState::Active,
        next_run_at: Some(next),
        calendar_offset: zone.offset_secs(next),
        revision: 1,
        created_at: now,
    };
    let json = serde_json::to_string(&row.def)
        .map_err(|e| SErr::Api(ApiError::internal(e.to_string())))?;
    tx.execute(
        "INSERT INTO schedules(id, request_key, definition, state, next_run_at, calendar_offset, revision, created_at) \
         VALUES (?1, ?2, ?3, 'active', ?4, ?5, 1, ?6)",
        params![row.id, key, json, next, row.calendar_offset, now],
    )?;
    Ok(view(tx, row))
}

/// The parts of a schedule an update may change.
#[derive(Default)]
pub struct Update {
    pub title: Option<String>,
    pub message: Option<String>,
    pub timing: Option<Timing>,
    pub chat_id: Option<String>,
    pub kind: Option<ScheduleKind>,
    pub destination: Option<Destination>,
    pub project_id: Option<String>,
    /// `Some(None)` goes back to the board over the folder.
    pub board_id: Option<Option<String>>,
    /// `None` leaves it, `Some(None)` takes the description away, `Some(Some(v))` sets it.
    pub description: Option<Option<String>>,
    pub created_by_chat: Option<String>,
    pub unasked: Option<bool>,
    pub paused: Option<bool>,
    /// The whole list; an empty one goes back to the models listed for schedules in Settings.
    pub models: Option<Vec<ModelChoice>>,
    pub muted: Option<bool>,
    /// `Some(None)` takes the program away, and the schedule then waits for one.
    pub script: Option<Option<String>>,
    /// For each end field: `None` leaves it, `Some(None)` clears it, `Some(Some(v))` sets it.
    pub end_at: Option<Option<i64>>,
    pub max_runs: Option<Option<u32>>,
    pub end_script: Option<Option<String>>,
    pub end_words: Option<Option<String>>,
}

/// The board a schedule's new chats are shown on, when it names one.
pub fn board_of(tx: &Transaction<'_>, id: &str) -> Result<Option<String>, SErr> {
    Ok(load(tx, id)?.def.board_id)
}

/// Change a schedule. `revision` must be the one the caller read.
pub fn update(
    tx: &Transaction<'_>,
    zone: &dyn Zone,
    now: i64,
    id: &str,
    revision: i64,
    u: Update,
) -> Result<Schedule, SErr> {
    let mut r = load(tx, id)?;
    if r.state == ScheduleState::Cancelled {
        return Err(conflict("A cancelled schedule cannot be changed."));
    }
    if r.revision != revision {
        return Err(conflict("This schedule changed. Reload before editing."));
    }
    if let Some(t) = u.title {
        r.def.title = t.trim().to_owned();
    }
    if let Some(d) = u.description {
        if let Some(m) = check_description(d.as_deref()) {
            return Err(bad(m));
        }
        r.def.description = d.map(|d| d.trim().to_owned()).filter(|d| !d.is_empty());
    }
    // The destination is checked only when the update touches it, so a pause or a rename still
    // works on a schedule whose chat has since been archived.
    let mut moved = false;
    if let Some(m) = u.message {
        let sent = sends(&r.def);
        r.def.message = m;
        moved |= sent != sends(&r.def);
    }
    if let Some(c) = u.chat_id {
        moved |= c != r.def.chat_id;
        r.def.chat_id = c;
    }
    if let Some(k) = u.kind {
        moved |= k != r.def.kind;
        r.def.kind = k;
    }
    if let Some(d) = u.destination {
        moved |= d != r.def.destination;
        r.def.destination = d;
    }
    if let Some(p) = u.project_id {
        let p = Some(p).filter(|p| !p.is_empty());
        moved |= p != r.def.project_id;
        r.def.project_id = p;
    }
    if let Some(unasked) = u.unasked {
        r.def.unasked = unasked;
    }
    if let Some(by) = u.created_by_chat {
        let by = Some(by).filter(|b| !b.is_empty());
        moved |= by != r.def.created_by_chat;
        r.def.created_by_chat = by;
    }
    if let Some(m) = check_text(r.def.kind, &r.def.title, &r.def.message) {
        return Err(bad(m));
    }
    if let Some(m) = u.models {
        refuse_models(&r.def, &m)?;
        r.def.models = m;
    }
    if let Some(muted) = u.muted {
        if muted && r.def.destination == Destination::Chat {
            return Err(bad(
                "Only a schedule that starts a new chat each time can mute them: mute an existing chat itself.",
            ));
        }
        r.def.muted = muted;
    }
    if let Some(b) = u.board_id {
        if b.is_some() {
            refuse_board(&r.def)?;
        }
        r.def.board_id = b;
    }
    if let Some(s) = u.script {
        r.def.script = s.filter(|_| r.def.kind == ScheduleKind::Script);
        set_told_broken(tx, id, false)?;
    }
    check_work(&mut r.def)?;
    if moved {
        settle_destination(tx, &mut r.def)?;
    }
    if let Some(t) = u.timing {
        if let Some(m) = timing::check(&t) {
            return Err(bad(m));
        }
        let next = timing::first_run(&t, now, zone)
            .ok_or_else(|| bad("That time has already passed. Pick a time in the future."))?;
        r.def.timing = t;
        r.next_run_at = Some(next);
        // A finished schedule given a new time waits for the user to switch it back on.
        if r.state == ScheduleState::Completed {
            r.state = ScheduleState::Paused;
        }
    }
    check_pace(&r.def)?;
    let mut ends_moved = false;
    if let Some(v) = u.end_at {
        ends_moved |= v != r.def.end_at;
        r.def.end_at = v;
    }
    if let Some(v) = u.max_runs {
        r.def.max_runs = v;
    }
    if let Some(v) = u.end_script {
        r.def.end_script = v;
    }
    if let Some(v) = u.end_words {
        r.def.end_words = v;
    }
    check_ends(&mut r.def, now, ends_moved)?;
    match u.paused {
        Some(true) if r.state == ScheduleState::Active => r.state = ScheduleState::Paused,
        Some(false) if r.state != ScheduleState::Active => {
            if r.state == ScheduleState::Completed && r.next_run_at.is_none() {
                return Err(bad("Choose a new time first."));
            }
            settle_destination(tx, &mut r.def)?;
            match r.next_run_at {
                None => return Err(bad("Choose a new time first.")),
                // Slots that passed while it was paused are not replayed.
                Some(due) if due <= now => {
                    r.next_run_at = timing::next_after(&r.def.timing, due, now, zone);
                    if r.next_run_at.is_none() {
                        return Err(bad("Choose a new time first."));
                    }
                }
                Some(_) => {}
            }
            r.state = ScheduleState::Active;
        }
        _ => {}
    }
    r.calendar_offset = r.next_run_at.map_or(0, |n| zone.offset_secs(n));
    r.revision += 1;
    save(tx, &r)?;
    // Only a finished schedule carries a reason; one switched back on carries none.
    if r.state != ScheduleState::Completed {
        clear_reason(tx, &r.id)?;
    }
    Ok(view(tx, r))
}

/// Cancel a schedule (idempotent: a cancelled one is returned as it is).
pub fn cancel(tx: &Transaction<'_>, id: &str, revision: i64) -> Result<Schedule, SErr> {
    let mut r = load(tx, id)?;
    if r.state == ScheduleState::Cancelled {
        return Ok(view(tx, r));
    }
    if r.revision != revision {
        return Err(conflict("This schedule changed. Reload before editing."));
    }
    r.state = ScheduleState::Cancelled;
    r.next_run_at = None;
    r.revision += 1;
    save(tx, &r)?;
    Ok(view(tx, r))
}

/// Schedules, newest first. Cancelled and completed ones only when asked for.
pub fn list(tx: &Transaction<'_>, include_inactive: bool) -> Result<Vec<Schedule>, SErr> {
    let sql = if include_inactive {
        format!("SELECT {COLS} FROM schedules ORDER BY created_at DESC, id")
    } else {
        format!("SELECT {COLS} FROM schedules WHERE state IN ('active', 'paused') ORDER BY created_at DESC, id")
    };
    let mut st = tx.prepare(&sql)?;
    let rows = st.query_map([], row_of)?.collect::<Result<Vec<_>, _>>()?;
    Ok(rows.into_iter().map(|r| view(tx, r)).collect())
}

/// The newest 20 receipts of a schedule.
pub fn runs(tx: &Transaction<'_>, id: &str) -> Result<Vec<Run>, SErr> {
    let mut st = tx.prepare(
        "SELECT schedule_id, scheduled_at, started_at, status, chat_id, error FROM schedule_runs \
         WHERE schedule_id = ?1 ORDER BY scheduled_at DESC LIMIT 20",
    )?;
    let rows = st
        .query_map([id], |r| {
            Ok(Run {
                schedule_id: r.get(0)?,
                scheduled_at: r.get(1)?,
                started_at: r.get(2)?,
                status: RunStatus::parse(&r.get::<_, String>(3)?),
                chat_id: r.get(4)?,
                error: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// The chats this schedule's runs started that are still open and not side chats, oldest first
/// (`exclude` — the fresh chat of the run being chained — is never listed). Read through the
/// run receipts: a receipt **marked** `started_chat` (set by [`finish`] when the run created
/// its chat) lists unconditionally; an unmarked one — written before the mark existed — keeps
/// the clock rule it was written under, `created_at >= started_at`. That keeps out a chat the
/// schedule only ever **sent into**: an old Chat-destination receipt names a chat the person
/// chose themselves, and that chat predates the claim — it must never be treated as a run chat
/// and chained away or archived (a destination switched to New chat leaves such receipts behind).
/// The mark is what no clock correction can fake: if the machine's time was revised between a
/// claim and a later read, a marked run chat stays a run chat even when its `created_at` then
/// reads older than `started_at`. A chat another schedule still sends into is never a run chat
/// either: chaining it away would archive the chat that schedule feeds, so its runs go blocked
/// and it gets paused. Such a destination stays open however old its receipt under this
/// schedule reads.
pub fn run_chats(
    tx: &Transaction<'_>,
    schedule_id: &str,
    exclude: &str,
) -> rusqlite::Result<Vec<String>> {
    let mut st = tx.prepare(
        "SELECT DISTINCT r.chat_id FROM schedule_runs r JOIN chats c ON c.id = r.chat_id
         WHERE r.schedule_id = ?1 AND r.chat_id <> '' AND r.chat_id <> ?2
           AND c.archived = 0 AND c.side_source_id IS NULL
           AND (r.started_chat = 1 OR c.created_at >= r.started_at)
           AND NOT EXISTS (SELECT 1 FROM schedules s
                           WHERE s.id <> ?1 AND s.state IN ('active', 'paused')
                             AND json_valid(s.definition)
                             AND json_extract(s.definition, '$.chatId') = c.id)
         ORDER BY c.created_at, c.id",
    )?;
    let rows = st
        .query_map(params![schedule_id, exclude], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// One occurrence claimed this tick, ready to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    pub schedule_id: String,
    pub scheduled_at: i64,
    /// The chat to send into; empty when the run starts a new chat in `project_id`.
    pub chat_id: String,
    pub project_id: Option<String>,
    /// The board a new chat is shown on, when the schedule names one.
    pub board_id: Option<String>,
    /// The models a new chat may open on, first choice first.
    pub models: Vec<ModelChoice>,
    /// A new chat starts muted.
    pub muted: bool,
    /// The program to run first and the folder to run it in; its answer decides whether the
    /// message is sent.
    pub script: Option<(String, Option<String>)>,
    pub title: String,
    pub message: String,
    pub submission_id: String,
    /// The title and id of the chat that made the schedule, when it was another chat.
    pub created_by: Option<(String, String)>,
    /// It fires once, so its work is the maker's; what repeats belongs to nobody.
    pub once: bool,
    /// The end condition in words the receiving chat judges, when the schedule has one.
    pub end_words: Option<String>,
}

/// Whether a chat should not be sent a scheduled prompt right now: a turn is running, or it is about
/// to work by itself. A message left "not sent" there holds nothing back.
fn chat_busy(tx: &Transaction<'_>, chat: &helm_chats::types::ChatRecord) -> Result<bool, SErr> {
    if chat.status.is_busy() {
        return Ok(true);
    }
    Ok(helm_chats::recovery::about_to_work(tx, &chat.id)?)
}

/// Whether a project is archived, so its chats cannot be restored.
pub type Archived<'a> = dyn Fn(&Transaction<'_>, &str) -> rusqlite::Result<bool> + 'a;

/// A chat brought back because a one-off send was due in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Woken {
    pub chat_id: String,
    /// The schedule's name.
    pub title: String,
}

/// The chat a send meant for `id` belongs in now, and whether it is archived: a chat that rolled
/// over is followed to the newest of its line. `None` when the chat is gone.
fn current_chat(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<(String, bool)>> {
    let read = |id: &str| {
        tx.query_row(
            "SELECT archived, next_session_id FROM chats WHERE id = ?1",
            [id],
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()
    };
    let mut id = id.to_owned();
    let Some((mut archived, mut next)) = read(&id)? else {
        return Ok(None);
    };
    // Bounded, so a damaged line that loops cannot hold the tick.
    for _ in 0..1000 {
        let Some(n) = next.take().filter(|_| archived) else {
            break;
        };
        let Some(row) = read(&n)? else { break };
        id = n;
        (archived, next) = row;
    }
    Ok(Some((id, archived)))
}

/// Before the claim: see that a due send still has somewhere to go. A schedule whose chat rolled
/// over follows it. A one-off (no later run makes up for it) whose chat was archived brings the
/// chat back, unless its project is archived. What still has nowhere to go is blocked by the claim,
/// which tells the user.
pub fn wake_destinations(
    tx: &Transaction<'_>,
    now: i64,
    project_archived: &Archived<'_>,
) -> Result<Vec<Woken>, SErr> {
    let due: Vec<Row> = {
        let mut st = tx.prepare(&format!(
            "SELECT {COLS} FROM schedules WHERE state = 'active' AND next_run_at IS NOT NULL \
             AND next_run_at <= ?1"
        ))?;
        let rows = st
            .query_map([now], row_of)?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    let mut woken = Vec::new();
    for mut r in due {
        let into_a_chat = r.def.kind != ScheduleKind::Reminder
            && r.def.destination == Destination::Chat
            && sends(&r.def)
            && (r.def.kind != ScheduleKind::Script || r.def.script.is_some());
        if !into_a_chat {
            continue;
        }
        let Some((chat, archived)) = current_chat(tx, &r.def.chat_id)? else {
            continue;
        };
        if chat != r.def.chat_id {
            r.def.chat_id.clone_from(&chat);
            r.revision += 1;
            save(tx, &r)?;
        }
        if !archived || !matches!(r.def.timing, Timing::Once { .. }) {
            continue;
        }
        let project: Option<String> =
            tx.query_row("SELECT project_id FROM chats WHERE id = ?1", [&chat], |x| {
                x.get(0)
            })?;
        if let Some(p) = project {
            if project_archived(tx, &p)? {
                continue;
            }
        }
        if matches!(
            helm_chats::archive::restore_in_tx(tx, &chat, now)?,
            Ok(true)
        ) {
            woken.push(Woken {
                chat_id: chat,
                title: r.def.title,
            });
        }
    }
    Ok(woken)
}

/// Tell the user that a run's message did not go out, or may not have, with the message itself so
/// it can still be sent by hand.
fn post_unsent(
    tx: &Transaction<'_>,
    schedule_id: &str,
    title: &str,
    why: &str,
    message: &str,
    chat: Option<&str>,
    now: i64,
) -> Result<(), SErr> {
    let title = format!("\"{title}\" was not sent");
    let body = format!("{why} It was going to say:\n\n{message}");
    post_note(tx, schedule_id, &title, &body, chat, now)
}

/// Claim up to [`MAX_CLAIMS_PER_TICK`] due occurrences, oldest first, in one transaction.
///
/// - A destination chat that is busy is **not claimed**: the run waits and is tried again next tick.
/// - A destination that is gone or archived writes a `blocked` receipt, pauses the schedule and
///   posts a note to the user (see [`wake_destinations`], which runs first).
/// - Otherwise a `dispatching` receipt is written and the schedule moves to the first slot after
///   `now`, which is what folds every missed slot into this one run.
///
/// A slot already holding a receipt is not sent again; the schedule just advances. Returns the
/// sends to make and how many occurrences were claimed in all (blocked ones included).
///
/// Schedules that run a program are left to [`claim_scripts`].
pub fn claim_due(
    tx: &Transaction<'_>,
    zone: &dyn Zone,
    now: i64,
) -> Result<(Vec<Claim>, usize), SErr> {
    claim_kind(tx, zone, now, false)
}

/// Claim the due runs of schedules that run a program, by the rules of [`claim_due`]. A receipt
/// says `checking` while the program runs. A schedule whose last run is still going is not claimed,
/// so there is never more than one at a time; nor is one whose program the user has not approved.
pub fn claim_scripts(
    tx: &Transaction<'_>,
    zone: &dyn Zone,
    now: i64,
) -> Result<(Vec<Claim>, usize), SErr> {
    claim_kind(tx, zone, now, true)
}

/// Whether runs of the schedule open chats of their own.
fn starts_chats(def: &Definition) -> bool {
    def.destination == Destination::NewChat && sends(def)
}

/// Whether the schedule may not start another chat yet: the last one still waits for its first
/// turn, or a program found something within the hour. The program is not run meanwhile, because
/// it may report a thing only once; what it finds next covers the time in between. (The timing of
/// a schedule without a program is held to the hour when it is saved.)
fn chat_too_soon(tx: &Transaction<'_>, r: &Row, now: i64) -> rusqlite::Result<bool> {
    let hour_ago = now - MIN_NEW_CHAT_SECONDS as i64 * 1000;
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM schedule_runs r
             LEFT JOIN submissions s ON s.id = r.submission_id
             LEFT JOIN chats c ON c.id = s.chat_id
             WHERE r.schedule_id = ?1 AND r.started_chat = 1
               AND ((?2 AND r.started_at > ?3) OR (s.state = 'saved' AND c.archived = 0)))",
        params![r.id, r.def.kind == ScheduleKind::Script, hour_ago],
        |x| x.get(0),
    )
}

/// Whether a run of the schedule is still going.
fn running(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM schedule_runs \
         WHERE schedule_id = ?1 AND status IN ('checking', 'dispatching'))",
        [id],
        |r| r.get(0),
    )
}

fn claim_of(tx: &Transaction<'_>, r: &Row, slot: i64, submission_id: String) -> Claim {
    Claim {
        schedule_id: r.id.clone(),
        scheduled_at: slot,
        chat_id: r.def.chat_id.clone(),
        project_id: r.def.project_id.clone(),
        board_id: r.def.board_id.clone(),
        models: r.def.models.clone(),
        muted: r.def.muted,
        script: r.def.script.clone().map(|command| {
            let folder = check_folder(tx, &r.def.chat_id, r.def.project_id.as_deref());
            (command, folder)
        }),
        title: r.def.title.clone(),
        message: r.def.message.clone(),
        submission_id,
        created_by: created_by(tx, r),
        once: matches!(r.def.timing, Timing::Once { .. }),
        end_words: r.def.end_words.clone(),
    }
}

fn claim_kind(
    tx: &Transaction<'_>,
    zone: &dyn Zone,
    now: i64,
    scripts: bool,
) -> Result<(Vec<Claim>, usize), SErr> {
    let first = if scripts {
        RunStatus::Checking
    } else {
        RunStatus::Dispatching
    };
    let due: Vec<Row> = {
        let mut st = tx.prepare(&format!(
            "SELECT {COLS} FROM schedules WHERE state = 'active' AND next_run_at IS NOT NULL \
             AND next_run_at <= ?1 ORDER BY next_run_at, id LIMIT {MAX_SCHEDULES}"
        ))?;
        let rows = st
            .query_map([now], row_of)?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    let mut claims = Vec::new();
    let mut claimed = 0usize;
    for mut r in due {
        if claimed >= MAX_CLAIMS_PER_TICK {
            break;
        }
        let Some(slot) = r.next_run_at else { continue };
        if scripts != (r.def.kind == ScheduleKind::Script) {
            continue;
        }
        if scripts && (r.def.script.is_none() || running(tx, &r.id)?) {
            continue;
        }
        // A due run that would start a chat waits for the chat before it, as one for an existing
        // chat waits for that chat.
        if starts_chats(&r.def) && chat_too_soon(tx, &r, now)? {
            continue;
        }
        if r.def.kind == ScheduleKind::Reminder {
            // A note to the user: nothing is sent, so there is no chat to wait for.
            let sid = submission_id(&r.id, slot);
            let fresh = insert_receipt(
                tx,
                &r.id,
                slot,
                now,
                RunStatus::Started,
                &r.def.chat_id,
                &sid,
                None,
            )?;
            if fresh {
                post_reminder(tx, &r, now)?;
            }
            advance(&mut r, slot, now, zone);
            if fresh {
                count_started(tx, &mut r, now)?;
            }
            save(tx, &r)?;
            prune(tx, &r.id)?;
            claimed += 1;
            continue;
        }
        if r.def.destination == Destination::NewChat || !sends(&r.def) {
            // Each run starts its own chat, or none, so no existing chat can be busy or gone.
            let sid = submission_id(&r.id, slot);
            let fresh = insert_receipt(tx, &r.id, slot, now, first, "", &sid, None)?;
            advance(&mut r, slot, now, zone);
            save(tx, &r)?;
            prune(tx, &r.id)?;
            claimed += 1;
            if fresh {
                claims.push(claim_of(tx, &r, slot, sid));
            }
            continue;
        }
        let chat = helm_chats::store::get_chat(tx, &r.def.chat_id, 0)?;
        let usable = chat.as_ref().filter(|c| !c.archived);
        let sid = submission_id(&r.id, slot);
        let Some(chat) = usable else {
            let moved = || {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM chat_moves_out WHERE chat_id = ?1)",
                    [&r.def.chat_id],
                    |r| r.get(0),
                )
            };
            let why = if chat.is_some() {
                "The chat is archived."
            } else if moved()? {
                "The chat moved to another PC."
            } else {
                "The chat no longer exists."
            };
            insert_receipt(
                tx,
                &r.id,
                slot,
                now,
                RunStatus::Blocked,
                &r.def.chat_id,
                &sid,
                Some(why),
            )?;
            r.state = ScheduleState::Paused;
            r.revision += 1;
            save(tx, &r)?;
            let open = chat.is_some().then_some(r.def.chat_id.as_str());
            let why = format!("{why} The schedule is paused.");
            post_unsent(tx, &r.id, &r.def.title, &why, &r.def.message, open, now)?;
            claimed += 1;
            continue;
        };
        if chat_busy(tx, chat)? {
            continue;
        }
        let fresh = insert_receipt(tx, &r.id, slot, now, first, &r.def.chat_id, &sid, None)?;
        advance(&mut r, slot, now, zone);
        save(tx, &r)?;
        prune(tx, &r.id)?;
        claimed += 1;
        if fresh {
            claims.push(claim_of(tx, &r, slot, sid));
        }
    }
    Ok((claims, claimed))
}

/// Move a schedule on to the first slot after `now` (which folds every missed slot into the run
/// just claimed), or finish it when it has none.
fn advance(r: &mut Row, slot: i64, now: i64, zone: &dyn Zone) {
    r.next_run_at = timing::next_after(&r.def.timing, slot, now, zone);
    if r.next_run_at.is_none() {
        r.state = ScheduleState::Completed;
    }
    r.calendar_offset = r.next_run_at.map_or(0, |n| zone.offset_secs(n));
    r.revision += 1;
}

fn created_by(tx: &Transaction<'_>, r: &Row) -> Option<(String, String)> {
    let id = r.def.created_by_chat.as_deref()?;
    Some((chat_title(tx, id), id.to_owned()))
}

/// Reminders kept; the oldest go first.
const KEEP_REMINDERS: i64 = 200;

fn post_reminder(tx: &Transaction<'_>, r: &Row, now: i64) -> Result<(), SErr> {
    let chat = Some(r.def.chat_id.as_str()).filter(|c| !c.is_empty());
    post_note(tx, &r.id, &r.def.title, &r.def.message, chat, now)
}

/// A note for the user, kept with the reminders until dismissed.
fn post_note(
    tx: &Transaction<'_>,
    schedule_id: &str,
    title: &str,
    message: &str,
    chat: Option<&str>,
    now: i64,
) -> Result<(), SErr> {
    tx.execute(
        "INSERT INTO schedule_reminders(id, schedule_id, title, message, chat_id, created_at)          VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            uuid::Uuid::new_v4().to_string(),
            schedule_id,
            title,
            message,
            chat,
            now
        ],
    )?;
    tx.execute(
        "DELETE FROM schedule_reminders WHERE id NOT IN          (SELECT id FROM schedule_reminders ORDER BY created_at DESC, id LIMIT ?1)",
        [KEEP_REMINDERS],
    )?;
    Ok(())
}

/// A note from another part of Helm, shown and dismissed like a reminder.
pub fn post_host_note(
    tx: &Transaction<'_>,
    from: &str,
    title: &str,
    message: &str,
    now: i64,
) -> Result<(), SErr> {
    post_note(tx, from, title, message, None, now)
}

/// The reminders not yet dismissed, newest first.
pub fn reminders(tx: &Transaction<'_>) -> Result<Vec<Reminder>, SErr> {
    let mut st = tx.prepare(
        "SELECT id, schedule_id, title, message, chat_id, created_at FROM schedule_reminders          ORDER BY created_at DESC, id",
    )?;
    let rows = st
        .query_map([], |r| {
            Ok(Reminder {
                id: r.get(0)?,
                schedule_id: r.get(1)?,
                title: r.get(2)?,
                message: r.get(3)?,
                chat_id: r.get(4)?,
                chat_title: String::new(),
                created_at: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .map(|mut r| {
            if let Some(c) = &r.chat_id {
                r.chat_title = chat_title(tx, c);
            }
            r
        })
        .collect())
}

/// Dismiss one reminder, or all of them with `None`. Returns how many went.
pub fn dismiss_reminders(tx: &Transaction<'_>, id: Option<&str>) -> Result<usize, SErr> {
    Ok(match id {
        Some(id) => tx.execute("DELETE FROM schedule_reminders WHERE id = ?1", [id])?,
        None => tx.execute("DELETE FROM schedule_reminders", [])?,
    })
}

#[allow(clippy::too_many_arguments)]
fn insert_receipt(
    tx: &Transaction<'_>,
    schedule_id: &str,
    slot: i64,
    now: i64,
    status: RunStatus,
    chat_id: &str,
    submission_id: &str,
    error: Option<&str>,
) -> Result<bool, SErr> {
    let n = tx.execute(
        "INSERT OR IGNORE INTO schedule_runs(schedule_id, scheduled_at, started_at, status, chat_id, submission_id, error) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![schedule_id, slot, now, status.as_str(), chat_id, submission_id, error],
    )?;
    Ok(n == 1)
}

/// Keep the newest [`KEEP_RUNS`] receipts of a schedule.
fn prune(tx: &Transaction<'_>, id: &str) -> Result<(), SErr> {
    tx.execute(
        "DELETE FROM schedule_runs WHERE schedule_id = ?1 AND scheduled_at NOT IN \
         (SELECT scheduled_at FROM schedule_runs WHERE schedule_id = ?1 ORDER BY scheduled_at DESC LIMIT ?2)",
        params![id, KEEP_RUNS],
    )?;
    Ok(())
}

/// Give a claimed slot back after a send that was refused for now (the chat is stopping, or too
/// many chats are working): the receipt goes and the schedule returns to the slot, so the next
/// tick claims it again. A schedule the user paused or cancelled meanwhile stays as it is.
pub fn release(tx: &Transaction<'_>, zone: &dyn Zone, claim: &Claim) -> Result<(), SErr> {
    give_back(tx, zone, &claim.schedule_id, claim.scheduled_at)
}

fn give_back(tx: &Transaction<'_>, zone: &dyn Zone, id: &str, slot: i64) -> Result<(), SErr> {
    tx.execute(
        "DELETE FROM schedule_runs WHERE schedule_id = ?1 AND scheduled_at = ?2 \
         AND status IN ('dispatching', 'checking')",
        params![id, slot],
    )?;
    let mut r = match load(tx, id) {
        Ok(r) => r,
        Err(SErr::Api(e)) if e.code == "not_found" => return Ok(()),
        Err(e) => return Err(e),
    };
    let moved_on = r.next_run_at.is_none_or(|n| n > slot);
    if going(tx, &r) && moved_on {
        r.state = ScheduleState::Active;
        r.next_run_at = Some(slot);
        r.calendar_offset = zone.offset_secs(slot);
        r.revision += 1;
        save(tx, &r)?;
    }
    Ok(())
}

/// Whether the schedule still wants the run it was claimed for: it is on, or that run was its
/// last. One paused, cancelled or ended since does not.
fn going(tx: &Transaction<'_>, r: &Row) -> bool {
    match r.state {
        ScheduleState::Active => true,
        ScheduleState::Completed => progress(tx, &r.id).1.is_none(),
        ScheduleState::Paused | ScheduleState::Cancelled => false,
    }
}

/// The program of a claimed run has said there is something to send: move the receipt on to the
/// send. False when the schedule was paused, cancelled or ended while the program ran.
pub fn begin_send(tx: &Transaction<'_>, claim: &Claim) -> Result<bool, SErr> {
    let r = load(tx, &claim.schedule_id)?;
    if !going(tx, &r) {
        return Ok(false);
    }
    tx.execute(
        "UPDATE schedule_runs SET status = 'dispatching' WHERE schedule_id = ?1 AND scheduled_at = ?2",
        params![claim.schedule_id, claim.scheduled_at],
    )?;
    Ok(true)
}

/// Whether the user has been told that the schedule's program does not work, since it last did.
pub fn told_broken(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM schedule_progress WHERE schedule_id = ?1 AND broken = 1)",
        [id],
        |r| r.get(0),
    )
}

fn set_told_broken(tx: &Transaction<'_>, id: &str, told: bool) -> Result<(), SErr> {
    ensure_progress(tx, id)?;
    tx.execute(
        "UPDATE schedule_progress SET broken = ?2 WHERE schedule_id = ?1",
        params![id, told],
    )?;
    Ok(())
}

/// The program of a schedule with no message did not work: the run failed, and the user gets one
/// note until it has worked again.
pub fn fail_script(tx: &Transaction<'_>, claim: &Claim, why: &str, now: i64) -> Result<(), SErr> {
    if !told_broken(tx, &claim.schedule_id)? {
        let title = format!("\"{}\" did not work", claim.title);
        post_note(tx, &claim.schedule_id, &title, why, None, now)?;
        set_told_broken(tx, &claim.schedule_id, true)?;
    }
    finish(tx, claim, RunStatus::Failed, Some(why), None)
}

/// At startup: a program Helm closed on gave no answer and nothing was sent, so its slot goes back
/// and it runs again, as a run missed while Helm was closed does. Returns how many.
pub fn recover_scripts(tx: &Transaction<'_>, zone: &dyn Zone) -> Result<usize, SErr> {
    let stuck: Vec<(String, i64)> = {
        let mut st = tx.prepare(
            "SELECT schedule_id, scheduled_at FROM schedule_runs WHERE status = 'checking'",
        )?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    for (id, slot) in &stuck {
        give_back(tx, zone, id, *slot)?;
    }
    Ok(stuck.len())
}

/// Record how a claimed send ended (the error is cut to 240 characters) and the chat a new-chat
/// run started. Naming a chat this way is also the receipt's mark that **the run created that
/// chat** (`started_chat`), the one fact [`run_chats`] needs. An update that names no new chat
/// leaves the existing mark alone.
pub fn finish(
    tx: &Transaction<'_>,
    claim: &Claim,
    status: RunStatus,
    error: Option<&str>,
    chat_id: Option<&str>,
) -> Result<(), SErr> {
    let error = error.map(|e| e.chars().take(MAX_ERROR).collect::<String>());
    tx.execute(
        "UPDATE schedule_runs SET status = ?3, error = ?4, chat_id = COALESCE(?5, chat_id),
         started_chat = CASE WHEN ?5 IS NULL THEN started_chat ELSE 1 END
         WHERE schedule_id = ?1 AND scheduled_at = ?2",
        params![
            claim.schedule_id,
            claim.scheduled_at,
            status.as_str(),
            error,
            chat_id
        ],
    )?;
    // A one-off has no later run, so a send that failed is said out loud. (A program with no
    // message has its own note, from `fail_script`.)
    if status == RunStatus::Failed && claim.once && !claim.message.trim().is_empty() {
        let why = error.as_deref().unwrap_or("The send failed.");
        let chat = Some(claim.chat_id.as_str()).filter(|c| !c.is_empty());
        let now = helm_core::now_ms();
        post_unsent(
            tx,
            &claim.schedule_id,
            &claim.title,
            why,
            &claim.message,
            chat,
            now,
        )?;
    }
    // A message that went out with an error says the program is broken; a run without one says it
    // works.
    if claim.script.is_some() && matches!(status, RunStatus::Started | RunStatus::NothingToDo) {
        set_told_broken(tx, &claim.schedule_id, error.is_some())?;
    }
    // A program with no message never starts a chat, so for it a run that worked is what counts.
    let quiet = status == RunStatus::NothingToDo && claim.message.trim().is_empty();
    if status == RunStatus::Started || quiet {
        let mut r = load(tx, &claim.schedule_id)?;
        count_started(tx, &mut r, helm_core::now_ms())?;
        save(tx, &r)?;
    }
    Ok(())
}

/// At startup: a receipt still `dispatching` belongs to a send Helm closed in the middle of. If
/// the chat holds the submission (the id is the slot's own) it was delivered; otherwise nobody can
/// tell, and it becomes `uncertain` and is never replayed.
pub fn recover(tx: &Transaction<'_>) -> Result<usize, SErr> {
    let stuck: Vec<(String, i64, String)> = {
        let mut st = tx.prepare(
            "SELECT schedule_id, scheduled_at, submission_id FROM schedule_runs WHERE status = 'dispatching'",
        )?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    for (id, slot, sub) in &stuck {
        let landed: bool = tx
            .query_row("SELECT 1 FROM submissions WHERE id = ?1", [sub], |_| {
                Ok(true)
            })
            .optional()?
            .unwrap_or(false);
        let (status, note) = if landed {
            (RunStatus::Started, None)
        } else {
            (
                RunStatus::Uncertain,
                Some("Helm closed during the send; not replayed."),
            )
        };
        tx.execute(
            "UPDATE schedule_runs SET status = ?3, error = ?4 WHERE schedule_id = ?1 AND scheduled_at = ?2",
            params![id, slot, status.as_str(), note],
        )?;
        let Ok(mut r) = load(tx, id) else { continue };
        if status == RunStatus::Started {
            count_started(tx, &mut r, helm_core::now_ms())?;
            save(tx, &r)?;
        } else if matches!(r.def.timing, Timing::Once { .. }) {
            let why = "Helm closed during the send, so it may not have arrived.";
            let chat = Some(r.def.chat_id.as_str()).filter(|c| !c.is_empty());
            let now = helm_core::now_ms();
            post_unsent(tx, id, &r.def.title, why, &r.def.message, chat, now)?;
        }
    }
    Ok(stuck.len())
}

/// When the next run of any active schedule is due (None when nothing is waiting): the shell
/// keeps the machine awake ahead of a run that is close. A schedule whose program is not approved
/// has none, nor has one that may not open its next chat yet, however long ago that was due.
pub fn soonest_next_run(tx: &Transaction<'_>, now: i64) -> Result<Option<i64>, SErr> {
    let mut st = tx.prepare(&format!(
        "SELECT {COLS} FROM schedules WHERE state = 'active' AND next_run_at IS NOT NULL \
         ORDER BY next_run_at"
    ))?;
    for r in st.query_map([], row_of)? {
        let r = r?;
        let stands = (r.def.kind == ScheduleKind::Script && r.def.script.is_none())
            || (starts_chats(&r.def) && chat_too_soon(tx, &r, now)?);
        if !stands {
            return Ok(r.next_run_at);
        }
    }
    Ok(None)
}

/// Weekly, monthly and whole-day schedules follow the clock: when the UTC offset at the next run
/// no longer matches the one remembered (a daylight-saving change, a new timezone), the next run
/// is worked out again.
/// Returns how many were moved.
pub fn refresh_calendar(tx: &Transaction<'_>, zone: &dyn Zone, now: i64) -> Result<usize, SErr> {
    let rows: Vec<Row> = {
        let mut st = tx.prepare(&format!(
            "SELECT {COLS} FROM schedules WHERE state = 'active' AND next_run_at IS NOT NULL AND next_run_at > ?1"
        ))?;
        let rows = st
            .query_map([now], row_of)?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    let mut moved = 0;
    for mut r in rows {
        let Some(next) = r
            .next_run_at
            .filter(|_| timing::follows_clock(&r.def.timing))
        else {
            continue;
        };
        if zone.offset_secs(next) == r.calendar_offset {
            continue;
        }
        r.next_run_at = timing::replan(&r.def.timing, now, zone);
        r.calendar_offset = r.next_run_at.map_or(0, |n| zone.offset_secs(n));
        r.revision += 1;
        save(tx, &r)?;
        moved += 1;
    }
    Ok(moved)
}

// ---- Ending a schedule by itself -----------------------------------------------------------
//
// A schedule that finishes keeps the state `completed` (it never fires again) and carries a reason
// in `schedule_progress`. A schedule that simply ran out of times is completed with no reason.

pub const REASON_END_TIME: &str = "reached its end time";
pub const REASON_CONDITION: &str = "its end condition was met";
const REASON_AGENT: &str = "ended by the agent";

fn ensure_progress(tx: &Transaction<'_>, id: &str) -> Result<(), SErr> {
    tx.execute(
        "INSERT OR IGNORE INTO schedule_progress(schedule_id) VALUES (?1)",
        [id],
    )?;
    Ok(())
}

fn clear_reason(tx: &Transaction<'_>, id: &str) -> Result<(), SErr> {
    tx.execute(
        "UPDATE schedule_progress SET ended_reason = NULL, ended_at = NULL WHERE schedule_id = ?1",
        [id],
    )?;
    Ok(())
}

/// Finish a schedule with a reason. The row is changed in memory; the caller saves it.
fn finish_row(tx: &Transaction<'_>, r: &mut Row, reason: &str, at: i64) -> Result<(), SErr> {
    ensure_progress(tx, &r.id)?;
    tx.execute(
        "UPDATE schedule_progress SET ended_reason = ?2, ended_at = ?3 WHERE schedule_id = ?1",
        params![r.id, reason, at],
    )?;
    r.state = ScheduleState::Completed;
    r.next_run_at = None;
    r.calendar_offset = 0;
    r.revision += 1;
    Ok(())
}

/// Count one run that started, and finish the schedule when that was its last. A run that was
/// skipped, blocked, refused or failed never reaches here. The row is changed in memory; the
/// caller saves it.
fn count_started(tx: &Transaction<'_>, r: &mut Row, now: i64) -> Result<(), SErr> {
    ensure_progress(tx, &r.id)?;
    tx.execute(
        "UPDATE schedule_progress SET run_count = run_count + 1 WHERE schedule_id = ?1",
        [&r.id],
    )?;
    let (n, _) = progress(tx, &r.id);
    if r.def.max_runs.is_some_and(|m| n >= m)
        && matches!(r.state, ScheduleState::Active | ScheduleState::Completed)
    {
        let reason = format!("ran {n} {}", if n == 1 { "time" } else { "times" });
        finish_row(tx, r, &reason, now)?;
    }
    Ok(())
}

/// Finish a schedule because its agent said so (idempotent: one that already finished is returned
/// as it is). `why` is the agent's own short note, kept after the fixed words.
pub fn end(tx: &Transaction<'_>, id: &str, why: Option<&str>, now: i64) -> Result<Schedule, SErr> {
    let mut r = load(tx, id)?;
    match r.state {
        ScheduleState::Completed => return Ok(view(tx, r)),
        ScheduleState::Cancelled => return Err(conflict("A cancelled schedule cannot be ended.")),
        ScheduleState::Active | ScheduleState::Paused => {}
    }
    let note: String = why
        .map(|w| {
            w.chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect::<String>()
                .trim()
                .to_owned()
        })
        .unwrap_or_default();
    let reason = if note.is_empty() {
        REASON_AGENT.to_owned()
    } else {
        format!("{REASON_AGENT}: {note}")
    };
    finish_row(tx, &mut r, &reason, now)?;
    save(tx, &r)?;
    Ok(view(tx, r))
}

/// Finish every active or paused schedule whose end time has come, at that time and not at its next
/// due run. A run that was due before the end time but not yet made is not made up. Returns how
/// many finished.
pub fn end_expired(tx: &Transaction<'_>, now: i64) -> Result<usize, SErr> {
    let rows: Vec<Row> = {
        let mut st = tx.prepare(&format!(
            "SELECT {COLS} FROM schedules WHERE state IN ('active', 'paused') AND json_valid(definition) \
             AND json_extract(definition, '$.endAt') IS NOT NULL AND json_extract(definition, '$.endAt') <= ?1"
        ))?;
        let rows = st
            .query_map([now], row_of)?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    let n = rows.len();
    for mut r in rows {
        let at = r.def.end_at.unwrap_or(now);
        finish_row(tx, &mut r, REASON_END_TIME, at)?;
        save(tx, &r)?;
    }
    Ok(n)
}

/// Switch a finished schedule back on (Undo of an ending). The cause of the ending is dropped so
/// it does not end again at once; the answer says what was dropped. A schedule with no time left
/// to run comes back paused.
pub fn reopen(
    tx: &Transaction<'_>,
    zone: &dyn Zone,
    now: i64,
    id: &str,
    revision: i64,
) -> Result<Reopened, SErr> {
    let mut r = load(tx, id)?;
    let (n, reason) = progress(tx, id);
    let reason = reason.filter(|_| r.state == ScheduleState::Completed);
    let Some(reason) = reason else {
        return Err(conflict("That schedule has not finished by itself."));
    };
    if r.revision != revision {
        return Err(conflict("This schedule changed. Reload before editing."));
    }
    let mut note = None;
    if reason == REASON_END_TIME {
        r.def.end_at = None;
        note = Some("Its end time is still in the past, so it was dropped.".to_owned());
    } else if reason == REASON_CONDITION {
        r.def.end_script = None;
        note = Some("Its end condition was dropped so it does not end again at once.".to_owned());
    } else if r.def.max_runs.is_some_and(|m| n >= m) {
        r.def.max_runs = None;
        note = Some(format!("Its limit of {n} runs was dropped."));
    }
    clear_reason(tx, id)?;
    match timing::first_run(&r.def.timing, now, zone) {
        Some(next) => {
            r.next_run_at = Some(next);
            r.state = ScheduleState::Active;
        }
        None => {
            r.next_run_at = None;
            r.state = ScheduleState::Paused;
            let more = "It has no time left to run, so it is paused: choose a new time.";
            note = Some(note.map_or_else(|| more.to_owned(), |n| format!("{n} {more}")));
        }
    }
    r.calendar_offset = r.next_run_at.map_or(0, |n| zone.offset_secs(n));
    r.revision += 1;
    save(tx, &r)?;
    Ok(Reopened {
        schedule: view(tx, r),
        note,
    })
}

/// A check the scheduler should make: the schedule, the slot it is about to run (none for the check
/// after a run), the program and the folder to run it in (the schedule's chat's or project's; none
/// when it has neither).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckJob {
    pub schedule_id: String,
    pub slot: Option<i64>,
    pub command: String,
    pub folder: Option<String>,
}

/// The folder a schedule's check runs in: the folder of the chat it sends into, else its project's.
fn check_folder(tx: &Transaction<'_>, chat_id: &str, project_id: Option<&str>) -> Option<String> {
    let chat = (!chat_id.is_empty())
        .then(|| helm_chats::store::get_chat(tx, chat_id, 0).ok().flatten())
        .flatten()
        .map(|c| c.cwd);
    let project = || {
        project_id.and_then(|p| {
            tx.query_row("SELECT path FROM projects WHERE id = ?1", [p], |r| {
                r.get::<_, Option<String>>(0)
            })
            .ok()
            .flatten()
        })
    };
    chat.filter(|c| !c.is_empty())
        .or_else(project)
        .filter(|f| !f.is_empty())
}

/// The checks to make before due runs: active schedules with a check program whose next run is due
/// and whose slot has not been checked yet (so a run that waits for a busy chat is checked once).
pub fn due_checks(tx: &Transaction<'_>, now: i64) -> Result<Vec<CheckJob>, SErr> {
    let mut st = tx.prepare(
        "SELECT s.id, s.next_run_at, json_extract(s.definition, '$.endScript'), \
                json_extract(s.definition, '$.chatId'), json_extract(s.definition, '$.projectId') \
         FROM schedules s \
         LEFT JOIN schedule_progress p ON p.schedule_id = s.id \
         WHERE s.state = 'active' AND s.next_run_at IS NOT NULL AND s.next_run_at <= ?1 \
           AND json_valid(s.definition) AND json_extract(s.definition, '$.endScript') IS NOT NULL \
           AND (p.checked_slot IS NULL OR p.checked_slot <> s.next_run_at) \
         ORDER BY s.next_run_at, s.id",
    )?;
    let rows = st
        .query_map([now], |r| {
            Ok((
                CheckJob {
                    schedule_id: r.get(0)?,
                    slot: Some(r.get(1)?),
                    command: r.get(2)?,
                    folder: None,
                },
                r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                r.get::<_, Option<String>>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .map(|(job, chat, project)| CheckJob {
            folder: check_folder(tx, &chat, project.as_deref()),
            ..job
        })
        .collect())
}

/// The check to make after a run, when the schedule is still going and has a check program.
pub fn check_after_run(tx: &Transaction<'_>, id: &str) -> Result<Option<CheckJob>, SErr> {
    let r = match load(tx, id) {
        Ok(r) => r,
        Err(SErr::Api(e)) if e.code == "not_found" => return Ok(None),
        Err(e) => return Err(e),
    };
    if !matches!(r.state, ScheduleState::Active | ScheduleState::Paused) {
        return Ok(None);
    }
    let folder = check_folder(tx, &r.def.chat_id, r.def.project_id.as_deref());
    Ok(r.def.end_script.map(|command| CheckJob {
        schedule_id: id.to_owned(),
        slot: None,
        command,
        folder,
    }))
}

/// Act on what a check said. A check that was met finishes the schedule. One that was not, or that
/// could not be made, keeps it going; a check that could not be made posts one note (until a check
/// is made again), because a broken program is something the person should hear of once.
pub fn settle_check(
    tx: &Transaction<'_>,
    job: &CheckJob,
    outcome: &check::Outcome,
    now: i64,
) -> Result<bool, SErr> {
    let mut r = load(tx, &job.schedule_id)?;
    ensure_progress(tx, &r.id)?;
    if let Some(slot) = job.slot {
        tx.execute(
            "UPDATE schedule_progress SET checked_slot = ?2 WHERE schedule_id = ?1",
            params![r.id, slot],
        )?;
    }
    match outcome {
        check::Outcome::Met if matches!(r.state, ScheduleState::Active | ScheduleState::Paused) => {
            finish_row(tx, &mut r, REASON_CONDITION, now)?;
            save(tx, &r)?;
            Ok(true)
        }
        check::Outcome::Met => Ok(false),
        check::Outcome::NotMet => {
            tx.execute(
                "UPDATE schedule_progress SET warned = 0 WHERE schedule_id = ?1",
                [&r.id],
            )?;
            Ok(false)
        }
        check::Outcome::Failed(why) => {
            let warned: i64 = tx.query_row(
                "SELECT warned FROM schedule_progress WHERE schedule_id = ?1",
                [&r.id],
                |x| x.get(0),
            )?;
            if warned == 0 {
                tx.execute(
                    "UPDATE schedule_progress SET warned = 1 WHERE schedule_id = ?1",
                    [&r.id],
                )?;
                let title = format!("Could not check \"{}\"", r.def.title);
                let message = format!("{why} The schedule keeps running without it.");
                post_note(tx, &r.id, &title, &message, None, now)?;
            }
            Ok(false)
        }
    }
}

/// The programs of one schedule: the one it runs at each due time, and the one that checks whether
/// it is done.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Programs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_script: Option<String>,
}

/// The programs of the schedules that have any, by schedule id.
pub fn programs(tx: &Transaction<'_>) -> Result<BTreeMap<String, Programs>, SErr> {
    let mut st = tx.prepare(
        "SELECT id, json_extract(definition, '$.script'), json_extract(definition, '$.endScript') \
         FROM schedules WHERE state <> 'cancelled' AND json_valid(definition) \
           AND COALESCE(json_extract(definition, '$.script'), \
                        json_extract(definition, '$.endScript')) IS NOT NULL",
    )?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                Programs {
                    script: r.get(1)?,
                    end_script: r.get(2)?,
                },
            ))
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

/// Set or clear one schedule's programs. This is the path an approved change takes; each program
/// is checked the way an editor's is.
pub fn set_programs(tx: &Transaction<'_>, id: &str, p: Programs) -> Result<(), SErr> {
    let mut r = load(tx, id)?;
    if r.state == ScheduleState::Cancelled {
        return Err(conflict("A cancelled schedule cannot be changed."));
    }
    if p.script.is_some() && r.def.kind != ScheduleKind::Script {
        return Err(bad(
            "Only a schedule of kind script runs a program at its times.",
        ));
    }
    let before = r.def.clone();
    r.def.script = p.script;
    r.def.end_script = p.end_script;
    check_work(&mut r.def)?;
    check_ends(&mut r.def, 0, false)?;
    if r.def == before {
        return Ok(());
    }
    r.revision += 1;
    save(tx, &r)?;
    Ok(())
}
