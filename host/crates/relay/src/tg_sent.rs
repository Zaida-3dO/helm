//! What Helm has put on a person's phone, kept so the person's Telegram chat can edit or answer
//! its own earlier messages instead of repeating them.
//!
//! Each message Helm sends to a person's private Telegram chat gets a row: Telegram's number for
//! it when the hub could say (an older hub cannot, and such a row is shown but never editable),
//! what the phone shows now, and when the person next wrote anything to Helm (`replied_at`). The
//! rule for an edit is strict, so an edit never rewrites something the person already answered
//! or scrolled past: only the newest message of that person, only within a day, and only while
//! they have not written since. The table lives in the database, so a restart keeps it.
//!
//! Beside them sits the standing message: one message per person, sent silently and pinned,
//! listing what needs a look soon as short lines. Each line has a key, so the same topic replaces
//! its own line instead of adding another; the message is edited in place as lines come and go,
//! and goes when the last line does. Its lines live in `tg_standing`; the message itself is a
//! `tg_sent` row of kind `standing`, which the edit rule, the repeat check and the prune all pass
//! by, so it is dropped here when the message is deleted or replaced ([`standing_forget`]).

use rusqlite::{params, OptionalExtension, Transaction};

/// An edit is allowed this long after the message went.
pub(crate) const EDIT_WINDOW_MS: i64 = 24 * 3_600_000;
/// The same text is refused for this long after it went.
pub(crate) const REPEAT_WINDOW_MS: i64 = 24 * 3_600_000;
/// A batch lists messages sent within this long.
pub(crate) const RECENT_MS: i64 = 48 * 3_600_000;
/// A batch lists at most this many of them.
pub(crate) const RECENT_MAX: usize = 5;
/// Rows are kept this long, then cleared with the gate's daily prune.
pub(crate) const KEEP_MS: i64 = 7 * 86_400_000;

pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS tg_sent (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             profile_id TEXT NOT NULL,
             message_id INTEGER,
             kind TEXT NOT NULL,
             text TEXT NOT NULL,
             sent_at INTEGER NOT NULL,
             edited_at INTEGER,
             replied_at INTEGER,
             urgent INTEGER NOT NULL DEFAULT 0,
             unpinned INTEGER NOT NULL DEFAULT 0,
             parts TEXT
         );
         CREATE INDEX IF NOT EXISTS tg_sent_by_person ON tg_sent(profile_id, sent_at);
         CREATE TABLE IF NOT EXISTS tg_standing (
             profile_id TEXT NOT NULL,
             key TEXT NOT NULL,
             line TEXT NOT NULL,
             added_at INTEGER NOT NULL,
             updated_at INTEGER NOT NULL,
             PRIMARY KEY (profile_id, key)
         );",
    )?;
    // A table made before pins, or before the words of a joined message were kept, gets those
    // columns too.
    for (column, add) in [
        (
            "unpinned",
            "ALTER TABLE tg_sent ADD COLUMN unpinned INTEGER NOT NULL DEFAULT 0",
        ),
        ("parts", "ALTER TABLE tg_sent ADD COLUMN parts TEXT"),
    ] {
        let has: bool = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('tg_sent') WHERE name = ?1",
            [column],
            |r| r.get::<_, i64>(0).map(|n| n > 0),
        )?;
        if !has {
            tx.execute_batch(add)?;
        }
    }
    Ok(())
}

/// What a row is on the phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SentKind {
    /// An ordinary message: a send, a question, an unfiltered fallback.
    Message,
    /// The one pinned message listing what needs a look.
    Standing,
}

impl SentKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            SentKind::Message => "message",
            SentKind::Standing => "standing",
        }
    }

    fn parse(s: &str) -> Option<SentKind> {
        match s {
            "message" => Some(SentKind::Message),
            "standing" => Some(SentKind::Standing),
            _ => None,
        }
    }
}

/// One row, as stored.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SentMessage {
    pub id: i64,
    /// Telegram's number for the message; `None` when the hub could not say.
    pub message_id: Option<i64>,
    pub kind: SentKind,
    /// What the phone shows now (the latest edit's text after an edit).
    pub text: String,
    pub sent_at: i64,
    pub edited_at: Option<i64>,
    /// When the person first wrote to Helm after it; `None` while they have not.
    pub replied_at: Option<i64>,
    pub urgent: bool,
    /// A standing message that went up but could not be pinned yet; the next refresh pins it.
    pub unpinned: bool,
    /// The words a joined message was made of, for the repeat check; empty when the message
    /// went as one text, or was edited whole since into something else.
    pub parts: Vec<String>,
}

const COLUMNS: &str =
    "id, message_id, kind, text, sent_at, edited_at, replied_at, urgent, unpinned, parts";

