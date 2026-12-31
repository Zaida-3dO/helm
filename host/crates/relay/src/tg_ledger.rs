//! The per-person list of what chats and Helm want to tell a person on Telegram, and what that
//! person's Telegram chat decided.
//!
//! Every item headed for the phone gets a row here before anything is sent: who it came from,
//! what it says, and (for a question) its option labels. The rows belong to the person, not to a
//! chat, so when the Telegram chat rotates or starts fresh it inherits everything still open.
//! A row moves once: `pending` until the person's Telegram chat decides it (`sent`, `held` or
//! `dropped`, or `standing` when its line went onto the pinned standing message), or until the
//! fallback sends it unfiltered (`fallback`). `delivered_at` marks rows already handed to that
//! chat in a batch, so each is batched once. `digest_id` ties held rows to the digest that
//! carried them, and `tg_gate_digest_days` remembers which local days a digest already ran.

use rusqlite::{params, OptionalExtension, Transaction};

/// The two tables: the open-and-recent rows, and the one-line-per-day digest stamps.
pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS tg_gate_rows (
             id TEXT PRIMARY KEY,
             profile_id TEXT NOT NULL,
             from_chat_id TEXT NOT NULL DEFAULT '',
             from_title TEXT NOT NULL DEFAULT '',
             kind TEXT NOT NULL,
             text TEXT NOT NULL,
             options_json TEXT NOT NULL DEFAULT '[]',
             ask_id TEXT,
             created_at INTEGER NOT NULL,
             state TEXT NOT NULL,
             delivered_at INTEGER,
             decided_at INTEGER,
             sent_text TEXT,
             reason TEXT,
             digest_id TEXT,
             asked TEXT
         );
         CREATE INDEX IF NOT EXISTS tg_gate_rows_open ON tg_gate_rows(profile_id, state);
         CREATE TABLE IF NOT EXISTS tg_gate_digest_days (
             profile_id TEXT NOT NULL,
             day TEXT NOT NULL,
             sent_at INTEGER NOT NULL,
             PRIMARY KEY (profile_id, day)
         );",
    )?;
    // A table from before requests were kept gets the column too.
    let has: bool = tx.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('tg_gate_rows') WHERE name = 'asked'",
        [],
        |r| r.get::<_, i64>(0).map(|n| n > 0),
    )?;
    if !has {
        tx.execute_batch("ALTER TABLE tg_gate_rows ADD COLUMN asked TEXT")?;
    }
    Ok(())
}

/// What kind of item a row carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A message from another chat or from Helm.
    Message,
    /// A question the person should answer (buttons on the phone).
    Ask,
    /// A prompt waiting for an approval.
    Approval,
    /// An away alert Helm built ([`crate::notify`]).
    Alert,
    /// The daily digest itself, when it is carried through the ledger.
    Digest,
}

/// What has happened to a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// Waiting for the person's Telegram chat to decide.
    Pending,
    /// Reaches the phone: `sent_text` says what went.
    Sent,
    /// The chat held it for the digest.
    Held,
    /// The chat dropped it; `reason` says why.
    Dropped,
    /// Nobody decided in time; Helm sent it as it came.
    Fallback,
    /// Its line went onto the person's standing message ([`crate::tg_sent`]); `sent_text` is
    /// that line.
    Standing,
}

impl Kind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Kind::Message => "message",
            Kind::Ask => "ask",
            Kind::Approval => "approval",
            Kind::Alert => "alert",
            Kind::Digest => "digest",
        }
    }

    fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "message" => Kind::Message,
            "ask" => Kind::Ask,
            "approval" => Kind::Approval,
            "alert" => Kind::Alert,
            "digest" => Kind::Digest,
            _ => return None,
        })
    }
}

