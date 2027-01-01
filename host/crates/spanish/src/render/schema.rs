//! The tables of the rendering part. All of them are side tables: nothing here touches a chat's
//! own rows, and a chat's deletion takes its renderings with it.
//!
//! - `es_rendering`: one Spanish rendering per (reader, kind, mode, text, pitch version). The text
//!   is keyed by its hash, so a desktop and a phone showing the same words share one. `spanish`
//!   holds the translator's answer with placeholders still in it (the pieces they stand for are
//!   in `spans`), so the words can be read against the reader's strengths at any later time
//!   without the original text.
//! - `es_span`: a selection translated on its own.
//! - `es_phone`: the messages the phone showed, so what the phone sends back can be tied to a
//!   rendering, and each rendering is sent once.
//! - `es_word`: what a sentence's words mean in it, for the word card.
//! - `es_lesson`: a "Learn more" lesson about a selection, with its parts and sections.
//! - `es_vote`: the reader's up or down on one section of a lesson, with everything an agent
//!   needs to read it later and mark it handled.

use super::protect::Span;
use super::types::{EsCheck, EsFix, EsLessonPart, EsLessonSection, EsMode};
use crate::learner::types::Glossed;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

/// The most renderings kept for one reader; the oldest are removed when the service starts.
pub const KEEP_RENDERINGS: i64 = 20_000;
/// The most phone messages remembered for one reader.
pub const KEEP_PHONE: i64 = 2_000;
/// The most lessons kept for one reader; the oldest are removed when the service starts (and the
/// votes of the removed lessons with them).
pub const KEEP_LESSONS: i64 = 2_000;
/// Selections older than this are removed when the service starts.
const KEEP_SPAN_DAYS: i64 = 30;
/// The most sentences whose word answers are kept.
const KEEP_WORDS: i64 = 20_000;

type R<T> = rusqlite::Result<T>;