fn map_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SentMessage> {
    let kind: String = r.get(2)?;
    Ok(SentMessage {
        id: r.get(0)?,
        message_id: r.get(1)?,
        kind: SentKind::parse(&kind).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                2,
                rusqlite::types::Type::Text,
                format!("unknown sent message kind {kind}").into(),
            )
        })?,
        text: r.get(3)?,
        sent_at: r.get(4)?,
        edited_at: r.get(5)?,
        replied_at: r.get(6)?,
        urgent: r.get::<_, i64>(7)? != 0,
        unpinned: r.get::<_, i64>(8)? != 0,
        parts: r
            .get::<_, Option<String>>(9)?
            .and_then(|p| serde_json::from_str::<Vec<String>>(&p).ok())
            .unwrap_or_default(),
    })
}

/// Note a message that reached the phone.
pub(crate) fn record_sent(
    tx: &Transaction<'_>,
    profile_id: &str,
    message_id: Option<i64>,
    kind: SentKind,
    text: &str,
    urgent: bool,
    now: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO tg_sent (profile_id, message_id, kind, text, sent_at, urgent)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            profile_id,
            message_id,
            kind.as_str(),
            text,
            now,
            urgent as i64
        ],
    )?;
    Ok(())
}

/// Note a message that reached the phone as several words joined into one: `parts` are the
/// words inside it, so a later send of any one of them reads as the repeat it is, even though
/// the phone only ever showed the joined text.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_joined(
    tx: &Transaction<'_>,
    profile_id: &str,
    message_id: Option<i64>,
    kind: SentKind,
    text: &str,
    parts: &[&str],
    urgent: bool,
    now: i64,
) -> rusqlite::Result<()> {
    let parts = serde_json::to_string(parts).unwrap_or_else(|_| "[]".to_owned());
    tx.execute(
        "INSERT INTO tg_sent (profile_id, message_id, kind, text, sent_at, urgent, parts)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            profile_id,
            message_id,
            kind.as_str(),
            text,
            now,
            urgent as i64,
            parts
        ],
    )?;
    Ok(())
}

/// Note that a message on the phone now reads `text`. The words it was made of go with the old
/// text: the phone no longer shows them, so they are no longer repeats of it. `false` when no
/// such message is noted.
pub(crate) fn record_edit(
    tx: &Transaction<'_>,
    profile_id: &str,
    message_id: i64,
    text: &str,
    now: i64,
) -> rusqlite::Result<bool> {
    Ok(tx.execute(
        "UPDATE tg_sent SET text = ?3, edited_at = ?4, parts = NULL WHERE profile_id = ?1 AND message_id = ?2",
        params![profile_id, message_id, text, now],
    )? > 0)
}

/// Note that a joined message on the phone grew: it now reads `text`, and the words it was made
/// of grow by `added`, so each of them still reads as the repeat it is. `false` when no such
/// message is noted.
pub(crate) fn record_joined_edit(
    tx: &Transaction<'_>,
    profile_id: &str,
    message_id: i64,
    text: &str,
    added: &[&str],
    now: i64,
) -> rusqlite::Result<bool> {
    let was: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT text, parts FROM tg_sent WHERE profile_id = ?1 AND message_id = ?2",
            params![profile_id, message_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((was_text, was_parts)) = was else {
        return Ok(false);
    };
    let mut parts: Vec<String> = was_parts
        .and_then(|p| serde_json::from_str::<Vec<String>>(&p).ok())
        .unwrap_or_else(|| vec![was_text]);
    parts.extend(added.iter().map(|s| (*s).to_owned()));
    let parts = serde_json::to_string(&parts).unwrap_or_else(|_| "[]".to_owned());
    Ok(tx.execute(
        "UPDATE tg_sent SET text = ?3, edited_at = ?4, parts = ?5 WHERE profile_id = ?1 AND message_id = ?2",
        params![profile_id, message_id, text, now, parts],
    )? > 0)
}

/// The person wrote to Helm: everything on their phone before this moment has been replied
/// after. Answers how many rows that marked.
pub(crate) fn note_reply(
    tx: &Transaction<'_>,
    profile_id: &str,
    now: i64,
) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE tg_sent SET replied_at = ?2 WHERE profile_id = ?1 AND replied_at IS NULL",
        params![profile_id, now],
    )
}

/// [`note_reply`] for a message that just arrived. A failed write is only logged: the message
/// itself is still delivered.
pub(crate) fn replied(db: &helm_core::db::Database, profile_id: &str, now: i64) {
    if let Err(e) = db.write(|tx| note_reply(tx, profile_id, now)) {
        log::warn!("relay: a reply on Telegram could not be noted: {e}");
    }
}