impl State {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            State::Pending => "pending",
            State::Sent => "sent",
            State::Held => "held",
            State::Dropped => "dropped",
            State::Fallback => "fallback",
            State::Standing => "standing",
        }
    }

    fn parse(s: &str) -> Option<State> {
        Some(match s {
            "pending" => State::Pending,
            "sent" => State::Sent,
            "held" => State::Held,
            "dropped" => State::Dropped,
            "fallback" => State::Fallback,
            "standing" => State::Standing,
            _ => return None,
        })
    }
}

/// One row, as stored.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub id: String,
    pub profile_id: String,
    pub from_chat_id: String,
    pub from_title: String,
    pub kind: Kind,
    pub text: String,
    /// The option labels when the row is a question; empty otherwise.
    pub options: Vec<String>,
    /// The hub id of the waiting question for ask and approval rows.
    pub ask_id: Option<String>,
    pub created_at: i64,
    pub state: State,
    /// When this row was handed to the Telegram chat in a batch; `None` until it was.
    pub delivered_at: Option<i64>,
    pub decided_at: Option<i64>,
    pub sent_text: Option<String>,
    pub reason: Option<String>,
    pub digest_id: Option<String>,
    /// Who asked for it and their words, when somebody did ([`crate::asked`]).
    pub asked: Option<String>,
}

impl Row {
    /// Whether it may reach the phone of a person who gets only what was asked for: a request
    /// comes with it, the hub sent it (a reminder, a home alert), or it is the digest of such rows.
    /// An app's `message` shares the alert's name and is a message: it needs its request.
    pub(crate) fn wanted(&self) -> bool {
        self.asked.is_some()
            || self.kind == Kind::Digest
            || (self.kind == Kind::Alert
                && self
                    .ask_id
                    .as_deref()
                    .is_some_and(crate::alerts::is_row_name))
    }

    /// Its text collapsed onto one line, for listing it in a message.
    pub(crate) fn flat_text(&self) -> String {
        self.text.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// The inputs for a new pending row.
pub(crate) struct NewRow<'a> {
    pub profile_id: &'a str,
    pub from_chat_id: &'a str,
    pub from_title: &'a str,
    pub kind: Kind,
    pub text: &'a str,
    pub options: &'a [String],
    pub ask_id: Option<&'a str>,
    /// Who asked for it and their words.
    pub asked: Option<&'a str>,
}

const COLUMNS: &str = "id, profile_id, from_chat_id, from_title, kind, text, options_json, \
                       ask_id, created_at, state, delivered_at, decided_at, sent_text, reason, \
                       digest_id, asked";

/// A stored text column that does not read as one of its known values.
fn bad_text(col: usize, why: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(col, rusqlite::types::Type::Text, why.into())
}

fn map_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let kind_s: String = r.get(4)?;
    let state_s: String = r.get(9)?;
    let options_s: String = r.get(6)?;
    Ok(Row {
        id: r.get(0)?,
        profile_id: r.get(1)?,
        from_chat_id: r.get(2)?,
        from_title: r.get(3)?,
        kind: Kind::parse(&kind_s)
            .ok_or_else(|| bad_text(4, format!("unknown gate row kind {kind_s}")))?,
        text: r.get(5)?,
        options: serde_json::from_str(&options_s).unwrap_or_default(),
        ask_id: r.get(7)?,
        created_at: r.get(8)?,
        state: State::parse(&state_s)
            .ok_or_else(|| bad_text(9, format!("unknown gate row state {state_s}")))?,
        delivered_at: r.get(10)?,
        decided_at: r.get(11)?,
        sent_text: r.get(12)?,
        reason: r.get(13)?,
        digest_id: r.get(14)?,
        asked: r.get(15)?,
    })
}

/// Add a new pending row; its id.
pub(crate) fn insert(tx: &Transaction<'_>, row: &NewRow<'_>, now: i64) -> rusqlite::Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let options = serde_json::to_string(row.options)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    tx.execute(
        "INSERT INTO tg_gate_rows (id, profile_id, from_chat_id, from_title, kind, text, \
         options_json, ask_id, created_at, state, asked)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?10)",
        params![
            id,
            row.profile_id,
            row.from_chat_id,
            row.from_title,
            row.kind.as_str(),
            row.text,
            options,
            row.ask_id,
            now,
            row.asked,
        ],
    )?;
    Ok(id)
}

