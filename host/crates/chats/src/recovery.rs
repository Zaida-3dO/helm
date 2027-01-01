//! After a failure: trying again, moving to another model, and saying so when nothing helped.
//!
//! Every turn or start that fails opens (or continues) one row in `chat_failures`: what went
//! wrong ([`crate::failure`]), how often it was tried again, on which models, and how it ended.
//! The watch in [`crate::outage`] calls [`pass`] at every look, and each open row takes its next
//! step ([`decide`], one table):
//!
//! 1. **The same again**, after the fault's own waits. A message Claude never read simply goes
//!    again. A turn that was cut short is asked to check the current state first and not repeat
//!    what may already have happened, and what still waits follows it.
//! 2. **Another model**, when the fault may be the model's and a [`crate::seams::NextModel`]
//!    names one.
//! 3. **The person**: one line in the chat and one flag, saying what happened and what to do.
//!
//! A chat that was stopped on purpose or archived is never carried on, and one the person has started
//! writing in since is left alone until they have sent that or cleared it. A chat a used-up plan allowance stopped
//! moves at once to a local model, when the [`crate::seams::NextModel`] names one that takes the conversation;
//! else it waits for its [`crate::seams::LimitClock`], never for a timer. The rows stay behind, so a cause that keeps
//! coming back can be found and fixed.

use crate::actor::Cmd;
use crate::failure::{self, Fault, Weight};
use crate::outcome::TurnOutcome;
use crate::runtime::{ChatRuntime, Shared};
use crate::session_log::{self, RowWrite};
use crate::submit::{insert_submission, NewSubmission};
use crate::types::{
    ChatEvent, ChatSetModelArgs, ChatStatus, SubmissionMode, SubmissionOrigin, SubmissionState,
};
use chrono::TimeZone;
use helm_core::plan_limits::Why;
use helm_ipc::ApiError;
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::json;

/// A failure older than this is no longer carried on by itself.
pub(crate) const RECENT_MS: i64 = 6 * 60 * 60 * 1000;
/// Chats that failed together are tried again this far apart, in the order they failed.
pub(crate) const STAGGER_MS: i64 = 10_000;
/// Failures closer together than this count as together.
const TOGETHER_MS: i64 = 5_000;
/// After handing a chat over again, do not do it again for this long even if it still reads as
/// stopped.
const AFTER_SEND_MS: i64 = 10 * 60_000;
/// Tries for one run of failures, whatever their causes and models: a chat that keeps finding new
/// ways to fail is left to the person in the end.
const MAX_TOTAL: u32 = 12;
/// Between two tries over a used-up allowance, whatever the clock says.
const LIMIT_GAP_MS: i64 = 5 * 60_000;
/// Rows kept for looking back.
const KEEP_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// Bytes of the error kept.
const ERROR_KEEP: usize = 4 * 1024;

/// The fixed prompt for a chat whose turn the connection or the service cut short.
pub const OUTAGE_CONTINUATION_TEXT: &str = "Your last turn was cut short because the connection \
or the service failed, not because of anything you did. Before you carry on, check the current \
state (files, branches, running processes and any command or helper you had started) and do not repeat an \
action that may already have completed. Then continue the task.";

/// The fixed prompt for a chat whose turn ended because its worker stopped unexpectedly.
pub const WORKER_EXIT_CONTINUATION_TEXT: &str = "Your last turn was cut short because Helm's \
worker process stopped unexpectedly, not because of anything you did. Before you carry on, check \
the current state (files, branches, running processes and any command or helper you had started) and do \
not repeat an action that may already have completed. Then continue the task.";

/// The fixed prompt for a chat whose turn the plan's allowance cut short, once it is open again.
pub const LIMIT_CONTINUATION_TEXT: &str = "Your last turn was cut short because the plan's usage \
allowance ran out. It is open again. Before you carry on, check the current state (files, \
branches, running processes and any command or helper you had started) and do not repeat an action that \
may already have completed. Then continue the task.";

/// The fixed prompt for a chat the plan's allowance stopped, once it has moved to a local model.
pub const LIMIT_LOCAL_CONTINUATION_TEXT: &str = "Your last turn was cut short because the plan's \
usage allowance ran out, and this chat now runs on a local model. Before you carry on, check the \
current state (files, branches, running processes and any command or helper you had started) and \
do not repeat an action that may already have completed. Then continue the task.";

/// The fixed prompt for a chat whose turn ended with any other error.
pub const ERROR_CONTINUATION_TEXT: &str = "Your last turn ended with an error before it was \
finished. Before you carry on, check the current state (files, branches, running processes and \
any command or helper you had started) and do not repeat an action that may already have completed. Then \
continue the task.";

fn continuation_text(fault: Fault) -> &'static str {
    match fault {
        Fault::Connection | Fault::Service | Fault::LocalServer | Fault::PaidService => {
            OUTAGE_CONTINUATION_TEXT
        }
        Fault::WorkerExit | Fault::Start => WORKER_EXIT_CONTINUATION_TEXT,
        Fault::Limit => LIMIT_CONTINUATION_TEXT,
        _ => ERROR_CONTINUATION_TEXT,
    }
}

pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_failures (
             id        INTEGER PRIMARY KEY,
             chat_id   TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
             kind      TEXT NOT NULL,
             error     TEXT NOT NULL,
             run_id    TEXT,
             began_at  INTEGER NOT NULL,
             last_at   INTEGER NOT NULL,
             tries     INTEGER NOT NULL DEFAULT 0,
             total     INTEGER NOT NULL DEFAULT 0,
             models    TEXT NOT NULL DEFAULT '[]',
             next_at   INTEGER,
             asked     INTEGER NOT NULL DEFAULT 0,
             told      INTEGER NOT NULL DEFAULT 0,
             state     TEXT NOT NULL CHECK (state IN ('retrying', 'recovered', 'left', 'known', 'closed')),
             how       TEXT,
             ended_at  INTEGER
         );
         CREATE TABLE IF NOT EXISTS chat_limit_moves (
             chat_id   TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE,
             model     TEXT,
             effort    TEXT,
             moved_to  TEXT NOT NULL,
             until     INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS chat_failures_chat ON chat_failures(chat_id, id);
         CREATE UNIQUE INDEX IF NOT EXISTS chat_failures_open ON chat_failures(chat_id)
             WHERE state = 'retrying';",
    )?;
    tx.execute(
        "DELETE FROM chat_failures WHERE ended_at < ?1",
        [helm_core::now_ms() - KEEP_MS],
    )?;
    Ok(())
}

/// SQL: chat `c` has failed and Helm will try it again by itself shortly, so it has not ended yet
/// for anyone who waits on it. A wait for the plan's allowance can last hours and does not count.
pub const RETRY_PENDING_SQL: &str =
    "EXISTS(SELECT 1 FROM chat_failures f WHERE f.chat_id = c.id AND f.state = 'retrying'
            AND f.next_at IS NOT NULL AND f.kind <> 'limit'
            AND NOT (trim(COALESCE(c.draft, '')) <> '' AND c.draft_revision > f.last_at))";

// ------------------------------------------------------------------ what the actor records

/// A turn or start of this chat just failed with `error`. Written before the chat shows as
/// interrupted, so nobody sees the stop without what Helm does about it.
pub(crate) fn failed(sh: &Shared, chat_id: &str, error: &str, run: Option<&str>, now: i64) {
    let noted = sh.db.write(|tx| note(tx, chat_id, error, run, now));
    match noted {
        Ok(Some(Fault::Limit)) => {
            if let Some(clock) = sh.limit_clock.get() {
                clock.refused(chat_id, error, now);
            }
        }
        Ok(_) => {}
        Err(e) => log::error!("chat {chat_id}: the failure was not recorded: {e}"),
    }
    // A failure with nothing to wait for takes its next step now.
    sh.outage_poke.notify_one();
}

fn note(
    tx: &Transaction<'_>,
    chat_id: &str,
    error: &str,
    run: Option<&str>,
    now: i64,
) -> rusqlite::Result<Option<Fault>> {
    let chat: Option<(String, Option<String>)> = tx
        .query_row(
            &format!(
                "SELECT COALESCE(c.provider, ''), {} FROM chats c WHERE c.id = ?1",
                crate::local::MODEL_ID_SQL
            ),
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((provider, model)) = chat else {
        return Ok(None);
    };
    let fault = failure::read(error, failure::On::of(&provider));
    let open: Option<(i64, String, u32, u32, String)> = tx
        .query_row(
            "SELECT id, kind, tries, total, models FROM chat_failures
             WHERE chat_id = ?1 AND state = 'retrying'",
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    // Tries are counted per cause: what one used up does not take from the few another allows.
    let (tries, total) = match &open {
        Some((_, kind, tries, total, _)) if kind == fault.as_str() => (*tries, *total),
        Some((_, _, _, total, _)) => (0, *total),
        None => (0, 0),
    };
    let next_at = if fault == Fault::Limit {
        Some(now + LIMIT_GAP_MS * i64::from(tries.min(6)))
    } else {
        let wait = fault.plan().waits.get(tries as usize);
        let ahead: i64 = tx.query_row(
            "SELECT count(*) FROM chat_failures
             WHERE state = 'retrying' AND kind = ?1 AND chat_id <> ?2 AND last_at > ?3",
            params![fault.as_str(), chat_id, now - TOGETHER_MS],
            |r| r.get(0),
        )?;
        wait.filter(|_| total < MAX_TOTAL)
            .map(|w| now + w + ahead * STAGGER_MS)
    };
    let mut models: Vec<String> = open
        .as_ref()
        .and_then(|o| serde_json::from_str(&o.4).ok())
        .unwrap_or_default();
    if let Some(m) = model.filter(|m| !models.contains(m)) {
        models.push(m);
    }
    let error = session_log::cut(error, ERROR_KEEP);
    let models = json!(models).to_string();
    match open {
        Some((id, ..)) => tx.execute(
            "UPDATE chat_failures SET kind = ?2, error = ?3, run_id = ?4, last_at = ?5, tries = ?6,
                 total = ?7, models = ?8, next_at = ?9, asked = 0, told = 0 WHERE id = ?1",
            params![
                id,
                fault.as_str(),
                error,
                run,
                now,
                tries,
                total,
                models,
                next_at
            ],
        )?,
        None => tx.execute(
            "INSERT INTO chat_failures(chat_id, kind, error, run_id, began_at, last_at, models,
                 next_at, state) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, 'retrying')",
            params![chat_id, fault.as_str(), error, run, now, models, next_at],
        )?,
    };
    Ok(Some(fault))
}