/// The ordinary messages sent within [`RECENT_MS`], at most [`RECENT_MAX`] of the newest,
/// oldest first.
pub(crate) fn recent(
    tx: &Transaction<'_>,
    profile_id: &str,
    now: i64,
) -> rusqlite::Result<Vec<SentMessage>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {COLUMNS} FROM tg_sent WHERE profile_id = ?1 AND kind = 'message' AND sent_at >= ?2
         ORDER BY sent_at DESC, id DESC LIMIT ?3"
    ))?;
    let mut rows = stmt
        .query_map(
            params![profile_id, now - RECENT_MS, RECENT_MAX as i64],
            map_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.reverse();
    Ok(rows)
}

/// The newest ordinary message on this person's phone, numbered or not.
fn newest(tx: &Transaction<'_>, profile_id: &str) -> rusqlite::Result<Option<SentMessage>> {
    tx.query_row(
        &format!(
            "SELECT {COLUMNS} FROM tg_sent WHERE profile_id = ?1 AND kind = 'message'
             ORDER BY sent_at DESC, id DESC LIMIT 1"
        ),
        [profile_id],
        map_row,
    )
    .optional()
}

/// The newest message, as its number and text, when a plain send may still join it: sent since
/// `since`, not urgent, and otherwise open to an edit.
pub(crate) fn just_sent(
    tx: &Transaction<'_>,
    profile_id: &str,
    since: i64,
    now: i64,
) -> rusqlite::Result<Option<(i64, String)>> {
    Ok(newest(tx, profile_id)?
        .filter(|m| m.sent_at >= since && !m.urgent && edit_refusal(m, m.id, now).is_none())
        .and_then(|m| Some((m.message_id?, m.text))))
}

/// Why `m` may not be edited now, given the newest message's row id; `None` when it may.
fn edit_refusal(m: &SentMessage, newest_id: i64, now: i64) -> Option<&'static str> {
    if m.message_id.is_none() {
        return Some("that message has no number Helm could edit by");
    }
    if m.id != newest_id {
        return Some("it is not the newest message on their phone");
    }
    if m.replied_at.is_some() {
        return Some("they replied since");
    }
    if now - m.sent_at > EDIT_WINDOW_MS {
        return Some("it is older than a day");
    }
    None
}

/// The message `message_id` of this person, when it may be edited now: the newest ordinary
/// message on their phone, sent within [`EDIT_WINDOW_MS`], with no reply from them since. A
/// refusal is a short sentence the caller passes on. Whether the hub can edit at all is the
/// caller's check.
pub(crate) fn may_edit(
    tx: &Transaction<'_>,
    profile_id: &str,
    message_id: i64,
    now: i64,
) -> Result<SentMessage, &'static str> {
    const UNREAD: &str = "Helm could not read what it sent";
    let found = tx
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM tg_sent WHERE profile_id = ?1 AND message_id = ?2 \
                 AND kind = 'message' ORDER BY id DESC LIMIT 1"
            ),
            params![profile_id, message_id],
            map_row,
        )
        .optional()
        .map_err(|_| UNREAD)?
        .ok_or("that is not the number of a message Helm sent them lately")?;
    let newest_id = newest(tx, profile_id)
        .map_err(|_| UNREAD)?
        .map_or(found.id, |n| n.id);
    match edit_refusal(&found, newest_id, now) {
        Some(why) => Err(why),
        None => Ok(found),
    }
}