pub fn init(tx: &Transaction<'_>) -> R<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS es_rendering (
             id          INTEGER PRIMARY KEY,
             profile_id  TEXT NOT NULL,
             kind        TEXT NOT NULL,
             mode        TEXT NOT NULL,
             text_sha    TEXT NOT NULL,
             version     INTEGER NOT NULL,
             band        TEXT NOT NULL,
             state       TEXT NOT NULL,
             spanish     TEXT,
             words       TEXT,
             spans       TEXT,
             kept        TEXT,
             fixes       TEXT,
             grammar     TEXT,
             check_json  TEXT,
             reason      TEXT,
             chat_id     TEXT REFERENCES chats(id) ON DELETE CASCADE,
             message_id  INTEGER,
             created_at  INTEGER NOT NULL,
             UNIQUE (profile_id, kind, mode, text_sha, version)
         );
         CREATE INDEX IF NOT EXISTS es_rendering_by_text ON es_rendering(profile_id, kind, text_sha);
         CREATE INDEX IF NOT EXISTS es_rendering_by_chat ON es_rendering(chat_id);
         CREATE TABLE IF NOT EXISTS es_span (
             id          INTEGER PRIMARY KEY,
             profile_id  TEXT NOT NULL,
             text_sha    TEXT NOT NULL,
             to_lang     TEXT NOT NULL,
             band        TEXT NOT NULL,
             state       TEXT NOT NULL,
             result      TEXT,
             reason      TEXT,
             created_at  INTEGER NOT NULL,
             UNIQUE (profile_id, text_sha, to_lang, band)
         );
         CREATE TABLE IF NOT EXISTS es_phone (
             profile_id    TEXT NOT NULL,
             phone_id      TEXT NOT NULL,
             kind          TEXT NOT NULL,
             text_sha      TEXT NOT NULL,
             chat_id       TEXT,
             message_id    INTEGER,
             sent_version  INTEGER,
             PRIMARY KEY (profile_id, phone_id)
         );
         -- What a sentence's words mean in it, so a hover is instant and the same sentence is
         -- never asked twice: one row per sentence, the entries for the words asked about so far.
         CREATE TABLE IF NOT EXISTS es_word (
             text_sha    TEXT PRIMARY KEY,
             result      TEXT NOT NULL,
             created_at  INTEGER NOT NULL
         );
         -- A 'Learn more' lesson about one selection in one sentence: opening it again is
         -- instant, and 'make it again' resets the row. The parts and the sections are JSON, the
         -- sections joining as each arrives.
         CREATE TABLE IF NOT EXISTS es_lesson (
             id            INTEGER PRIMARY KEY,
             profile_id    TEXT NOT NULL,
             text_sha      TEXT NOT NULL,
             sentence_sha  TEXT NOT NULL,
             state         TEXT NOT NULL,
             selection     TEXT NOT NULL,
             sentence      TEXT,
             english       TEXT,
             parts         TEXT,
             sections      TEXT,
             model         TEXT,
             guide_version TEXT,
             reason        TEXT,
             created_at    INTEGER NOT NULL,
             updated_at    INTEGER NOT NULL,
             UNIQUE (profile_id, text_sha, sentence_sha)
         );
         -- The reader's vote on one section of a lesson, with the selection, the sentence, the
         -- whole section, the model, the guide version and the time beside it, so a scheduled
         -- review can find the patterns and mark them handled.
         CREATE TABLE IF NOT EXISTS es_vote (
             id            INTEGER PRIMARY KEY,
             profile_id    TEXT NOT NULL,
             lesson_id     INTEGER NOT NULL REFERENCES es_lesson(id) ON DELETE CASCADE,
             section       INTEGER NOT NULL,
             up            INTEGER NOT NULL,
             reasons       TEXT,
             note          TEXT,
             selection     TEXT NOT NULL,
             sentence      TEXT,
             section_json  TEXT NOT NULL,
             model         TEXT,
             guide_version TEXT,
             created_at    INTEGER NOT NULL,
             handled       INTEGER NOT NULL DEFAULT 0,
             UNIQUE (lesson_id, section, section_json)
         );",
    )?;
    // `read_at`: a review marks handled only what it has read. `chat_id`: an answer about a
    // chat's sentence goes when the chat does.
    let chat = "TEXT REFERENCES chats(id) ON DELETE CASCADE";
    // `rough`: made by the offline translator while no local model could be asked.
    let rough = "INTEGER NOT NULL DEFAULT 0";
    for (table, column, definition) in [
        ("es_vote", "read_at", "INTEGER"),
        ("es_rendering", "rough", rough),
        ("es_span", "rough", rough),
        ("es_word", "chat_id", chat),
        ("es_lesson", "chat_id", chat),
    ] {
        let there: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            [table, column],
            |r| r.get(0),
        )?;
        if !there {
            tx.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
                [],
            )?;
        }
    }
    // Asked again: selections stored with the model's thinking in the place of its answer, and words
    // stored before an entry said what the word means by itself.
    tx.execute_batch(
        "DELETE FROM es_span WHERE result LIKE '(Thinking)%';
         DELETE FROM es_word WHERE result NOT LIKE '%\"own\":%';
         CREATE INDEX IF NOT EXISTS es_word_by_chat ON es_word(chat_id);
         CREATE INDEX IF NOT EXISTS es_lesson_by_chat ON es_lesson(chat_id);",
    )
}

/// The stored entries for a sentence's words, and when they were made.
pub fn word_find(tx: &Transaction<'_>, sha: &str) -> R<Option<(String, i64)>> {
    tx.query_row(
        "SELECT result, created_at FROM es_word WHERE text_sha = ?1",
        [sha],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
    )
    .optional()
}

