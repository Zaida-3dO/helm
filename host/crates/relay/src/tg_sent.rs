//! What Helm has put on a person's phone, kept so the person's Telegram chat can edit or answer
//! its own earlier messages instead of repeating them.
//!
//! Each message Helm sends to a person's private Telegram chat gets a row: Telegram's number for
//! it when the hub could say (an older hub cannot, and such a row is shown but never editable),
//! what the phone shows now, and when the person next wrote anything to Helm (`replied_at`). The
//! rule for an edit is strict, so an edit never rewrites something the person already answered
//! or scrolled past: only the newest message of that person, only within a day, and only while
//! they have not written since. The table lives in the database, so a restart keeps it.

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
             urgent INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS tg_sent_by_person ON tg_sent(profile_id, sent_at);",
    )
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
}

const COLUMNS: &str = "id, message_id, kind, text, sent_at, edited_at, replied_at, urgent";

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

/// Note that a message on the phone now reads `text`.
pub(crate) fn record_edit(
    tx: &Transaction<'_>,
    profile_id: &str,
    message_id: i64,
    text: &str,
    now: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE tg_sent SET text = ?3, edited_at = ?4 WHERE profile_id = ?1 AND message_id = ?2",
        params![profile_id, message_id, text, now],
    )?;
    Ok(())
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
        if normalised(&r.text) == want {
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
}