/// Text compared for repeats: the words, whatever the spacing between them.
fn normalised(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The newest ordinary message of the last [`REPEAT_WINDOW_MS`] that says exactly `text` (spacing
/// aside), if any.
pub(crate) fn same_text(
    tx: &Transaction<'_>,
    profile_id: &str,
    text: &str,
    now: i64,
) -> rusqlite::Result<Option<SentMessage>> {
    let want = normalised(text);
    let mut stmt = tx.prepare(&format!(
        "SELECT {COLUMNS} FROM tg_sent WHERE profile_id = ?1 AND kind = 'message' AND sent_at >= ?2
         ORDER BY sent_at DESC, id DESC"
    ))?;
    let rows = stmt.query_map(params![profile_id, now - REPEAT_WINDOW_MS], map_row)?;
    for r in rows {
        let r = r?;
        // The words inside a joined message count too: the phone only ever showed the joined
        // text, but one of its words sent again is the repeat it is.
        if normalised(&r.text) == want || r.parts.iter().any(|p| normalised(p) == want) {
            return Ok(Some(r));
        }
    }
    Ok(None)
}

/// Ordinary messages sent before `before` go; the standing message's row stays while it is up.
/// Answers how many went.
pub(crate) fn prune(tx: &Transaction<'_>, before: i64) -> rusqlite::Result<usize> {
    tx.execute(
        "DELETE FROM tg_sent WHERE kind = 'message' AND sent_at < ?1",
        params![before],
    )
}

/// A recent message as a batch lists it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OnPhone {
    pub msg: SentMessage,
    /// When it went, as the local clock reads it ("HH:MM").
    pub at: String,
    /// Whether an edit of it would be allowed now.
    pub can_edit: bool,
}

/// The recent messages ([`recent`]) with which of them may be edited now; `hub_edits` is whether
/// the hub can edit messages at all.
pub(crate) fn on_phone(
    tx: &Transaction<'_>,
    profile_id: &str,
    now: i64,
    hub_edits: bool,
) -> rusqlite::Result<Vec<OnPhone>> {
    let rows = recent(tx, profile_id, now)?;
    let newest_id = newest(tx, profile_id)?.map(|n| n.id);
    Ok(rows
        .into_iter()
        .map(|msg| OnPhone {
            at: clock_at(msg.sent_at),
            can_edit: hub_edits && newest_id.is_some_and(|n| edit_refusal(&msg, n, now).is_none()),
            msg,
        })
        .collect())
}

/// A moment as the local clock reads it, "HH:MM".
pub(crate) fn clock_at(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|t| t.format("%H:%M").to_string())
        .unwrap_or_default()
}

// ---- the standing message ------------------------------------------------------------------

/// The longest key of a standing line.
pub(crate) const MAX_STANDING_KEY: usize = 40;
/// The longest standing line.
pub(crate) const MAX_STANDING_LINE: usize = 200;
/// The most lines the standing message carries: past that it is no longer a glance.
pub(crate) const MAX_STANDING_LINES: usize = 20;
/// Telegram lets a bot delete its own message for this long; an older standing message is
/// cleared and unpinned instead.
pub(crate) const STANDING_DELETE_MS: i64 = 48 * 3_600_000;
/// What a standing message that can no longer be deleted reads once its last line went.
pub(crate) const STANDING_EMPTY: &str = "Nothing needs a look right now.";

/// Whether `key` and `line` make a standing line: a key of 1 to [`MAX_STANDING_KEY`] lowercase
/// letters, digits and dashes, and a line of text on one line, at most [`MAX_STANDING_LINE`]
/// characters. The refusal is a sentence the caller passes on.
pub(crate) fn check_standing(key: &str, line: &str) -> Result<(), String> {
    let key_ok = !key.is_empty()
        && key.chars().count() <= MAX_STANDING_KEY
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !key_ok {
        return Err(format!(
            "a standing key is 1 to {MAX_STANDING_KEY} characters of a-z, 0-9 and - (for \
             example plants or car-service)."
        ));
    }
    let line = line.trim();
    if line.is_empty() || line.contains('\n') || line.chars().count() > MAX_STANDING_LINE {
        return Err(format!(
            "a standing line is one line of text, at most {MAX_STANDING_LINE} characters."
        ));
    }
    Ok(())
}

/// Put a line on this person's standing list, or replace the line with the same key (it keeps
/// its place). `false`, with nothing changed, when the key is new and the list is full.
pub(crate) fn standing_set(
    tx: &Transaction<'_>,
    profile_id: &str,
    key: &str,
    line: &str,
    now: i64,
) -> rusqlite::Result<bool> {
    let changed = tx.execute(
        "UPDATE tg_standing SET line = ?3, updated_at = ?4 WHERE profile_id = ?1 AND key = ?2",
        params![profile_id, key, line.trim(), now],
    )?;
    if changed > 0 {
        return Ok(true);
    }
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM tg_standing WHERE profile_id = ?1",
        [profile_id],
        |r| r.get(0),
    )?;
    if count as usize >= MAX_STANDING_LINES {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO tg_standing (profile_id, key, line, added_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?4)",
        params![profile_id, key, line.trim(), now],
    )?;
    Ok(true)
}

/// Take a line off this person's standing list. Answers whether there was one.
pub(crate) fn standing_remove(
    tx: &Transaction<'_>,
    profile_id: &str,
    key: &str,
) -> rusqlite::Result<bool> {
    Ok(tx.execute(
        "DELETE FROM tg_standing WHERE profile_id = ?1 AND key = ?2",
        params![profile_id, key],
    )? > 0)
}