/// Keep a sentence's entries: the asked-about words already stored stay, the new ones join them.
pub fn word_put(
    tx: &Transaction<'_>,
    sha: &str,
    result: &str,
    chat_id: Option<&str>,
    now: i64,
) -> R<()> {
    // A chat on another PC has no row here, so its answer is tied to none.
    tx.execute(
        "INSERT INTO es_word (text_sha, result, created_at, chat_id)
         VALUES (?1, ?2, ?3, (SELECT id FROM chats WHERE id = ?4))
         ON CONFLICT(text_sha) DO UPDATE SET result = excluded.result,
             created_at = excluded.created_at, chat_id = COALESCE(es_word.chat_id, excluded.chat_id)",
        params![sha, result, now, chat_id],
    )?;
    Ok(())
}

/// Remove what is past its keeping: the oldest renderings and phone messages of each reader,
/// and old selections.
pub fn prune(tx: &Transaction<'_>, now: i64) -> R<()> {
    tx.execute(
        "DELETE FROM es_rendering WHERE id IN (
             SELECT id FROM (
                 SELECT id, ROW_NUMBER() OVER (PARTITION BY profile_id ORDER BY id DESC) AS n
                 FROM es_rendering) WHERE n > ?1)",
        [KEEP_RENDERINGS],
    )?;
    tx.execute(
        "DELETE FROM es_phone WHERE rowid IN (
             SELECT rowid FROM (
                 SELECT rowid, ROW_NUMBER() OVER (PARTITION BY profile_id ORDER BY rowid DESC) AS n
                 FROM es_phone) WHERE n > ?1)",
        [KEEP_PHONE],
    )?;
    tx.execute(
        "DELETE FROM es_word WHERE text_sha IN (
             SELECT text_sha FROM es_word ORDER BY created_at DESC LIMIT -1 OFFSET ?1)",
        [KEEP_WORDS],
    )?;
    tx.execute(
        "DELETE FROM es_span WHERE created_at < ?1",
        [now - KEEP_SPAN_DAYS * 86_400_000],
    )?;
    tx.execute(
        "DELETE FROM es_lesson WHERE id IN (
             SELECT id FROM (
                 SELECT id, ROW_NUMBER() OVER (PARTITION BY profile_id ORDER BY id DESC) AS n
                 FROM es_lesson) WHERE n > ?1)",
        [KEEP_LESSONS],
    )?;
    Ok(())
}

// ---- Renderings ----

/// A stored rendering.
#[derive(Clone, Debug)]
pub struct Row {
    pub id: i64,
    pub profile: String,
    pub kind: String,
    pub mode: EsMode,
    pub sha: String,
    pub version: i64,
    pub band: String,
    pub ready: bool,
    /// The translator's answer with placeholders in it.
    pub spanish: String,
    /// The words the translator named, with the dictionary form it meant in context.
    pub words: Vec<Glossed>,
    pub spans: Vec<Span>,
    /// Words of the English that also stand in the Spanish (names, technical terms).
    pub kept: Vec<String>,
    pub fixes: Vec<EsFix>,
    pub grammar: Vec<String>,
    pub check: Option<EsCheck>,
    pub reason: Option<String>,
    pub chat_id: Option<String>,
    pub message_id: Option<i64>,
    pub created_at: i64,
    /// Made by the offline translator: a better one may replace it.
    pub rough: bool,
}

fn json_of<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "[]".into())
}