/// The rows of one profile in the given states, oldest first.
pub(crate) fn rows(
    tx: &Transaction<'_>,
    profile: &str,
    states: &[State],
) -> rusqlite::Result<Vec<Row>> {
    if states.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql =
        format!("SELECT {COLUMNS} FROM tg_gate_rows WHERE profile_id = ?1 AND state IN (");
    let names: Vec<&str> = states.iter().map(|s| s.as_str()).collect();
    for i in 0..names.len() {
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push_str(&format!("?{}", i + 2));
    }
    sql.push_str(") ORDER BY created_at ASC, rowid ASC");
    let args: Vec<&dyn rusqlite::ToSql> = std::iter::once(&profile as &dyn rusqlite::ToSql)
        .chain(names.iter().map(|s| s as &dyn rusqlite::ToSql))
        .collect();
    let mut stmt = tx.prepare(&sql)?;
    let rows = stmt.query_map(args.as_slice(), map_row)?.collect();
    rows
}

/// Pending rows not yet handed to the Telegram chat, oldest first.
pub(crate) fn undelivered(tx: &Transaction<'_>, profile: &str) -> rusqlite::Result<Vec<Row>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {COLUMNS} FROM tg_gate_rows WHERE profile_id = ?1 AND state = 'pending' \
         AND delivered_at IS NULL ORDER BY created_at ASC, rowid ASC"
    ))?;
    let rows = stmt.query_map([profile], map_row)?.collect();
    rows
}

/// Mark rows as handed over in a batch. A row already marked keeps its first mark: nothing is
/// batched twice.
pub(crate) fn mark_delivered(
    tx: &Transaction<'_>,
    ids: &[String],
    now: i64,
) -> rusqlite::Result<()> {
    for id in ids {
        tx.execute(
            "UPDATE tg_gate_rows SET delivered_at = ?2 WHERE id = ?1 AND delivered_at IS NULL",
            params![id, now],
        )?;
    }
    Ok(())
}

/// The row is to be handed over again, as if it never was.
pub(crate) fn unmark_delivered(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE tg_gate_rows SET delivered_at = NULL WHERE id = ?1",
        [id],
    )
}

/// The chat's decision. Only a pending or held row can be decided — `false` for anything else,
/// leaving it as it stands.
pub(crate) fn decide(
    tx: &Transaction<'_>,
    id: &str,
    to: State,
    sent_text: Option<&str>,
    reason: Option<&str>,
    digest_id: Option<&str>,
    now: i64,
) -> rusqlite::Result<bool> {
    Ok(tx.execute(
        "UPDATE tg_gate_rows SET state = ?2, decided_at = ?3, sent_text = ?4, reason = ?5, \
         digest_id = COALESCE(?6, digest_id)
         WHERE id = ?1 AND state IN ('pending', 'held')",
        params![id, to.as_str(), now, sent_text, reason, digest_id],
    )? > 0)
}