/// This person's standing lines as (key, line), in the order they were first put up.
pub(crate) fn standing_lines(
    tx: &Transaction<'_>,
    profile_id: &str,
) -> rusqlite::Result<Vec<(String, String)>> {
    let mut stmt = tx.prepare(
        "SELECT key, line FROM tg_standing WHERE profile_id = ?1 ORDER BY added_at ASC, key ASC",
    )?;
    let rows = stmt
        .query_map([profile_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect();
    rows
}

/// The standing message on this person's phone now, if one is.
pub(crate) fn standing_message(
    tx: &Transaction<'_>,
    profile_id: &str,
) -> rusqlite::Result<Option<SentMessage>> {
    tx.query_row(
        &format!(
            "SELECT {COLUMNS} FROM tg_sent WHERE profile_id = ?1 AND kind = 'standing'
             ORDER BY sent_at DESC, id DESC LIMIT 1"
        ),
        [profile_id],
        map_row,
    )
    .optional()
}

/// Note that the standing message is (or is not) pinned on the phone.
pub(crate) fn standing_set_unpinned(
    tx: &Transaction<'_>,
    profile_id: &str,
    unpinned: bool,
) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE tg_sent SET unpinned = ?2 WHERE profile_id = ?1 AND kind = 'standing'",
        params![profile_id, unpinned as i64],
    )
}

/// The standing message is gone from the phone (deleted, cleared or replaced): drop its record.
pub(crate) fn standing_forget(tx: &Transaction<'_>, profile_id: &str) -> rusqlite::Result<usize> {
    tx.execute(
        "DELETE FROM tg_sent WHERE profile_id = ?1 AND kind = 'standing'",
        [profile_id],
    )
}