fn list_of<T: serde::de::DeserializeOwned>(s: Option<String>) -> Vec<T> {
    s.and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

const COLUMNS: &str = "id, profile_id, kind, mode, text_sha, version, band, state, spanish, words,
    spans, kept, fixes, grammar, check_json, reason, chat_id, message_id, created_at, rough";

fn row_of(r: &rusqlite::Row<'_>) -> R<Row> {
    let mode: String = r.get(3)?;
    let state: String = r.get(7)?;
    Ok(Row {
        id: r.get(0)?,
        profile: r.get(1)?,
        kind: r.get(2)?,
        mode: EsMode::parse(&mode).unwrap_or(EsMode::Full),
        sha: r.get(4)?,
        version: r.get(5)?,
        band: r.get(6)?,
        ready: state == "ready",
        spanish: r.get::<_, Option<String>>(8)?.unwrap_or_default(),
        words: list_of(r.get(9)?),
        spans: list_of(r.get(10)?),
        kept: list_of(r.get(11)?),
        fixes: list_of(r.get(12)?),
        grammar: list_of(r.get(13)?),
        check: r
            .get::<_, Option<String>>(14)?
            .and_then(|t| serde_json::from_str(&t).ok()),
        reason: r.get(15)?,
        chat_id: r.get(16)?,
        message_id: r.get(17)?,
        created_at: r.get(18)?,
        rough: r.get(19)?,
    })
}

/// The newest rendering (any pitch version) of this text in this mode.
pub fn find(
    conn: &Connection,
    profile: &str,
    kind: &str,
    mode: EsMode,
    sha: &str,
) -> R<Option<Row>> {
    conn.query_row(
        &format!(
            "SELECT {COLUMNS} FROM es_rendering
             WHERE profile_id = ?1 AND kind = ?2 AND mode = ?3 AND text_sha = ?4
             ORDER BY version DESC LIMIT 1"
        ),
        params![profile, kind, mode.as_str(), sha],
        row_of,
    )
    .optional()
}

/// The newest ready rendering of this text in any mode (what a reader's events are about).
pub fn find_ready(conn: &Connection, profile: &str, kind: &str, sha: &str) -> R<Option<Row>> {
    conn.query_row(
        &format!(
            "SELECT {COLUMNS} FROM es_rendering
             WHERE profile_id = ?1 AND kind = ?2 AND text_sha = ?3 AND state = 'ready'
             ORDER BY id DESC LIMIT 1"
        ),
        params![profile, kind, sha],
        row_of,
    )
    .optional()
}

/// Whether the local model has made a rendering of this text in this mode, in any version. The
/// whole reply is as good as its summary.
pub fn has_good(conn: &Connection, profile: &str, kind: &str, mode: EsMode, sha: &str) -> R<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM es_rendering
                       WHERE profile_id = ?1 AND kind = ?2 AND text_sha = ?4
                         AND (mode = ?3 OR (?3 = ?5 AND mode = ?6))
                         AND state = 'ready' AND rough = 0)",
        params![
            profile,
            kind,
            mode.as_str(),
            sha,
            EsMode::Summary.as_str(),
            EsMode::Full.as_str()
        ],
        |r| r.get(0),
    )
}

/// Whether the local model has ever rendered this text for the reader, in any mode and version.
pub fn ever_rendered(conn: &Connection, profile: &str, kind: &str, sha: &str) -> R<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM es_rendering
                       WHERE profile_id = ?1 AND kind = ?2 AND text_sha = ?3 AND state = 'ready'
                         AND rough = 0)",
        params![profile, kind, sha],
        |r| r.get(0),
    )
}

/// Count a rendering as made now.
pub fn touch(tx: &Transaction<'_>, id: i64, now: i64) -> R<()> {
    tx.execute(
        "UPDATE es_rendering SET created_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    Ok(())
}

/// Store a rendering, replacing one made for the same pitch. A rough one never replaces the local
/// model's.
pub fn put(tx: &Transaction<'_>, row: &Row) -> R<()> {
    tx.execute(
        "INSERT INTO es_rendering (profile_id, kind, mode, text_sha, version, band, state, spanish,
                                   words, spans, kept, fixes, grammar, check_json, reason, chat_id,
                                   message_id, created_at, rough)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                 (SELECT id FROM chats WHERE id = ?16), ?17, ?18, ?19)
         ON CONFLICT(profile_id, kind, mode, text_sha, version) DO UPDATE SET
             band = excluded.band, state = excluded.state, spanish = excluded.spanish,
             words = excluded.words, spans = excluded.spans, kept = excluded.kept,
             fixes = excluded.fixes, grammar = excluded.grammar, check_json = excluded.check_json,
             reason = excluded.reason, created_at = excluded.created_at,
             rough = excluded.rough
         WHERE excluded.rough = 0 OR es_rendering.rough = 1 OR es_rendering.state != 'ready'",
        params![
            row.profile,
            row.kind,
            row.mode.as_str(),
            row.sha,
            row.version,
            row.band,
            if row.ready { "ready" } else { "failed" },
            row.spanish,
            json_of(&row.words),
            json_of(&row.spans),
            json_of(&row.kept),
            json_of(&row.fixes),
            json_of(&row.grammar),
            row.check.as_ref().map(json_of),
            row.reason,
            row.chat_id,
            row.message_id,
            row.created_at,
            row.rough,
        ],
    )?;
    Ok(())
}