/// A turn of this chat ended without failing: whatever it was recovering from is over.
pub(crate) fn settled(
    tx: &Transaction<'_>,
    chat_id: &str,
    outcome: TurnOutcome,
    now: i64,
) -> rusqlite::Result<()> {
    let (state, how) = if outcome == TurnOutcome::Complete {
        ("recovered", None)
    } else {
        ("closed", Some("stopped"))
    };
    tx.execute(
        "UPDATE chat_failures SET state = ?2, ended_at = ?3, how = COALESCE(?4, CASE
             WHEN total = 0 THEN 'the chat went on by itself or was written to'
             WHEN json_array_length(models) > 1 THEN 'another model' ELSE 'tried again' END)
         WHERE chat_id = ?1 AND state = 'retrying'",
        params![chat_id, state, now, how],
    )?;
    Ok(())
}

/// Whether this chat's waiting messages are in this module's hands: it stopped on a failure and
/// nothing has run since. Whatever else hands waiting messages over leaves such a chat alone.
pub(crate) fn owns(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT c.status = 'interrupted' AND COALESCE((SELECT f.state IN ('retrying', 'left', 'known')
             FROM chat_failures f WHERE f.chat_id = c.id ORDER BY f.id DESC LIMIT 1), 0)
         FROM chats c WHERE c.id = ?1",
        [chat_id],
        |r| r.get(0),
    )
    .optional()
    .map(|o| o.unwrap_or(false))
}

/// Whether a quiet chat is about to work without anyone doing anything: a message is on its way to
/// it, or it failed and is tried again shortly. Not a chat that is left to the person, whose
/// waiting messages go with whatever is sent next.
pub fn about_to_work(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<bool> {
    let (sent, retrying): (bool, bool) = tx.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM submissions WHERE chat_id = c.id
                           AND state IN ('saved', 'queued', 'dispatching', 'accepted')),
                    {RETRY_PENDING_SQL} FROM chats c WHERE c.id = ?1"
        ),
        [chat_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(retrying || (sent && !owns(tx, chat_id)?))
}

/// Whether the turn `run` got far enough that it has to be carried on in words. Not when Claude
/// never read the message that opened it: sending that message again is all there is to do.
pub(crate) fn was_under_way(tx: &Transaction<'_>, run: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM submission_meta m JOIN submissions s ON s.id = m.submission_id
                       WHERE m.run_id = ?1 AND s.state IN ('delivered', 'complete'))
             OR (NOT EXISTS(SELECT 1 FROM submission_meta m JOIN submissions s ON s.id = m.submission_id
                            WHERE m.run_id = ?1 AND s.state IN ('saved', 'dispatching', 'accepted'))
                 AND EXISTS(SELECT 1 FROM runs r WHERE r.id = ?1 AND r.status IN ('interrupted', 'error')))",
        [run],
        |r| r.get(0),
    )
}