/// One row's current state; `None` when no row has that id (gone or pruned).
pub(crate) fn state_of(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<State>> {
    let found = tx
        .query_row("SELECT state FROM tg_gate_rows WHERE id = ?1", [id], |r| {
            r.get::<_, String>(0)
        })
        .optional()?;
    found
        .map(|s| State::parse(&s).ok_or_else(|| bad_text(0, format!("unknown gate row state {s}"))))
        .transpose()
}

/// The open row for a waiting question, by its hub id.
pub(crate) fn by_ask_id(tx: &Transaction<'_>, ask_id: &str) -> rusqlite::Result<Option<Row>> {
    tx.query_row(
        &format!("SELECT {COLUMNS} FROM tg_gate_rows WHERE ask_id = ?1 LIMIT 1"),
        [ask_id],
        map_row,
    )
    .optional()
}

/// Tie rows to one digest run. Why each was held is done with: it is being told now.
pub(crate) fn link_digest(
    tx: &Transaction<'_>,
    ids: &[String],
    digest_id: &str,
) -> rusqlite::Result<()> {
    for id in ids {
        tx.execute(
            "UPDATE tg_gate_rows SET digest_id = ?2, reason = NULL WHERE id = ?1",
            params![id, digest_id],
        )?;
    }
    Ok(())
}

/// The rows that carried one digest, oldest first.
pub(crate) fn rows_in_digest(tx: &Transaction<'_>, digest_id: &str) -> rusqlite::Result<Vec<Row>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {COLUMNS} FROM tg_gate_rows WHERE digest_id = ?1 ORDER BY created_at ASC, rowid ASC"
    ))?;
    let rows = stmt.query_map([digest_id], map_row)?.collect();
    rows
}

/// Decided rows older than `before` go; open ones never do. Answers how many went.
pub(crate) fn prune(tx: &Transaction<'_>, before: i64) -> rusqlite::Result<usize> {
    tx.execute(
        "DELETE FROM tg_gate_rows WHERE decided_at IS NOT NULL AND created_at < ?1",
        params![before],
    )
}

/// Whether a digest already ran for that profile on that local day ("YYYY-MM-DD").
pub(crate) fn digest_sent_on(
    tx: &Transaction<'_>,
    profile: &str,
    day: &str,
) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT 1 FROM tg_gate_digest_days WHERE profile_id = ?1 AND day = ?2",
        params![profile, day],
        |_| Ok(()),
    )
    .optional()
    .map(|o| o.is_some())
}

/// Stamp that a digest ran for that profile on that local day.
pub(crate) fn note_digest_day(
    tx: &Transaction<'_>,
    profile: &str,
    day: &str,
    now: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO tg_gate_digest_days (profile_id, day, sent_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(profile_id, day) DO UPDATE SET sent_at = ?3",
        params![profile, day, now],
    )?;
    Ok(())
}

// ---- timing (pure: the caller reads the rows and the clock) ---------------------------------

/// Hand the Telegram chat a batch this long after the first pending row arrives.
pub(crate) const FLUSH_AFTER_MS: i64 = 30_000;
/// A message or alert nobody decided in this long goes to the phone as it came.
pub(crate) const FALLBACK_MESSAGE_MS: i64 = 300_000;
/// Questions and approvals do not wait that long.
pub(crate) const FALLBACK_ASK_MS: i64 = 60_000;
/// Decided rows stay in the ledger this long, so the Telegram chat can look back.
pub(crate) const KEEP_DAYS_MS: i64 = 30 * 86_400_000;

/// The local calendar day ("YYYY-MM-DD") `now_ms` falls on under a clock set `offset_secs` from
/// UTC.
pub(crate) fn local_day(now_ms: i64, offset_secs: i64) -> Option<String> {
    let secs = now_ms.div_euclid(1000).checked_add(offset_secs)?;
    chrono::DateTime::from_timestamp(secs, 0).map(|d| d.format("%Y-%m-%d").to_string())
}

/// Is the daily digest due? `now_ms` under a clock set `offset_secs` from UTC, with the chosen
/// time `at` ("HH:MM", local): due once the day reaches it and one has not run that day
/// (`sent_today`). Answers the local day to stamp when a run is due — `None` when it is not yet
/// due, already ran, or the setting does not read as a time. A bad time is never due.
pub(crate) fn digest_due(
    now_ms: i64,
    offset_secs: i64,
    at: &str,
    sent_today: bool,
) -> Option<String> {
    if sent_today {
        return None;
    }
    let (h, m) = crate::telegram::hhmm(at)?;
    let secs = now_ms.div_euclid(1000).checked_add(offset_secs)?;
    if secs.rem_euclid(86_400) / 60 < i64::from(h * 60 + m) {
        return None;
    }
    chrono::DateTime::from_timestamp(secs, 0).map(|d| d.format("%Y-%m-%d").to_string())
}