// ---- Selections ----

/// A stored selection.
#[derive(Clone, Debug)]
pub struct SpanRow {
    pub id: i64,
    pub state: String,
    pub result: Option<String>,
    pub reason: Option<String>,
    pub created_at: i64,
    /// Made by the offline translator.
    pub rough: bool,
}

fn span_row_of(r: &rusqlite::Row<'_>) -> R<SpanRow> {
    Ok(SpanRow {
        id: r.get(0)?,
        state: r.get(1)?,
        result: r.get(2)?,
        reason: r.get(3)?,
        created_at: r.get(4)?,
        rough: r.get(5)?,
    })
}

pub fn span_find(
    conn: &Connection,
    profile: &str,
    sha: &str,
    to: &str,
    band: &str,
) -> R<Option<SpanRow>> {
    conn.query_row(
        "SELECT id, state, result, reason, created_at, rough FROM es_span
         WHERE profile_id = ?1 AND text_sha = ?2 AND to_lang = ?3 AND band = ?4",
        params![profile, sha, to, band],
        span_row_of,
    )
    .optional()
}

pub fn span_get(conn: &Connection, id: i64, profile: &str) -> R<Option<SpanRow>> {
    conn.query_row(
        "SELECT id, state, result, reason, created_at, rough FROM es_span WHERE id = ?1 AND profile_id = ?2",
        params![id, profile],
        span_row_of,
    )
    .optional()
}

/// Make (or reset) the row of a selection, pending. Answers its id.
pub fn span_start(
    tx: &Transaction<'_>,
    profile: &str,
    sha: &str,
    to: &str,
    band: &str,
    now: i64,
) -> R<i64> {
    tx.execute(
        "INSERT INTO es_span (profile_id, text_sha, to_lang, band, state, created_at)
         VALUES (?1, ?2, ?3, ?4, 'pending', ?5)
         ON CONFLICT(profile_id, text_sha, to_lang, band) DO UPDATE SET
             state = 'pending', result = NULL, reason = NULL, created_at = excluded.created_at",
        params![profile, sha, to, band, now],
    )?;
    tx.query_row(
        "SELECT id FROM es_span WHERE profile_id = ?1 AND text_sha = ?2 AND to_lang = ?3 AND band = ?4",
        params![profile, sha, to, band],
        |r| r.get(0),
    )
}

/// Close a selection's row: `ready` with its translation, or `failed` / `waiting` with a reason.
/// A rough answer never replaces the model's own, and a reason never an answer.
pub fn span_finish(
    tx: &Transaction<'_>,
    id: i64,
    state: &str,
    result: Option<&str>,
    reason: Option<&str>,
    rough: bool,
) -> R<()> {
    tx.execute(
        "UPDATE es_span SET state = ?2, result = ?3, reason = ?4, rough = ?5
         WHERE id = ?1 AND (state != 'ready' OR (?2 = 'ready' AND (?5 = 0 OR rough = 1)))",
        params![id, state, result, reason, rough],
    )?;
    Ok(())
}

// ---- Phone messages ----

/// A message the phone showed.
#[derive(Clone, Debug)]
pub struct PhoneRow {
    pub kind: String,
    pub sha: String,
    pub chat_id: Option<String>,
    pub message_id: Option<i64>,
    pub sent_version: Option<i64>,
}