/// The waiting message a stopped chat would go on with: `None` when there is none, or when a turn
/// that was cut short is carried on first.
pub fn goes_on_with(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<Option<String>> {
    let run: Option<String> = tx
        .query_row(
            "SELECT run_id FROM chat_failures WHERE chat_id = ?1 AND state = 'retrying'",
            [chat_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if run.is_some_and(|run| was_under_way(tx, &run).unwrap_or(true)) {
        return Ok(None);
    }
    tx.query_row(
        "SELECT id FROM submissions WHERE chat_id = ?1 AND state = 'saved'
         ORDER BY created_at, rowid LIMIT 1",
        [chat_id],
        |r| r.get(0),
    )
    .optional()
}

/// Whether a restart cut the chat's last turn short after Claude had begun on it.
pub(crate) fn last_turn_was_cut(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<bool> {
    let last: Option<(String, String)> = tx
        .query_row(
            "SELECT id, status FROM runs WHERE chat_id = ?1 ORDER BY started_at DESC, rowid DESC LIMIT 1",
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match last {
        Some((run, status)) if status == TurnOutcome::Interrupted.as_str() => {
            was_under_way(tx, &run)
        }
        _ => Ok(false),
    }
}

// ------------------------------------------------------------------ the next step

/// One open failure, with where its chat is now.
#[derive(Clone, Debug)]
struct Open {
    id: i64,
    chat_id: String,
    fault: Fault,
    error: String,
    run: Option<String>,
    last_at: i64,
    tries: u32,
    next_at: Option<i64>,
    asked: bool,
    /// The chat has been told it waits for the plan's allowance.
    told: bool,
    models: Vec<String>,
    status: ChatStatus,
    archived: bool,
    /// The person has written in the chat's draft since it failed.
    writing: bool,
}

impl Open {
    /// A chat whose turn waits at its start: nothing failed, so only the move reads this.
    fn held(chat_id: String) -> Self {
        Self {
            id: 0,
            chat_id,
            fault: Fault::Limit,
            error: String::new(),
            run: None,
            last_at: 0,
            tries: 0,
            next_at: None,
            asked: false,
            told: false,
            models: Vec::new(),
            status: ChatStatus::Starting,
            archived: false,
            writing: false,
        }
    }
}

fn open_rows(tx: &Transaction<'_>, only: Option<&str>) -> rusqlite::Result<Vec<Open>> {
    let mut st = tx.prepare(
        "SELECT f.id, f.chat_id, f.kind, f.error, f.run_id, f.last_at, f.tries, f.next_at, f.asked,
                f.models, c.status, c.archived,
                trim(COALESCE(c.draft, '')) <> '' AND c.draft_revision > f.last_at, f.told
         FROM chat_failures f JOIN chats c ON c.id = f.chat_id
         WHERE f.state = 'retrying' AND (?1 IS NULL OR f.chat_id = ?1)
           AND COALESCE(c.provider, '') <> 'image'
         ORDER BY f.next_at, f.id LIMIT 300",
    )?;
    let rows = st.query_map([only], |r| {
        Ok(Open {
            id: r.get(0)?,
            chat_id: r.get(1)?,
            fault: Fault::parse(&r.get::<_, String>(2)?),
            error: r.get(3)?,
            run: r.get(4)?,
            last_at: r.get(5)?,
            tries: r.get(6)?,
            next_at: r.get(7)?,
            asked: r.get(8)?,
            models: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
            status: ChatStatus::parse(&r.get::<_, String>(10)?),
            archived: r.get(11)?,
            writing: r.get(12)?,
            told: r.get(13)?,
        })
    })?;
    rows.collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Wait,
    /// The chat has moved on without Helm.
    Close,
    TryAgain,
    /// The plan's allowance stopped it just now: a local model may carry it on before that opens.
    MoveLocal,
    /// Trying the same again is used up (or would not help).
    NextModel,
    Leave,
}

/// What an open failure does now. `opens_at`: the limit clock's answer, asked for
/// [`Fault::Limit`] only (`None` when it knows nothing or there is none).
fn decide(f: &Open, now: i64, online: bool, opens_at: Option<i64>) -> Step {
    if f.archived || !(f.status.is_busy() || f.status == ChatStatus::Interrupted) {
        return Step::Close;
    }
    if f.status.is_busy() {
        return Step::Wait;
    }
    if f.writing {
        return Step::Wait;
    }
    if f.asked {
        return Step::TryAgain;
    }
    let due = f.next_at.is_some_and(|t| t <= now);
    if f.fault == Fault::Limit {
        return match opens_at {
            None => Step::Leave,
            Some(t) if t <= now && due => Step::TryAgain,
            Some(t) if t > now && !f.told => Step::MoveLocal,
            Some(_) => Step::Wait,
        };
    }
    if now - f.last_at > RECENT_MS {
        return Step::Leave;
    }
    match f.next_at {
        None if f.fault.plan().another_model => Step::NextModel,
        None => Step::Leave,
        Some(_) if !due || (f.fault == Fault::Connection && !online) => Step::Wait,
        Some(_) => Step::TryAgain,
    }
}

/// Whether a chat waits to be tried again once the connection is back.
pub(crate) fn waits_for_connection(rt: &ChatRuntime) -> Vec<String> {
    rt.db()
        .snapshot(|tx| {
            let mut st = tx.prepare(
                "SELECT chat_id FROM chat_failures WHERE state = 'retrying' AND kind = ?1",
            )?;
            let rows = st.query_map([Fault::Connection.as_str()], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<Vec<String>>>()
        })
        .unwrap_or_default()
}

/// Every open failure takes its next step. Blocking: call it off the async threads.
pub(crate) fn pass(rt: &ChatRuntime, now: i64, online: bool) {
    go_back(rt, now);
    move_held(rt);
    let rows = match rt.db().snapshot(|tx| open_rows(tx, None)) {
        Ok(rows) => rows,
        Err(e) => return log::warn!("the failed chats could not be read: {e}"),
    };
    for f in rows {
        let opens_at = (f.fault == Fault::Limit)
            .then(|| rt.sh.limit_clock.get())
            .flatten()
            .and_then(|c| c.opens_at(&f.chat_id, now));
        let done = match decide(&f, now, online, opens_at) {
            Step::Wait => match opens_at.filter(|t| *t > now) {
                Some(at) => say_when(rt, &f, at, now),
                None => Ok(()),
            },
            Step::Close => close(rt, &f, "the chat went on without Helm", now),
            Step::TryAgain => try_again(rt, &f, now),
            Step::MoveLocal => move_local(rt, f.clone(), opens_at.unwrap_or(now), now),
            Step::NextModel => next_model(rt, f.clone(), now),
            Step::Leave => leave(rt, &f, now),
        };
        if let Err(e) = done {
            log::warn!("chat {}: its failure was not dealt with: {}", f.chat_id, e);
        }
    }
}

/// Once for each refusal, the chat says that it goes on by itself, and when.
fn say_when(rt: &ChatRuntime, f: &Open, at: i64, now: i64) -> rusqlite::Result<()> {
    let time = |ms: i64| chrono::Local.timestamp_millis_opt(ms).single();
    let when = match (time(at), time(now)) {
        (Some(at), Some(now)) if at.date_naive() == now.date_naive() => at.format("at %H:%M"),
        (Some(at), _) => at.format("on %a %-d %b at %H:%M"),
        _ => return Ok(()),
    };
    let line = format!(
        "{}. This chat goes on by itself when it opens again, {when}.",
        f.fault.says()
    );
    rt.db()
        .write(|tx| {
            let first = tx.execute(
            "UPDATE chat_failures SET told = 1 WHERE id = ?1 AND told = 0 AND state = 'retrying'",
            [f.id],
        )?;
            (first == 1)
                .then(|| context_row(rt, tx, &f.chat_id, &line, now))
                .transpose()
        })
        .map(|line| show(rt, &f.chat_id, line))
}

fn close(rt: &ChatRuntime, f: &Open, how: &str, now: i64) -> rusqlite::Result<()> {
    rt.db().write(|tx| end(tx, f.id, "closed", how, now))
}

fn end(tx: &Transaction<'_>, id: i64, state: &str, how: &str, now: i64) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE chat_failures SET state = ?2, how = ?3, ended_at = ?4, asked = 0
         WHERE id = ?1 AND state = 'retrying'",
        params![id, state, how, now],
    )?;
    Ok(())
}

/// Hand the chat over again: the note that carries a cut turn on, if there was one, then every
/// message still waiting, in order. Nothing is sent if the chat has moved on since it was read.
fn try_again(rt: &ChatRuntime, f: &Open, now: i64) -> rusqlite::Result<()> {
    // The graphics card is held for something else, or the person has unloaded local models: a try
    // spent now would only fail or join what waits already.
    let unloaded = f.fault == Fault::LocalServer && rt.local_models().is_some_and(|l| l.unloaded());
    if unloaded
        || crate::submit::kept_back(rt, &f.chat_id)
        || crate::submit::card_taken(rt, &f.chat_id)
    {
        return Ok(());
    }
    let sent = rt.db().write(|tx| {
        let still = open_rows(tx, Some(&f.chat_id))?;
        if !still.iter().any(|s| {
            s.id == f.id
                && s.last_at == f.last_at
                && s.status == ChatStatus::Interrupted
                && !s.archived
        }) {
            return Ok::<_, rusqlite::Error>(None);
        }
        // Only a move off the plan puts a chat it stopped on a local model.
        let moved = f.fault == Fault::Limit
            && tx.query_row(
                &format!(
                    "SELECT {} FROM chats WHERE id = ?1",
                    crate::local::on_card_sql("provider")
                ),
                [&f.chat_id],
                |r| r.get(0),
            )?;
        let text = if moved {
            LIMIT_LOCAL_CONTINUATION_TEXT
        } else {
            continuation_text(f.fault)
        };
        let (waiting, noted): (bool, bool) = tx.query_row(
            "SELECT count(*) > 0, COALESCE(max(text = ?2), 0) FROM submissions
             WHERE chat_id = ?1 AND state = 'saved'",
            params![f.chat_id, text],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let carry = !noted
            && match &f.run {
                Some(run) => was_under_way(tx, run)?,
                None => false,
            };
        if !carry && !waiting {
            end(tx, f.id, "closed", "nothing was left to send", now)?;
            return Ok(None);
        }
        if carry {
            insert_submission(
                tx,
                &NewSubmission {
                    id: &uuid::Uuid::new_v4().to_string(),
                    chat_id: &f.chat_id,
                    text,
                    mode: SubmissionMode::Prompt,
                    state: SubmissionState::Saved,
                    origin: SubmissionOrigin::App,
                    priority: None,
                    now: crate::submit::ahead_of_waiting(tx, &f.chat_id, now)?,
                    kind: None,
                },
            )?;
        }
        let max = f.fault.plan().waits.len() as u32;
        // What Helm itself said when it ended the turn is said again, not said differently.
        let says = f
            .error
            .strip_suffix('.')
            .filter(|e| e.starts_with(failure::SERVER_KEPT_FAILING))
            .unwrap_or(f.fault.says());
        let line = if moved {
            "Claude's plan allowance is used up, so this chat goes on on a local model.".to_owned()
        } else if f.fault == Fault::Limit {
            "Claude's plan allowance is open again, so Helm is carrying this chat on.".to_owned()
        } else if f.tries < max && max > 1 {
            format!("{says}. Helm is trying again ({} of {max}).", f.tries + 1)
        } else {
            format!("{says}. Helm is trying again.")
        };
        let line = context_row(rt, tx, &f.chat_id, &line, now)?;
        tx.execute(
            "UPDATE chat_failures SET tries = tries + 1, total = total + 1, asked = 0, next_at = ?2
             WHERE id = ?1",
            params![f.id, now + AFTER_SEND_MS],
        )?;
        Ok(Some(line))
    })?;
    if sent.is_some() {
        show(rt, &f.chat_id, sent);
        log::info!(
            "chat {}: trying again after a failure ({})",
            f.chat_id,
            f.fault.as_str()
        );
        crate::submit::emit_pending(rt, &f.chat_id);
        if let Err(e) = rt.command(&f.chat_id, Cmd::HandOver) {
            log::warn!("chat {}: not handed over: {}", f.chat_id, e.message);
        }
    }
    Ok(())
}

/// Move the chat to the next model the list names and try there at once. With no list, or none
/// left on it that takes this conversation, the chat is left to the person.
fn next_model(rt: &ChatRuntime, mut f: Open, now: i64) -> rusqlite::Result<()> {
    while let Some(model) = listed(rt, &f) {
        f.models.push(model.clone());
        if moved_to(rt, &f, &model) {
            return try_on(rt, f, now);
        }
    }
    leave(rt, &f, now)
}

/// A chat the plan stopped goes on at once on a local model of its list, if one takes the
/// conversation. Else it waits for the plan, and says until when.
fn move_local(rt: &ChatRuntime, mut f: Open, opens_at: i64, now: i64) -> rusqlite::Result<()> {
    let waits = f.clone();
    while let Some(model) = listed(rt, &f) {
        f.models.push(model.clone());
        if model.starts_with(crate::local::PREFIX)
            && move_off_plan(rt, &f.chat_id, &model, opens_at, || {
                moved_to(rt, &f, &model)
            })
        {
            return try_on(rt, f, now);
        }
    }
    say_when(rt, &waits, opens_at, now)
}

/// A turn held at its start because the allowance is used up goes on a local model too, when the
/// chat has a list and one on it takes the conversation.
fn move_held(rt: &ChatRuntime) {
    for (chat_id, wait) in rt.hold_waits() {
        if wait.why != Why::Full {
            continue;
        }
        let mut f = Open::held(chat_id);
        while let Some(model) = listed(rt, &f) {
            f.models.push(model.clone());
            if model.starts_with(crate::local::PREFIX)
                && move_off_plan(rt, &f.chat_id, &model, wait.until, || {
                    moved_to(rt, &f, &model)
                })
            {
                break;
            }
        }
    }
}

/// Move a chat from Claude to the local model `to`, noting what it was on so that it goes back
/// once the allowance opens at `until`.
fn move_off_plan(
    rt: &ChatRuntime,
    chat_id: &str,
    to: &str,
    until: i64,
    change: impl FnOnce() -> bool,
) -> bool {
    let was: Option<(Option<String>, Option<String>)> = rt
        .db()
        .snapshot(|tx| {
            tx.query_row(
                &format!(
                    "SELECT model, thinking FROM chats WHERE id = ?1 AND NOT {}",
                    crate::local::not_claude_sql("provider")
                ),
                [chat_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
        })
        .ok()
        .flatten();
    if !change() {
        return false;
    }
    if let Some((model, effort)) = was {
        let noted = rt.db().write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO chat_limit_moves(chat_id, model, effort, moved_to, until)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![chat_id, model, effort, to, until],
            )
        });
        if let Err(e) = noted {
            log::warn!("chat {chat_id}: what it ran on before the limit was not kept: {e}");
        }
    }
    true
}

/// Once the allowance is open again, a chat moved off it goes back to its own model between turns.
/// One whose model someone has changed since keeps that.
fn go_back(rt: &ChatRuntime, now: i64) {
    type Row = (
        String,
        Option<String>,
        Option<String>,
        String,
        String,
        String,
        bool,
    );
    let due: Vec<Row> = match rt.db().snapshot(|tx| {
        let mut st = tx.prepare(
            "SELECT m.chat_id, m.model, m.effort, m.moved_to, COALESCE(c.provider, ''),
                    COALESCE(c.model, ''), c.status IN ('starting', 'running', 'stopping')
             FROM chat_limit_moves m JOIN chats c ON c.id = m.chat_id
             WHERE m.until <= ?1 AND c.archived = 0",
        )?;
        let rows = st.query_map([now], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<_>>()
    }) {
        Ok(rows) => rows,
        Err(e) => return log::warn!("the chats moved off the plan could not be read: {e}"),
    };
    for (chat_id, model, effort, moved_to, provider, name, busy) in due {
        let still = crate::local::id(&provider, &name) == moved_to;
        // The plan's clock may have moved on since the move.
        let shut = helm_core::plan_limits::claude_shut(rt.db(), now).is_some();
        if still && (busy || shut) {
            continue;
        }
        if still {
            let back = crate::submit::chat_set_model(
                rt,
                ChatSetModelArgs {
                    chat_id: chat_id.clone(),
                    model: Some(model.unwrap_or_else(|| "default".to_owned())),
                    effort,
                    reason: Some("Claude's plan allowance is open again.".to_owned()),
                },
            );
            if let Err(e) = back {
                // Still on the stand-in: the note stays, so the next tick tries again, instead
                // of the chat keeping the local model with nothing left to say so.
                log::info!("chat {chat_id}: not moved back to Claude: {}", e.message);
                continue;
            }
        }
        if let Err(e) = rt.db().write(|tx| {
            tx.execute(
                "DELETE FROM chat_limit_moves WHERE chat_id = ?1",
                [&chat_id],
            )
        }) {
            log::warn!("chat {chat_id}: its move off the plan was not cleared: {e}");
        }
    }
}

/// The next model of the chat's list that it has not been on.
fn listed(rt: &ChatRuntime, f: &Open) -> Option<String> {
    rt.sh
        .next_model
        .get()
        .and_then(|n| n.after(&f.chat_id, &f.models, f.fault))
        .filter(|m| !f.models.contains(m))
}

/// Whether the chat now has `model`: one too small for the conversation is refused.
fn moved_to(rt: &ChatRuntime, f: &Open, model: &str) -> bool {
    let moved = crate::submit::chat_set_model(
        rt,
        ChatSetModelArgs {
            chat_id: f.chat_id.clone(),
            model: Some(model.to_owned()),
            effort: None,
            reason: Some(format!("{}.", f.fault.says())),
        },
    );
    if let Err(e) = &moved {
        log::info!("chat {}: not moved to {model}: {}", f.chat_id, e.message);
    }
    moved.is_ok()
}

/// The first try on the model the chat has just moved to.
fn try_on(rt: &ChatRuntime, mut f: Open, now: i64) -> rusqlite::Result<()> {
    rt.db().write(|tx| {
        tx.execute(
            "UPDATE chat_failures SET models = ?2, tries = 0, next_at = ?3 WHERE id = ?1",
            params![f.id, json!(f.models).to_string(), now],
        )
    })?;
    f.tries = 0;
    try_again(rt, &f, now)
}

/// Helm has done what it can: say so in the chat, flag it as loudly as the fault deserves, and
/// put what the person typed back in their draft. Everything else that waits stays waiting, and
/// goes with whatever is sent next.
fn leave(rt: &ChatRuntime, f: &Open, now: i64) -> rusqlite::Result<()> {
    let plan = f.fault.plan();
    if plan.weight == Weight::Known {
        return rt
            .db()
            .write(|tx| end(tx, f.id, "known", "waits for the person", now));
    }
    let what = if f.tries > 0 || f.models.len() > 1 {
        format!("{}, and trying again did not help", f.fault.says())
    } else {
        f.fault.says().to_owned()
    };
    let line = format!("{what}. {}", plan.advice);
    let (line, filed) = rt.db().write(|tx| {
        end(tx, f.id, "left", "waits for the person", now)?;
        crate::submit::typed_to_draft(tx, &f.chat_id)?;
        let shown = context_row(rt, tx, &f.chat_id, &line, now)?;
        // The agent's own question stands, and one flag is enough for what stops every chat.
        let taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_flags WHERE chat_id = ?1
                            OR (?2 AND question = ?3))",
            params![f.chat_id, plan.weight == Weight::High, line],
            |r| r.get(0),
        )?;
        if taken {
            return Ok((shown, false));
        }
        let reason: String = f
            .error
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(240)
            .collect();
        let priority = if plan.weight == Weight::High {
            "high"
        } else {
            "normal"
        };
        crate::flags::file(tx, &f.chat_id, &line, &reason, priority, now).map(|_| (shown, true))
    })?;
    show(rt, &f.chat_id, Some(line));
    crate::submit::emit_chat(rt, &f.chat_id);
    crate::submit::emit_pending(rt, &f.chat_id);
    if filed {
        rt.publish_attention();
    }
    Ok(())
}

/// An open window draws the line [`context_row`] wrote.
fn show(rt: &ChatRuntime, chat_id: &str, line: Option<String>) {
    let row = line.and_then(|key| {
        rt.db()
            .snapshot(|tx| crate::store::message_by_key(tx, chat_id, &key))
            .unwrap_or(None)
    });
    if let Some(row) = row {
        rt.sh.events.emit(
            ChatEvent::Message {
                chat_id: chat_id.to_owned(),
                revision: rt.clock().next(),
                rows: vec![row],
            }
            .to_app_event(),
        );
    }
}

/// A line in the chat; its key.
fn context_row(
    rt: &ChatRuntime,
    tx: &Transaction<'_>,
    chat_id: &str,
    text: &str,
    now: i64,
) -> rusqlite::Result<String> {
    let row = RowWrite {
        source_key: format!("c:failure:{}", uuid::Uuid::new_v4()),
        role: "context",
        text: text.to_owned(),
        thinking: String::new(),
        tool_name: None,
        tool_call_id: None,
        status: "complete",
        timestamp: now,
        details: json!({"contextKind": "interruption"}),
        entry_id: None,
        parent_id: None,
    };
    session_log::upsert_row(tx, &rt.sh.cfg.artifacts(), chat_id, &row, rt.clock().next())?;
    Ok(row.source_key)
}

/// `failures_list {}`: the latest failures of any chat, newest first, for an agent looking for a
/// cause that keeps coming back.
pub(crate) fn list(tx: &Transaction<'_>) -> rusqlite::Result<serde_json::Value> {
    let mut st = tx.prepare(
        "SELECT f.chat_id, c.title, f.kind, substr(f.error, 1, 300), f.state, f.how, f.total,
                f.models, f.began_at, f.last_at, f.next_at
         FROM chat_failures f JOIN chats c ON c.id = f.chat_id
         ORDER BY f.last_at DESC, f.id DESC LIMIT 30",
    )?;
    let rows = st.query_map([], |r| {
        let models: String = r.get(7)?;
        Ok(json!({
            "chatId": r.get::<_, String>(0)?,
            "title": r.get::<_, String>(1)?,
            "kind": r.get::<_, String>(2)?,
            "error": r.get::<_, String>(3)?,
            "state": r.get::<_, String>(4)?,
            "how": r.get::<_, Option<String>>(5)?,
            "tries": r.get::<_, i64>(6)?,
            "modelsTried": serde_json::from_str::<Vec<String>>(&models).unwrap_or_default(),
            "firstAt": r.get::<_, i64>(8)?,
            "lastAt": r.get::<_, i64>(9)?,
            "nextTryAt": r.get::<_, Option<i64>>(10)?,
        }))
    })?;
    Ok(json!({"failures": rows.collect::<rusqlite::Result<Vec<_>>>()?}))
}

/// `chat_retry_now`: the person asks for a stopped chat's next try now, also one Helm had left.
/// Anything Helm would not carry on is refused in plain words.
pub fn retry_now(rt: &ChatRuntime, chat_id: &str) -> Result<bool, ApiError> {
    let asked = rt
        .db()
        .write(|tx| {
            let chat: Option<(String, bool, bool)> = tx
                .query_row(
                    "SELECT status, archived, trim(COALESCE(draft, '')) <> '' FROM chats WHERE id = ?1",
                    [chat_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((status, archived, writing)) = chat else {
                return Ok(Err(crate::ops::not_found()));
            };
            if archived || status != "interrupted" || !owns(tx, chat_id)? {
                return Ok(Err(ApiError::new(
                    "refused",
                    "Helm is not waiting to try that chat again, so there is nothing to try now. \
                     Send a message to carry on.",
                )));
            }
            if writing {
                return Ok(Err(ApiError::new(
                    "refused",
                    "That chat has a message being written: send it to carry on.",
                )));
            }
            // The flag Helm raised when it stopped trying is answered by this.
            tx.execute(
                "DELETE FROM chat_flags WHERE chat_id = ?1 AND created_at =
                     (SELECT ended_at FROM chat_failures WHERE chat_id = ?1 ORDER BY id DESC LIMIT 1)",
                [chat_id],
            )?;
            tx.execute(
                "UPDATE chat_failures SET state = 'retrying', asked = 1, ended_at = NULL, how = NULL
                 WHERE id = (SELECT max(id) FROM chat_failures WHERE chat_id = ?1)",
                [chat_id],
            )?;
            Ok(Ok(true))
        })
        .map_err(|e: rusqlite::Error| ApiError::internal(e.to_string()))??;
    rt.publish_attention();
    rt.sh.outage_poke.notify_one();
    Ok(asked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[rustfmt::skip]
    fn every_failed_chat_has_one_next_step() {
        use ChatStatus::{Idle, Interrupted, Running};
        const NOW: i64 = 100 * 60 * 60 * 1000;
        const MIN: i64 = 60_000;
        let f = |fault: Fault, next_in: Option<i64>| Open {
            id: 1, chat_id: "a".into(), fault, error: "x".into(), run: None, last_at: NOW - MIN,
            tries: 0, next_at: next_in.map(|n| NOW + n), asked: false, told: false, models: vec![],
            status: Interrupted, archived: false, writing: false,
        };
        let off = |change: fn(&mut Open)| { let mut o = f(Fault::Service, Some(0)); change(&mut o); o };
        // (the failure, is the connection up, when the plan opens) -> the step
        let rows = [
            (f(Fault::Service, Some(0)), true, None, Step::TryAgain),
            (f(Fault::Service, Some(1)), true, None, Step::Wait),
            // Only a lost connection waits for the connection.
            (f(Fault::Connection, Some(0)), false, None, Step::Wait),
            (f(Fault::Connection, Some(0)), true, None, Step::TryAgain),
            (f(Fault::LocalServer, Some(0)), false, None, Step::TryAgain),
            // No try left: another model where that may help, else the person.
            (f(Fault::Service, None), true, None, Step::NextModel),
            (f(Fault::ModelGone, None), true, None, Step::NextModel),
            (f(Fault::WorkerExit, None), true, None, Step::Leave),
            (f(Fault::SignIn, None), true, None, Step::Leave),
            // The plan's allowance: only its own clock says when.
            (f(Fault::Limit, Some(0)), true, None, Step::Leave),
            (f(Fault::Limit, Some(0)), true, Some(NOW + 1), Step::MoveLocal),
            (off(|o| { o.fault = Fault::Limit; o.told = true }), true, Some(NOW + 1), Step::Wait),
            (f(Fault::Limit, Some(0)), true, Some(NOW), Step::TryAgain),
            (f(Fault::Limit, Some(1)), true, Some(NOW), Step::Wait),
            // The person has the last word, and a chat that moved on is let go.
            (off(|o| o.writing = true), true, None, Step::Wait),
            (off(|o| { o.writing = true; o.last_at = 0 }), true, None, Step::Wait),
            (off(|o| o.archived = true), true, None, Step::Close),
            (off(|o| o.status = Idle), true, None, Step::Close),
            (off(|o| o.status = Running), true, None, Step::Wait),
            (off(|o| o.last_at = NOW - RECENT_MS - 1), true, None, Step::Leave),
            (off(|o| { o.last_at = 0; o.next_at = None; o.asked = true }), false, None, Step::TryAgain),
        ];
        for (i, (f, online, opens_at, want)) in rows.into_iter().enumerate() {
            assert_eq!(decide(&f, NOW, online, opens_at), want, "row {i}: {f:?}");
        }
    }
}