/// Time to hand over a batch? A question or approval jumps the wait; otherwise it is due once
/// the oldest undelivered row has waited [`FLUSH_AFTER_MS`].
pub(crate) fn flush_due(undelivered: &[Row], now: i64) -> bool {
    if undelivered
        .iter()
        .any(|r| matches!(r.kind, Kind::Ask | Kind::Approval))
    {
        return true;
    }
    undelivered
        .iter()
        .map(|r| r.created_at)
        .min()
        .is_some_and(|oldest| now - oldest >= FLUSH_AFTER_MS)
}

/// Time to send a pending row to the phone unfiltered? Questions and approvals fall back after
/// [`FALLBACK_ASK_MS`], everything else after [`FALLBACK_MESSAGE_MS`]. `scale` replaces both when
/// set (a test hook). Only a still-pending row can come due.
/// `since` is when the row could first have gone: when it was made, or the end of the quiet hours
/// it was made in.
pub(crate) fn fallback_due(row: &Row, since: i64, now: i64, scale: Option<i64>) -> bool {
    if row.state != State::Pending {
        return false;
    }
    let limit = match row.kind {
        Kind::Ask | Kind::Approval => scale.unwrap_or(FALLBACK_ASK_MS),
        _ => scale.unwrap_or(FALLBACK_MESSAGE_MS),
    };
    now - since >= limit
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::db::{Database, MigrationRegistry};

    fn new_row<'a>(
        profile: &'a str,
        kind: Kind,
        text: &'a str,
        ask_id: Option<&'a str>,
    ) -> NewRow<'a> {
        NewRow {
            profile_id: profile,
            from_chat_id: "chat-1",
            from_title: "Building the report",
            kind,
            text,
            options: &[],
            ask_id,
            asked: None,
        }
    }

    #[test]
    fn the_ledger_keeps_each_row_once_and_times_its_flush_and_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        reg.initializer("relay", init);
        let db = Database::open(&dir.path().join("t.db"), &reg).unwrap();

        // One row of each kind, created a second apart, the ask carrying option labels.
        let ids: Vec<String> = db
            .write(|tx| {
                let opts = ["Yes".to_owned(), "No".to_owned()];
                let mut v = Vec::new();
                for (i, k) in [
                    Kind::Message,
                    Kind::Ask,
                    Kind::Approval,
                    Kind::Alert,
                    Kind::Digest,
                ]
                .into_iter()
                .enumerate()
                {
                    let ask_id = (k == Kind::Ask).then_some("ask-9");
                    v.push(insert(
                        tx,
                        &NewRow {
                            from_chat_id: "chat-x",
                            from_title: "Report chat",
                            kind: k,
                            text: &format!("t{i}"),
                            options: if k == Kind::Ask { &opts } else { &[] },
                            ask_id,
                            asked: (k == Kind::Message).then_some("Sam: \"tell me when\""),
                            profile_id: "p",
                        },
                        100 + i as i64,
                    )?);
                }
                Ok::<_, rusqlite::Error>(v)
            })
            .unwrap();
        assert_eq!(ids.len(), 5);
        assert_ne!(ids[0], ids[1], "each row gets its own id");

        // Rows read back whole, oldest first.
        let all = db.snapshot(|tx| rows(tx, "p", &[State::Pending])).unwrap();
        assert_eq!(all.len(), 5);
        assert_eq!(all[0].kind, Kind::Message);
        assert_eq!(all[4].kind, Kind::Digest);
        assert_eq!(all[1].ask_id.as_deref(), Some("ask-9"));
        assert_eq!(all[1].options, ["Yes", "No"]);
        assert_eq!(all[0].asked.as_deref(), Some("Sam: \"tell me when\""));
        // What may reach a person who gets only what was asked for: a request, the digest, and
        // what the hub sent.
        let wanted: Vec<bool> = all.iter().map(Row::wanted).collect();
        assert_eq!(wanted, [true, false, false, false, true]);
        let hub = Row {
            ask_id: Some("alert:leak-1".into()),
            ..all[3].clone()
        };
        assert!(hub.wanted());
        assert_eq!(all[0].from_title, "Report chat");

        // Undelivered: all five once; marking twice keeps the same remainder.
        assert_eq!(db.snapshot(|tx| undelivered(tx, "p")).unwrap().len(), 5);
        db.write(|tx| mark_delivered(tx, &ids[..2], 110)).unwrap();
        db.write(|tx| mark_delivered(tx, &ids[..2], 111)).unwrap();
        let open = db.snapshot(|tx| undelivered(tx, "p")).unwrap();
        assert_eq!(
            open.iter().map(|r| r.created_at).collect::<Vec<_>>(),
            vec![102, 103, 104]
        );
        let marked = db.snapshot(|tx| rows(tx, "p", &[State::Pending])).unwrap();
        assert_eq!(
            (marked[0].delivered_at, marked[1].delivered_at),
            (Some(110), Some(110)),
            "the first mark stands: re-marking kept 110, not 111"
        );

        // By ask id: the ask row, and nothing for an unknown id.
        let by_ask = db.snapshot(|tx| by_ask_id(tx, "ask-9")).unwrap().unwrap();
        assert_eq!(by_ask.id, ids[1]);
        assert!(db.snapshot(|tx| by_ask_id(tx, "gone")).unwrap().is_none());

        // Decisions: pending→sent, pending→held then held→sent; a decided row cannot move back.
        assert!(db
            .write(|tx| decide(
                tx,
                &ids[0],
                State::Sent,
                Some("short and plain"),
                None,
                None,
                120
            ))
            .unwrap());
        assert!(db
            .write(|tx| decide(tx, &ids[3], State::Held, None, None, None, 121))
            .unwrap());
        assert!(db
            .write(|tx| decide(
                tx,
                &ids[3],
                State::Sent,
                Some("in the digest"),
                None,
                Some("digest-1"),
                130
            ))
            .unwrap());
        assert!(
            !db.write(|tx| decide(tx, &ids[0], State::Held, None, None, None, 125))
                .unwrap(),
            "a sent row cannot be held again"
        );
        let states = db
            .snapshot(|tx| rows(tx, "p", &[State::Sent, State::Pending]))
            .unwrap();
        assert_eq!(states.iter().filter(|r| r.state == State::Sent).count(), 2);

        // Flush: a message alone waits; at 31 s it is due; an ask jumps the wait.
        let msg_only = vec![all[0].clone()];
        assert!(!flush_due(&msg_only, 100 + 10_000));
        assert!(flush_due(&msg_only, 100 + 31_000));
        assert!(
            flush_due(&[all[1].clone()], all[1].created_at),
            "an ask at once"
        );

        // Fallback: messages wait five minutes, approvals one; a decided row never; `scale` shortens both.
        let msg = &all[0];
        assert!(!fallback_due(msg, 100, 100 + 240_000, None));
        assert!(fallback_due(msg, 100, 100 + 300_000, None));
        let approval = &all[2];
        assert!(!fallback_due(approval, 102, 102 + 59_000, None));
        assert!(fallback_due(approval, 102, 102 + 60_000, None));
        assert!(
            fallback_due(msg, 100, 100 + 240_000, Some(60_000)),
            "the debug scale"
        );
        let sent = db.snapshot(|tx| by_ask_id(tx, "ask-9")).unwrap().unwrap(); // still pending ask row
        assert!(fallback_due(&sent, 102, 102 + 60_000, None));
        let decided: Row = {
            let mut r = all[0].clone();
            r.state = State::Sent;
            r
        };
        assert!(
            !fallback_due(&decided, 100, i64::MAX / 2, Some(1)),
            "a decided row never falls back"
        );

        // Digest: rows tie to one run; the day stamp is kept once per profile and day.
        db.write(|tx| link_digest(tx, &[ids[0].clone(), ids[3].clone()], "digest-1"))
            .unwrap();
        let in_digest = db.snapshot(|tx| rows_in_digest(tx, "digest-1")).unwrap();
        assert_eq!(
            in_digest.iter().map(|r| r.id.clone()).collect::<Vec<_>>(),
            vec![ids[0].clone(), ids[3].clone()]
        );
        assert!(!db
            .snapshot(|tx| digest_sent_on(tx, "p", "2026-11-30"))
            .unwrap());
        db.write(|tx| note_digest_day(tx, "p", "2026-11-30", 500))
            .unwrap();
        assert!(db
            .snapshot(|tx| digest_sent_on(tx, "p", "2026-11-30"))
            .unwrap());
        assert!(!db
            .snapshot(|tx| digest_sent_on(tx, "other", "2026-11-30"))
            .unwrap());

        // Due-time (pure): 18:00 local, once per local day, and a broken time never. The instants
        // are built by their *local* reading of one chosen midnight plus hours and minutes.
        let day0: i64 = 20_000 * 86_400;
        let at_case = |at: &str, hour: i64, min: i64, off: i64| {
            digest_due(
                (day0 + hour * 3_600 + min * 60 - off) * 1_000,
                off,
                at,
                false,
            )
        };
        let the_day = local_day(day0 * 1_000, 0).unwrap();
        assert_eq!(at_case("18:00", 17, 59, 0), None);
        assert_eq!(
            at_case("18:00", 18, 0, 0).as_deref(),
            Some(the_day.as_str())
        );
        assert_eq!(
            at_case("18:00", 23, 59, 0).as_deref(),
            Some(the_day.as_str())
        );
        // An east clock reaches the same local time from an earlier instant...
        assert_eq!(
            at_case("18:00", 18, 0, 7_200).as_deref(),
            Some(the_day.as_str())
        );
        // ...and a west clock's late evening belongs to the day before.
        let west_at = digest_due((day0 + 30 * 60) * 1_000, -7_200, "18:00", false);
        let prev_day = local_day((day0 + 30 * 60) * 1_000, -7_200).unwrap();
        assert_eq!(west_at.as_deref(), Some(prev_day.as_str()));
        assert_ne!(
            prev_day, the_day,
            "the west clock is a day behind at that instant"
        );
        // Already run that day: no second run. Times the settings could not hold are never due.
        assert!(digest_due((day0 + 19 * 3_600) * 1_000, 0, "18:00", true).is_none());
        for bad in ["25:00", "18:60", "8:00", "18:00x", "morning"] {
            assert_eq!(at_case(bad, 23, 59, 0), None, "{bad} is no time");
        }

        // Prune: old decided rows go, open ones stay.
        let (old_done, old_open) = db
            .write(|tx| {
                Ok::<_, rusqlite::Error>((
                    insert(tx, &new_row("p", Kind::Message, "old done", None), 10)?,
                    insert(tx, &new_row("p", Kind::Alert, "old open", None), 20)?,
                ))
            })
            .unwrap();
        db.write(|tx| decide(tx, &old_done, State::Dropped, None, Some("noise"), None, 40))
            .unwrap();
        let gone = db.write(|tx| prune(tx, 50)).unwrap();
        assert_eq!(gone, 1);
        assert!(db.snapshot(|tx| by_ask_id(tx, "ask-9")).unwrap().is_some());
        let left = db.snapshot(|tx| rows(tx, "p", &[State::Pending])).unwrap();
        assert!(left.iter().any(|r| r.id == old_open), "the open row stays");
        assert!(!left.iter().any(|r| r.id == old_done));
    }
}