pub fn phone_note(
    tx: &Transaction<'_>,
    profile: &str,
    phone_id: &str,
    kind: &str,
    sha: &str,
    chat_id: Option<&str>,
    message_id: Option<i64>,
) -> R<()> {
    tx.execute(
        "INSERT INTO es_phone (profile_id, phone_id, kind, text_sha, chat_id, message_id, sent_version)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)
         ON CONFLICT(profile_id, phone_id) DO UPDATE SET
             kind = excluded.kind, text_sha = excluded.text_sha, chat_id = excluded.chat_id,
             message_id = excluded.message_id,
             sent_version = CASE WHEN es_phone.text_sha = excluded.text_sha
                                 THEN es_phone.sent_version ELSE NULL END",
        params![profile, phone_id, kind, sha, chat_id, message_id],
    )?;
    Ok(())
}

pub fn phone_get(conn: &Connection, profile: &str, phone_id: &str) -> R<Option<PhoneRow>> {
    conn.query_row(
        "SELECT kind, text_sha, chat_id, message_id, sent_version FROM es_phone
         WHERE profile_id = ?1 AND phone_id = ?2",
        params![profile, phone_id],
        |r| {
            Ok(PhoneRow {
                kind: r.get(0)?,
                sha: r.get(1)?,
                chat_id: r.get(2)?,
                message_id: r.get(3)?,
                sent_version: r.get(4)?,
            })
        },
    )
    .optional()
}

pub fn phone_sent(tx: &Transaction<'_>, profile: &str, phone_id: &str, version: i64) -> R<()> {
    tx.execute(
        "UPDATE es_phone SET sent_version = ?3 WHERE profile_id = ?1 AND phone_id = ?2",
        params![profile, phone_id, version],
    )?;
    Ok(())
}

/// The newest phone messages whose rendering was never delivered: (phone id, row).
pub fn phone_unsent(conn: &Connection, profile: &str, limit: i64) -> R<Vec<(String, PhoneRow)>> {
    let mut st = conn.prepare(
        "SELECT phone_id, kind, text_sha, chat_id, message_id, sent_version FROM es_phone
         WHERE profile_id = ?1 AND sent_version IS NULL ORDER BY rowid DESC LIMIT ?2",
    )?;
    let rows = st.query_map(params![profile, limit], |r| {
        Ok((
            r.get::<_, String>(0)?,
            PhoneRow {
                kind: r.get(1)?,
                sha: r.get(2)?,
                chat_id: r.get(3)?,
                message_id: r.get(4)?,
                sent_version: r.get(5)?,
            },
        ))
    })?;
    rows.collect()
}

// ---- Lessons ----