/// The standing message's text: each line as a bullet, with no heading. `None` when there are no
/// lines, which means no standing message at all.
pub(crate) fn render_standing(lines: &[(String, String)]) -> Option<String> {
    if lines.is_empty() {
        return None;
    }
    Some(
        lines
            .iter()
            .map(|(_, line)| format!("\u{2022} {line}"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// What bringing the phone up to date with the standing lines takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StandingStep {
    /// The phone already shows it (or there is nothing, and no message).
    Nothing,
    /// The phone shows the right text but the message never got pinned: pin it again.
    Pin { message_id: i64 },
    /// Lines but no message Helm can change: send this silently, pin it, and record it in place
    /// of any earlier record.
    Post { text: String },
    /// Edit the message to this text; if the edit fails, post a new one and delete the old.
    Edit { message_id: i64, text: String },
    /// No lines left: delete the message; if that is refused, clear it as [`StandingStep::Clear`].
    Remove { message_id: i64 },
    /// No lines left and too old to delete: edit it to [`STANDING_EMPTY`] and unpin it.
    Clear { message_id: i64 },
    /// No lines left and the record has no number to act on: only the record goes.
    Forget,
}

/// The step that brings the standing message in line with `lines`, given the message on the
/// phone now. Pure: the caller makes the calls to the hub.
pub(crate) fn standing_plan(
    lines: &[(String, String)],
    message: Option<&SentMessage>,
    now: i64,
) -> StandingStep {
    match (render_standing(lines), message) {
        (None, None) => StandingStep::Nothing,
        (Some(text), None) => StandingStep::Post { text },
        (Some(text), Some(m)) => match m.message_id {
            None => StandingStep::Post { text },
            Some(message_id) if m.text == text && m.unpinned => StandingStep::Pin { message_id },
            Some(_) if m.text == text => StandingStep::Nothing,
            Some(message_id) => StandingStep::Edit { message_id, text },
        },
        (None, Some(m)) => match m.message_id {
            None => StandingStep::Forget,
            Some(message_id) if now - m.sent_at >= STANDING_DELETE_MS => {
                StandingStep::Clear { message_id }
            }
            Some(message_id) => StandingStep::Remove { message_id },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::db::{Database, MigrationRegistry};

    const H: i64 = 3_600_000;

    #[test]
    fn only_the_newest_unanswered_message_of_the_day_may_be_edited_and_a_repeat_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        reg.initializer("relay-tg-sent", init);
        let db = Database::open(&dir.path().join("t.db"), &reg).unwrap();
        let t0 = 100 * H;
        let send = |pid: &str, n: Option<i64>, text: &str, at: i64| {
            db.write(|tx| record_sent(tx, pid, n, SentKind::Message, text, false, at))
                .unwrap()
        };
        let edit =
            |n: i64, at: i64| db.snapshot(|tx| Ok::<_, rusqlite::Error>(may_edit(tx, "p", n, at)));

        // Two messages: only the newer may be edited; an unknown number and another person's
        // number are not Helm's to edit.
        send("p", Some(10), "Seven plants need water.", t0);
        send("p", Some(11), "The washing is done.", t0 + H);
        send("q", Some(12), "Not yours.", t0 + 2 * H);
        // (what it checks, number, when asked, expected refusal or the text it would edit)
        let cases: Vec<(&str, i64, i64, Result<&str, &str>)> = vec![
            (
                "the newest may be edited",
                11,
                t0 + 2 * H,
                Ok("The washing is done."),
            ),
            (
                "an older one may not",
                10,
                t0 + 2 * H,
                Err("it is not the newest message on their phone"),
            ),
            (
                "an unknown number",
                99,
                t0 + 2 * H,
                Err("that is not the number of a message Helm sent them lately"),
            ),
            (
                "another person's number",
                12,
                t0 + 2 * H,
                Err("that is not the number of a message Helm sent them lately"),
            ),
            (
                "just inside a day",
                11,
                t0 + H + EDIT_WINDOW_MS,
                Ok("The washing is done."),
            ),
            (
                "past a day",
                11,
                t0 + H + EDIT_WINDOW_MS + 1,
                Err("it is older than a day"),
            ),
        ];
        for (what, n, at, want) in cases {
            let got = edit(n, at).unwrap().map(|m| m.text);
            assert_eq!(got.as_deref().map_err(|e| *e), want, "{what}");
        }

        // An edit changes what the phone shows; a repeat is then found by the new words.
        db.write(|tx| record_edit(tx, "p", 11, "The washing and drying are done.", t0 + 2 * H))
            .unwrap();
        let m = edit(11, t0 + 2 * H).unwrap().unwrap();
        assert_eq!(
            (m.text.as_str(), m.edited_at),
            ("The washing and drying are done.", Some(t0 + 2 * H))
        );

        // Repeats: spacing aside, within a day, this person's only.
        let found = |text: &str, at: i64| {
            db.snapshot(|tx| same_text(tx, "p", text, at))
                .unwrap()
                .and_then(|m| m.message_id)
        };
        assert_eq!(found("  Seven plants\n need   water. ", t0 + H), Some(10));
        assert_eq!(
            found("Seven plants need water!", t0 + H),
            None,
            "other words are not a repeat"
        );
        assert_eq!(
            found("Seven plants need water.", t0 + REPEAT_WINDOW_MS + 1),
            None,
            "a day on it may go again"
        );
        assert_eq!(found("Not yours.", t0 + 3 * H), None);
        assert_eq!(
            found("The washing is done.", t0 + 3 * H),
            None,
            "the old words were edited away"
        );

        // A message the hub gave no number for is newer on the phone: nothing before it may be
        // edited, and it cannot be edited itself.
        send("p", None, "Dinner is at seven.", t0 + 3 * H);
        assert_eq!(
            edit(11, t0 + 3 * H).unwrap().map(|_| ()),
            Err("it is not the newest message on their phone")
        );
        let listed = db
            .snapshot(|tx| on_phone(tx, "p", t0 + 3 * H, true))
            .unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|o| (o.msg.message_id, o.can_edit))
                .collect::<Vec<_>>(),
            vec![(Some(10), false), (Some(11), false), (None, false)],
            "oldest first, and nothing editable"
        );

        // The person writes: nothing before that moment may be edited, a later message may.
        assert_eq!(db.write(|tx| note_reply(tx, "p", t0 + 4 * H)).unwrap(), 3);
        send("p", Some(14), "The bins go out tonight.", t0 + 5 * H);
        send("p", Some(15), "The car is charged.", t0 + 6 * H);
        assert_eq!(
            edit(15, t0 + 6 * H).unwrap().map(|m| m.message_id),
            Ok(Some(15))
        );
        db.write(|tx| note_reply(tx, "p", t0 + 7 * H)).unwrap();
        assert_eq!(
            edit(15, t0 + 7 * H).unwrap().map(|_| ()),
            Err("they replied since")
        );

        // A batch lists at most five, the newest last; with a hub that cannot edit, none is
        // editable.
        send("p", Some(16), "One more thing.", t0 + 8 * H);
        let listed = db
            .snapshot(|tx| on_phone(tx, "p", t0 + 8 * H, true))
            .unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|o| (o.msg.message_id, o.can_edit))
                .collect::<Vec<_>>(),
            vec![
                (Some(11), false),
                (None, false),
                (Some(14), false),
                (Some(15), false),
                (Some(16), true)
            ]
        );
        let listed = db
            .snapshot(|tx| on_phone(tx, "p", t0 + 8 * H, false))
            .unwrap();
        assert!(listed.iter().all(|o| !o.can_edit));
        // Two days on, the old ones are no longer listed.
        let listed = db
            .snapshot(|tx| on_phone(tx, "p", t0 + 3 * H + RECENT_MS + 1, true))
            .unwrap();
        assert_eq!(
            listed.iter().map(|o| o.msg.message_id).collect::<Vec<_>>(),
            vec![Some(14), Some(15), Some(16)]
        );

        // The standing message is never one of these, and the prune keeps it.
        db.write(|tx| record_sent(tx, "p", Some(20), SentKind::Standing, "• a line", false, t0))
            .unwrap();
        assert_eq!(
            edit(20, t0 + 8 * H).unwrap().map(|_| ()),
            Err("that is not the number of a message Helm sent them lately")
        );
        let gone = db.write(|tx| prune(tx, t0 + 4 * H)).unwrap();
        assert_eq!(gone, 4, "the four older ordinary messages of both people");
        let kinds: Vec<String> = db
            .snapshot(|tx| -> rusqlite::Result<Vec<String>> {
                let mut s = tx.prepare("SELECT kind FROM tg_sent ORDER BY id")?;
                let v = s.query_map([], |r| r.get(0))?.collect();
                v
            })
            .unwrap();
        assert_eq!(kinds, ["message", "message", "message", "standing"]);
    }

    #[test]
    fn the_standing_list_keeps_one_line_per_key_and_its_message_follows_the_lines() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        reg.initializer("relay-tg-sent", init);
        let db = Database::open(&dir.path().join("t.db"), &reg).unwrap();
        let set = |pid: &str, key: &str, line: &str, at: i64| {
            db.write(|tx| standing_set(tx, pid, key, line, at)).unwrap()
        };
        let lines = |pid: &str| db.snapshot(|tx| standing_lines(tx, pid)).unwrap();
        let pair = |k: &str, l: &str| (k.to_owned(), l.to_owned());

        // Lines keep the order they first went up in; the same key replaces its line in place;
        // another person's list is their own.
        assert!(set("p", "plants", "Seven plants need water.", 1));
        assert!(set("p", "car", "The car is due a service.", 2));
        assert!(set("p", "plants", " Nine plants need water. ", 3));
        assert!(set("q", "plants", "Not yours.", 4));
        assert_eq!(
            lines("p"),
            vec![
                pair("plants", "Nine plants need water."),
                pair("car", "The car is due a service.")
            ]
        );
        assert_eq!(
            render_standing(&lines("p")).as_deref(),
            Some("\u{2022} Nine plants need water.\n\u{2022} The car is due a service.")
        );
        assert_eq!(render_standing(&[]), None, "no lines, no message");
        assert!(db.write(|tx| standing_remove(tx, "p", "car")).unwrap());
        assert!(!db.write(|tx| standing_remove(tx, "p", "car")).unwrap());
        assert_eq!(lines("p"), vec![pair("plants", "Nine plants need water.")]);
        // A full list takes no new key, but an existing key still changes.
        for i in 1..MAX_STANDING_LINES {
            assert!(set("p", &format!("k{i}"), "x", 10 + i as i64));
        }
        assert!(!set("p", "one-more", "x", 100), "the list is full");
        assert!(set("p", "plants", "Ten plants need water.", 101));
        assert_eq!(lines("p").len(), MAX_STANDING_LINES);

        // Keys and lines: (key, line, accepted)
        let checks: [(&str, &str, bool); 7] = [
            ("plants", "Seven plants need water.", true),
            ("car-service-2", "Book it.", true),
            ("", "x", false),
            ("Plants", "x", false),
            ("bins out", "x", false),
            ("plants", "two\nlines", false),
            ("plants", "   ", false),
        ];
        for (key, line, ok) in checks {
            assert_eq!(check_standing(key, line).is_ok(), ok, "{key:?} {line:?}");
        }
        assert!(check_standing(&"k".repeat(MAX_STANDING_KEY), "x").is_ok());
        assert!(check_standing(&"k".repeat(MAX_STANDING_KEY + 1), "x").is_err());
        assert!(check_standing("k", &"x".repeat(MAX_STANDING_LINE)).is_ok());
        assert!(check_standing("k", &"x".repeat(MAX_STANDING_LINE + 1)).is_err());

        // What the phone needs, given the lines and the message on it now.
        let one = vec![pair("plants", "Nine plants need water.")];
        let shown = "\u{2022} Nine plants need water.";
        let msg = |n: Option<i64>, text: &str, sent_at: i64| SentMessage {
            id: 1,
            message_id: n,
            kind: SentKind::Standing,
            text: text.into(),
            sent_at,
            edited_at: None,
            replied_at: None,
            urgent: false,
            unpinned: false,
            parts: vec![],
        };
        let now = 10 * STANDING_DELETE_MS;
        let fresh = now - 3_600_000;
        let old = now - STANDING_DELETE_MS;
        // (what it checks, lines, message on the phone, expected step)
        type Case<'a> = (
            &'a str,
            &'a [(String, String)],
            Option<SentMessage>,
            StandingStep,
        );
        let cases: Vec<Case> = vec![
            ("nothing at all", &[], None, StandingStep::Nothing),
            (
                "the first line posts it",
                &one,
                None,
                StandingStep::Post { text: shown.into() },
            ),
            (
                "the phone already shows it",
                &one,
                Some(msg(Some(5), shown, fresh)),
                StandingStep::Nothing,
            ),
            (
                "a message that never got pinned is pinned again",
                &one,
                Some(SentMessage {
                    unpinned: true,
                    ..msg(Some(5), shown, fresh)
                }),
                StandingStep::Pin { message_id: 5 },
            ),
            (
                "a changed line edits it in place",
                &one,
                Some(msg(Some(5), "\u{2022} Seven plants need water.", fresh)),
                StandingStep::Edit {
                    message_id: 5,
                    text: shown.into(),
                },
            ),
            (
                "an old message is still edited",
                &one,
                Some(msg(Some(5), "\u{2022} Seven plants need water.", old)),
                StandingStep::Edit {
                    message_id: 5,
                    text: shown.into(),
                },
            ),
            (
                "a message with no number is replaced",
                &one,
                Some(msg(None, shown, fresh)),
                StandingStep::Post { text: shown.into() },
            ),
            (
                "the last line gone deletes it",
                &[],
                Some(msg(Some(5), shown, fresh)),
                StandingStep::Remove { message_id: 5 },
            ),
            (
                "too old to delete: cleared and unpinned",
                &[],
                Some(msg(Some(5), shown, old)),
                StandingStep::Clear { message_id: 5 },
            ),
            (
                "a record with no number only goes",
                &[],
                Some(msg(None, shown, fresh)),
                StandingStep::Forget,
            ),
        ];
        for (what, lines, message, want) in cases {
            assert_eq!(standing_plan(lines, message.as_ref(), now), want, "{what}");
        }

        // The message's record is found, is never an ordinary message, and goes when forgotten.
        db.write(|tx| record_sent(tx, "p", Some(30), SentKind::Standing, shown, false, 5))
            .unwrap();
        db.write(|tx| record_sent(tx, "p", Some(31), SentKind::Message, "Hello.", false, 6))
            .unwrap();
        let standing = db.snapshot(|tx| standing_message(tx, "p")).unwrap();
        assert_eq!(standing.and_then(|m| m.message_id), Some(30));
        assert_eq!(db.snapshot(|tx| standing_message(tx, "q")).unwrap(), None);
        assert_eq!(db.write(|tx| standing_forget(tx, "p")).unwrap(), 1);
        assert_eq!(db.snapshot(|tx| standing_message(tx, "p")).unwrap(), None);
        assert_eq!(
            db.snapshot(|tx| recent(tx, "p", 7)).unwrap().len(),
            1,
            "the ordinary message stays"
        );
    }

    #[test]
    fn a_joined_message_keeps_the_words_inside_it_for_the_repeat_check() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        reg.initializer("relay-tg-sent", init);
        let db = Database::open(&dir.path().join("t.db"), &reg).unwrap();
        let t0 = 100 * H;
        let found = |text: &str, at: i64| {
            db.snapshot(|tx| same_text(tx, "p", text, at))
                .unwrap()
                .and_then(|m| m.message_id)
        };
        db.write(|tx| {
            record_joined(
                tx,
                "p",
                Some(40),
                SentKind::Message,
                "The tea is ready.\n\nThe post came.",
                &["The tea is ready.", "The post came."],
                false,
                t0,
            )
        })
        .unwrap();
        // The phone only ever showed the joined text, but one of its words sent again is the
        // repeat it is.
        assert_eq!(found("The tea is ready.", t0 + H), Some(40));
        assert_eq!(found("The post came.", t0 + H), Some(40));
        assert_eq!(
            found("The tea is ready.\n\nThe post came.", t0 + H),
            Some(40),
            "the whole is a repeat too"
        );
        // Growing the message keeps every word inside it.
        db.write(|tx| {
            record_joined_edit(
                tx,
                "p",
                40,
                "The tea is ready.\n\nThe post came.\n\nThe milk is bought.",
                &["The milk is bought."],
                t0 + H,
            )
        })
        .unwrap();
        assert_eq!(found("The milk is bought.", t0 + 2 * H), Some(40));
        // An edit of the whole takes the old words away with it: the phone no longer shows them.
        db.write(|tx| record_edit(tx, "p", 40, "Everything is done.", t0 + 2 * H))
            .unwrap();
        assert_eq!(found("The tea is ready.", t0 + 3 * H), None);
        assert_eq!(found("Everything is done.", t0 + 3 * H), Some(40));
    }
}