/// A stored lesson.
#[derive(Clone, Debug)]
pub struct LessonRow {
    pub id: i64,
    /// `pending`, `ready`, `failed` or `waiting`.
    pub state: String,
    pub selection: String,
    pub sentence: Option<String>,
    pub english: Option<String>,
    pub parts: Vec<EsLessonPart>,
    pub sections: Vec<EsLessonSection>,
    pub model: Option<String>,
    pub guide_version: Option<String>,
    pub reason: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

const LESSON_COLUMNS: &str = "id, profile_id, text_sha, sentence_sha, state, selection, sentence, \
    english, parts, sections, model, guide_version, reason, created_at, updated_at";

fn lesson_row_of(r: &rusqlite::Row<'_>) -> R<LessonRow> {
    Ok(LessonRow {
        id: r.get(0)?,
        state: r.get(4)?,
        selection: r.get(5)?,
        sentence: r.get(6)?,
        english: r.get(7)?,
        parts: list_of(r.get(8)?),
        sections: list_of(r.get(9)?),
        model: r.get(10)?,
        guide_version: r.get(11)?,
        reason: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
    })
}

/// The stored lesson of a selection in a sentence, when there is one.
pub fn lesson_find(
    conn: &Connection,
    profile: &str,
    text_sha: &str,
    sentence_sha: &str,
) -> R<Option<LessonRow>> {
    conn.query_row(
        &format!(
            "SELECT {LESSON_COLUMNS} FROM es_lesson
             WHERE profile_id = ?1 AND text_sha = ?2 AND sentence_sha = ?3"
        ),
        params![profile, text_sha, sentence_sha],
        lesson_row_of,
    )
    .optional()
}

/// The stored lesson by its id, for this reader only.
pub fn lesson_find_id(conn: &Connection, id: i64, profile: &str) -> R<Option<LessonRow>> {
    conn.query_row(
        &format!("SELECT {LESSON_COLUMNS} FROM es_lesson WHERE id = ?1 AND profile_id = ?2"),
        params![id, profile],
        lesson_row_of,
    )
    .optional()
}

/// Make (or reset) the row of a lesson: pending, with nothing stored, so a job makes it fresh.
#[allow(clippy::too_many_arguments)]
pub fn lesson_start(
    tx: &Transaction<'_>,
    profile: &str,
    text_sha: &str,
    sentence_sha: &str,
    selection: &str,
    sentence: Option<&str>,
    english: Option<&str>,
    chat_id: Option<&str>,
    now: i64,
) -> R<()> {
    tx.execute(
        "INSERT INTO es_lesson (profile_id, text_sha, sentence_sha, state, selection, sentence,
                                    english, created_at, updated_at, chat_id)
         VALUES (?1, ?2, ?3, 'pending', ?4, ?5, ?6, ?7, ?7,
                 (SELECT id FROM chats WHERE id = ?8))
         ON CONFLICT(profile_id, text_sha, sentence_sha) DO UPDATE SET
             state = 'pending', parts = NULL, sections = NULL, reason = NULL,
             updated_at = excluded.updated_at,
             chat_id = COALESCE(es_lesson.chat_id, excluded.chat_id)",
        params![
            profile,
            text_sha,
            sentence_sha,
            selection,
            sentence,
            english,
            now,
            chat_id
        ],
    )?;
    Ok(())
}

/// Keep the parts (chips) of a lesson.
pub fn lesson_parts(tx: &Transaction<'_>, id: i64, parts: &[EsLessonPart], now: i64) -> R<()> {
    tx.execute(
        "UPDATE es_lesson SET parts = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, json_of(&parts), now],
    )?;
    Ok(())
}

/// Keep one more section of a lesson, joining the ones already there.
pub fn lesson_section(tx: &Transaction<'_>, id: i64, section: &EsLessonSection, now: i64) -> R<()> {
    let mut stored: Vec<EsLessonSection> = tx
        .query_row("SELECT sections FROM es_lesson WHERE id = ?1", [id], |r| {
            Ok(list_of(r.get::<_, Option<String>>(0)?))
        })
        .unwrap_or_default();
    stored.push(section.clone());
    tx.execute(
        "UPDATE es_lesson SET sections = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, json_of(&stored), now],
    )?;
    Ok(())
}

/// Close a lesson's row: `ready` with what it has, or `failed` / `waiting` with a reason.
pub fn lesson_finish(
    tx: &Transaction<'_>,
    id: i64,
    state: &str,
    reason: Option<&str>,
    model: Option<&str>,
    guide_version: Option<&str>,
    now: i64,
) -> R<()> {
    tx.execute(
        "UPDATE es_lesson SET state = ?2, reason = ?3, model = ?4, guide_version = ?5,
                updated_at = ?6 WHERE id = ?1",
        params![id, state, reason, model, guide_version, now],
    )?;
    Ok(())
}

/// The reader's votes on a lesson: (section place, the section as it was voted on, up). A lesson
/// made again keeps those on its earlier sections, for the review.
pub fn lesson_votes(conn: &Connection, lesson_id: i64) -> R<Vec<(i64, String, bool)>> {
    let mut st = conn.prepare(
        "SELECT section, section_json, up FROM es_vote WHERE lesson_id = ?1 ORDER BY section, id",
    )?;
    let rows = st.query_map([lesson_id], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))
    })?;
    rows.collect()
}

// ---- Votes ----

/// A stored vote, as the agent tool reads it.
#[derive(Clone, Debug)]
pub struct VoteRow {
    pub id: i64,
    pub up: bool,
    pub reasons: Vec<String>,
    pub note: Option<String>,
    pub selection: String,
    pub sentence: Option<String>,
    pub section: EsLessonSection,
    pub model: Option<String>,
    pub guide_version: Option<String>,
    pub created_at: i64,
    pub handled: bool,
}

const VOTE_COLUMNS: &str = "id, up, reasons, note, selection, sentence, section_json, model, \
    guide_version, created_at, handled";

fn vote_row_of(r: &rusqlite::Row<'_>) -> R<VoteRow> {
    let reasons: Option<String> = r.get(2)?;
    Ok(VoteRow {
        id: r.get(0)?,
        up: r.get::<_, i64>(1)? != 0,
        reasons: reasons
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default(),
        note: r.get(3)?,
        selection: r.get(4)?,
        sentence: r.get(5)?,
        section: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or(EsLessonSection {
            heading: String::new(),
            en: None,
            blocks: Vec::new(),
        }),
        model: r.get(7)?,
        guide_version: r.get(8)?,
        created_at: r.get(9)?,
        handled: r.get::<_, i64>(10)? != 0,
    })
}

/// Store (or change) the reader's vote on one section of a lesson. A changed vote is new to the
/// review again, so it is no longer handled.
#[allow(clippy::too_many_arguments)]
pub fn vote_put(
    tx: &Transaction<'_>,
    profile: &str,
    lesson_id: i64,
    section: i64,
    up: bool,
    reasons: &[String],
    note: Option<&str>,
    selection: &str,
    sentence: Option<&str>,
    section_json: &str,
    model: Option<&str>,
    guide_version: Option<&str>,
    now: i64,
) -> R<()> {
    tx.execute(
        "INSERT INTO es_vote (profile_id, lesson_id, section, up, reasons, note, selection,
                                  sentence, section_json, model, guide_version, created_at, handled)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0)
         ON CONFLICT(lesson_id, section, section_json) DO UPDATE SET
             up = excluded.up, reasons = excluded.reasons, note = excluded.note, model = excluded.model,
             guide_version = excluded.guide_version, created_at = excluded.created_at,
             handled = 0, read_at = NULL",
        params![
            profile,
            lesson_id,
            section,
            up as i64,
            json_of(&reasons),
            note,
            selection,
            sentence,
            section_json,
            model,
            guide_version,
            now,
        ],
    )?;
    Ok(())
}

/// The votes of one reader at or after `since`, oldest first: those no review has handled yet, or
/// all of them with `handled_too`.
pub fn votes_since(
    conn: &Connection,
    profile: &str,
    since: i64,
    limit: i64,
    handled_too: bool,
) -> R<Vec<VoteRow>> {
    let mut st = conn.prepare(&format!(
        "SELECT {VOTE_COLUMNS} FROM es_vote
         WHERE profile_id = ?1 AND created_at >= ?2 AND (?4 OR handled = 0)
         ORDER BY created_at, id LIMIT ?3"
    ))?;
    let rows = st.query_map(params![profile, since, limit, handled_too], vote_row_of)?;
    rows.collect()
}

/// Note that a review has read these votes.
pub fn votes_mark_read(tx: &Transaction<'_>, ids: &[i64], now: i64) -> R<()> {
    for id in ids {
        tx.execute(
            "UPDATE es_vote SET read_at = ?2 WHERE id = ?1",
            params![id, now],
        )?;
    }
    Ok(())
}

/// Mark votes as handled; answers how many there were. One changed since it was read, or never
/// read, stays for the next review.
pub fn votes_mark_handled(tx: &Transaction<'_>, profile: &str, ids: &[i64]) -> R<u32> {
    let mut n = 0;
    for id in ids {
        n += tx.execute(
            "UPDATE es_vote SET handled = 1
             WHERE id = ?1 AND profile_id = ?2 AND read_at IS NOT NULL",
            params![id, profile],
        )? as u32;
    }
    Ok(n)
}
