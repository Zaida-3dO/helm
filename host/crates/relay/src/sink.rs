//! Telegram into chats, and the mirror back out.
//!
//! **In.** [`ChatSink`] takes each message the hub forwards and puts it into the active Telegram
//! chat ([`crate::telegram::active_chat`]), starting `Telegram <name> <date>` (the profile's
//! display name) when there is none:
//!
//! - It is stored through the chats crate's host send with origin `telegram`, so it never counts
//!   as consent and never trips the user's wait limit (that limit turns a waiting steer into an
//!   interrupt, and applies only to sends typed in Helm's own window).
//! - It never aborts: on a busy chat it is handed to Claude at once and read at the next tool
//!   boundary, whatever the user's send mode is.
//! - Its submission id is fixed per hub message id, so a message delivered twice is stored once.
//! - It is acknowledged to the hub only once it is stored. A chat that is stopping or full is
//!   retried here for a short while first, because the hub resends an unacknowledged message
//!   only on the next line.
//! - While the chat has a question waiting (an agent's multiple-choice or free-text question),
//!   the reply answers it: a number picks that option, and the phone is told what was answered.
//!   Approvals, plans and trust prompts are never answered from Telegram.
//! - A message the hub sends again (no acknowledgement reached it) is handled once: one already
//!   stored as a prompt is not stored again or taken as an answer, and a reply that answered a
//!   question is remembered by its hub id in the profile, so a resend after a restart is not
//!   taken as a new prompt.
//! - `/stop` stops the tagged chat's turn.
//! - `/mode` shows or sets the working mode. Like `/stop` it is answered between the phone and
//!   Helm and never reaches a chat. Only a sender the hub paired with someone on this PC gets
//!   that far, so the command is always one person's own words, never an agent's text.
//!
//! **Out.** While a Telegram turn runs, a mirror task watches the chat (its stored status, the
//! live tools and the transcript) and sends ONE status line up the line, only when it changes and
//! at most every [`STATUS_GAP_MS`]; the hub edits a single Telegram message in place. A turn's
//! answer goes up as soon as its end-of-turn row is in the transcript (the hub then deletes the
//! status) — waiting only for the chat to look idle is not enough, since a message the user
//! queued opens the next turn before that happens. An answer the line will not take is offered
//! again, and the chat is told inside its transcript that the user never saw it, so the agent can
//! send it again. A question goes up as a new message with numbered options; an approval, plan or
//! trust prompt goes up once as a note that it waits in Helm's window. The mirror is
//! harness-level: the agent never has to remember to reply.
//!
//! A failed request is never the answer: error rows are left out, and a turn that stopped on an
//! error gets a plain sentence instead ([`Stop`]). When Helm carries that turn on by itself (a
//! lost connection, a failing service), the exchange stays open with a line saying so, and the
//! continued turn's answer is the one that goes up.

use crate::client::{
    BoxFut, GroupMessage, LineHandle, ServiceOutage, ServiceRecovered, TelegramAlert,
    TelegramMessage, TelegramSink,
};
use crate::exec::AppExecutor;
use crate::telegram::{self, ChatFacts, ChatPort, TagPolicy, TELEGRAM_ORIGIN};
use crate::tg_ledger;
use helm_chats::submit::{
    host_send, host_send_with_attachments, HostFile, HostImage, HostSend, FILE_REFUSED,
    IMAGE_REFUSED,
};
use helm_chats::types::{ChatSource, ChatStatus, InteractionAttention, InteractionMethod};
use helm_chats::ChatRuntime;
use helm_core::db::Database;
use helm_core::plan_limits::Who;
use helm_hosttools::OpInvoker;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The fewest milliseconds between two status updates sent up the line.
pub const STATUS_GAP_MS: i64 = 2_500;
/// How often the mirror looks at the chat.
const POLL: Duration = Duration::from_millis(500);
/// A message that has not started a turn by now gets a final note instead of silence.
pub const START_WAIT_MS: i64 = 120_000;
/// How long a delivery retries a chat that is stopping or full before leaving it to the hub.
const BUSY_RETRY: Duration = Duration::from_secs(20);

/// Where the status and final answer go: the line in the app, a recorder in tests.
/// `person` is the hub person the exchange is for (`""`: nobody named, the hub's own default).
pub trait Upstream: Send + Sync {
    fn status(&self, person: &str, text: &str);
    /// The turn's answer, as a new message. `false` when it was not sent (the line is down);
    /// the mirror then tries it again and tells the chat, so the agent can act on it.
    fn final_answer(&self, person: &str, text: &str) -> bool;
    /// A note to the phone that leaves the live status alone.
    fn notify(&self, _person: &str, _text: &str) {}
}

impl Upstream for LineHandle {
    fn status(&self, person: &str, text: &str) {
        self.telegram_status(person, text)
    }
    fn final_answer(&self, person: &str, text: &str) -> bool {
        self.telegram_final(person, text)
    }
    fn notify(&self, person: &str, text: &str) {
        self.telegram_notify(person, text);
    }
}

/// What the mirror sees of the chat at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snap {
    /// A turn is starting, running or stopping.
    pub busy: bool,
    /// Tools running now, by name.
    pub running: Vec<String>,
    /// The last few tools of this turn, oldest first.
    pub recent: Vec<String>,
    /// A question waiting for the user: its request id and the rendered message.
    pub question: Option<(String, String)>,
    /// Something only Helm's window may answer (an approval, a plan, a trust prompt): its
    /// request id and the note for the phone.
    pub blocked: Option<(String, String)>,
    /// The last assistant text since the turn's baseline.
    pub final_text: Option<String>,
    /// The last transcript row since the baseline that closed a turn (the end-of-turn stop
    /// reason): its id and text. The chat stays busy while a message the user queued opens the
    /// next turn, so this — not an idle sample — is how the mirror knows an answer is ready.
    pub turn_done: Option<(i64, String)>,
    /// The highest transcript row id now.
    pub max_id: i64,
    /// A reply that may not go out yet, for a listener that cannot wait any longer.
    pub withheld: Option<String>,
    /// The chat stopped on an error: what the mirror says instead of an answer.
    pub stopped: Option<Stop>,
    /// A message is saved and waiting to be handed to the chat (for the graphics card, say).
    pub held: bool,
}

/// How a chat's turn stopped, when it stopped on an error.
#[derive(Clone, Debug, PartialEq)]
pub enum Stop {
    /// Helm is about to try the turn again by itself. `headline` is the error's first line.
    Retrying { headline: String },
    /// Any other error, by its first line.
    Error(String),
}

impl Stop {
    /// Read from the chat's row: its status and error, and whether Helm will try again by itself
    /// ([`helm_chats::recovery::RETRY_PENDING_SQL`]). `None` unless it stopped on an error.
    pub fn of(status: &str, error: Option<&str>, retrying: bool) -> Option<Stop> {
        if status != "interrupted" {
            return None;
        }
        let error = error.map(str::trim).filter(|e| !e.is_empty())?;
        let headline = error
            .split("\n\n")
            .next()
            .unwrap_or(error)
            .trim()
            .to_owned();
        Some(if retrying {
            Stop::Retrying { headline }
        } else {
            Stop::Error(headline)
        })
    }

    /// The working line while Helm retries, if it does.
    pub fn status(&self) -> Option<&'static str> {
        match self {
            Stop::Retrying { .. } => Some(telegram::RETRYING),
            _ => None,
        }
    }

    /// The exchange's last word: the error's headline.
    pub fn last_word(&self) -> String {
        match self {
            Stop::Retrying { headline, .. } | Stop::Error(headline) => {
                telegram::render_stopped(headline)
            }
        }
    }
}

/// How long an exchange has waited on Helm's own retry of its stopped turn. Both mirrors keep
/// one, so neither waits past [`telegram::RETRY_HOLD_MS`].
#[derive(Debug, Default)]
pub struct RetryHold {
    since: Option<i64>,
}

impl RetryHold {
    /// Whether the exchange (`begun`: its message is in the transcript) still waits on Helm's
    /// own retry of its stopped turn at `now`.
    pub fn holds(&mut self, s: &Snap, begun: bool, now: i64) -> bool {
        if !begun || !matches!(s.stopped, Some(Stop::Retrying { .. })) {
            return false;
        }
        let since = *self.since.get_or_insert(now);
        now - since < telegram::RETRY_HOLD_MS
    }

    /// The chat is working again: a later stop is timed afresh.
    pub fn reset(&mut self) {
        self.since = None;
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Up {
    Status(String),
    Final(String),
}

/// The mirror's state machine, driven by [`Snap`]s (so it is tested without a runtime).
#[derive(Debug)]
pub struct Mirror {
    pub baseline: i64,
    began: i64,
    started: bool,
    idle_seen: u32,
    last_status: Option<String>,
    last_at: Option<i64>,
    asked: HashSet<String>,
    /// The transcript row of the last answer that reached the phone.
    sent_through: i64,
    /// An answer that had not been confirmed sent yet: its transcript row (if it is a turn's
    /// answer) and its text. The mirror offers it again on every step until [`Self::ack`] says
    /// it went up.
    pending: Option<(Option<i64>, String)>,
    /// Whether an answer of this exchange has gone up, so a close says nothing twice.
    answered: bool,
    /// The pending answer is the exchange's close: once it is sent, the mirror is done.
    closing: bool,
    /// How long the exchange has waited on Helm's own retry of its stopped turn.
    retry: RetryHold,
    pub done: bool,
}

impl Mirror {
    pub fn new(baseline: i64, now: i64) -> Self {
        Mirror {
            baseline,
            began: now,
            started: false,
            idle_seen: 0,
            last_status: None,
            last_at: None,
            asked: HashSet::new(),
            sent_through: 0,
            pending: None,
            answered: false,
            closing: false,
            retry: RetryHold::default(),
            done: false,
        }
    }

    /// Report whether an [`Up::Final`] reached the phone. One that did marks its row delivered
    /// (it is never sent up twice); one that did not stays offered. When the exchange is closed
    /// out, the mirror finishes with the send that carried the last word, not the sample that
    /// found the chat idle.
    pub fn ack(&mut self, text: &str, ok: bool) {
        if self.pending.as_ref().is_none_or(|p| p.1 != text) {
            return;
        }
        if ok {
            if let Some(p) = self.pending.take() {
                if let Some(id) = p.0 {
                    self.sent_through = self.sent_through.max(id);
                }
                self.answered = true;
            }
            if self.closing {
                self.done = true;
            }
        }
    }

    pub fn step(&mut self, s: &Snap, now: i64) -> Vec<Up> {
        let mut out = vec![];
        if self.done {
            return out;
        }
        if let Some(p) = self.pending.clone() {
            // A previous answer is owed to the phone: offer it again before anything new.
            out.push(Up::Final(p.1));
            return out;
        }
        // A message that waits on purpose has not failed to start: the wait is timed from when it
        // is handed over, and the answer still comes to the phone.
        if s.held {
            self.began = now;
        }
        // The exchange's message is in the transcript: a stop seen now is this exchange's.
        let begun = self.started || s.max_id > self.baseline;
        if s.busy {
            self.started = true;
            self.idle_seen = 0;
            self.retry.reset();
            if let Some((id, text)) = &s.turn_done {
                if *id > self.sent_through {
                    // The turn's answer exists. Hand it up now instead of waiting for an idle
                    // sample: a message the user queued is read at the turn's first boundary
                    // and opens the next one, so the chat may never show idle between the
                    // turns and an answer held for a settled sample would never go out.
                    let t = telegram::render_final(Some(text.as_str()));
                    self.pending = Some((Some(*id), t.clone()));
                    out.push(Up::Final(t));
                    return out;
                }
            }
            if let Some((id, text)) = s.question.as_ref().or(s.blocked.as_ref()) {
                if self.asked.insert(id.clone()) {
                    // A new message, so the phone notifies; the hub removes the status.
                    out.push(Up::Final(text.clone()));
                    self.last_status = None;
                    self.last_at = Some(now);
                }
                return out;
            }
            let st = telegram::render_status(&s.running, &s.recent);
            let due = self.last_at.is_none_or(|t| now - t >= STATUS_GAP_MS);
            if self.last_status.as_ref() != Some(&st) && due {
                out.push(Up::Status(st.clone()));
                self.last_status = Some(st);
                self.last_at = Some(now);
            }
        } else if self.retry.holds(s, begun, now) {
            // Helm carries the stopped turn on by itself: the exchange stays open for the
            // continued turn's answer, with a line saying so instead of the error.
            self.started = true;
            self.idle_seen = 0;
            let st = s
                .stopped
                .as_ref()
                .and_then(Stop::status)
                .unwrap_or_default();
            let due = self.last_at.is_none_or(|t| now - t >= STATUS_GAP_MS);
            if self.last_status.as_deref() != Some(st) && due {
                out.push(Up::Status(st.to_owned()));
                self.last_status = Some(st.to_owned());
                self.last_at = Some(now);
            }
        } else if self.started || s.final_text.is_some() || (begun && s.stopped.is_some()) {
            // Settled: seen idle twice in a row, so the last streamed row is flushed.
            self.idle_seen += 1;
            if self.idle_seen >= 2 {
                // Nothing is ever held behind the turn: an idle chat with two settled
                // samples has no more of this exchange to show.
                let unsent = s
                    .turn_done
                    .as_ref()
                    .is_some_and(|(id, _)| *id > self.sent_through);
                let due = match (&s.stopped, &s.turn_done, &s.final_text) {
                    // A turn that stopped on an error says so in words, never with the error
                    // row or a reply the error cut short.
                    (Some(stop), _, _) if !unsent => Some(stop.last_word()),
                    // Its answer went up while the chat was still busy: the exchange just
                    // closes, and says nothing a second time.
                    (_, Some((id, _)), _) if *id <= self.sent_through => None,
                    (_, Some((_, text)), _) => Some(telegram::render_final(Some(text.as_str()))),
                    (_, None, Some(text)) => Some(telegram::render_final(Some(text.as_str()))),
                    (_, None, None) if self.answered => None,
                    (_, None, None) => Some(telegram::render_final(None)),
                };
                match due {
                    Some(t) => {
                        self.pending = Some((s.turn_done.as_ref().map(|(id, _)| *id), t.clone()));
                        self.closing = true;
                        out.push(Up::Final(t));
                    }
                    None => self.done = true,
                }
            }
        } else if now - self.began >= START_WAIT_MS {
            // A turn that never started: say so once and finish. The message itself is saved
            // in the chat, so this note is the extra word, not the only path to the answer.
            out.push(Up::Final(telegram::NOT_STARTED.into()));
            self.done = true;
        }
        out
    }
}

/// The real chat port: facts from the database, creation through the `chat_create` op.
pub(crate) struct RealPort<'a> {
    pub(crate) db: &'a Database,
    pub(crate) rt: &'a ChatRuntime,
    pub(crate) ops: &'a dyn OpInvoker,
    pub(crate) handle: &'a tokio::runtime::Handle,
    pub(crate) folder: &'a str,
    /// What the chats this port starts are for ("Telegram", "voice"), for the log and errors.
    pub(crate) label: &'a str,
    /// The place this port's chats start from: a new chat that names no model opens on the model
    /// this source's list picks.
    pub(crate) source: helm_chats::types::ChatSource,
    /// The model and effort saved for new chats of this kind; `None` passes neither to the op, so
    /// the chat opens on the new-chat default as before.
    pub(crate) new_chat_model: Option<String>,
    pub(crate) new_chat_effort: Option<String>,
    /// Set by `create` when the saved model or effort could not be used and the chat opened on
    /// the app default: what the chat and the phone are told, in plain words.
    pub(crate) ignored: Mutex<Option<String>>,
    /// The profile a new chat is kept to, once created. `None` leaves it unassigned.
    pub(crate) profile_id: Option<String>,
    /// The board a new chat is shown on. `None` names none, so the chat goes where the app puts
    /// it (the board over the folder, else the default board). A board that cannot take the chat
    /// (gone, archived, closed) is left out and the chat opens as it would have without one.
    pub(crate) board_id: Option<String>,
}

/// Whether the chat is archived and the tokens it has used; `None` when it no longer exists.
pub(crate) fn chat_facts(db: &Database, chat_id: &str) -> Option<ChatFacts> {
    db.snapshot(|tx| {
        tx.query_row(
            "SELECT c.archived,
                    (SELECT COALESCE(SUM(
                         COALESCE(json_extract(m.details, '$.usage.inputTokens'), 0)
                       + COALESCE(json_extract(m.details, '$.usage.outputTokens'), 0)), 0)
                     FROM messages m WHERE m.chat_id = c.id AND m.details IS NOT NULL
                       AND json_valid(m.details))
             FROM chats c WHERE c.id = ?1",
            [chat_id],
            |r| {
                Ok(ChatFacts {
                    archived: r.get(0)?,
                    tokens: r.get::<_, i64>(1)?.max(0) as u64,
                })
            },
        )
        .optional()
    })
    .ok()
    .flatten()
}

/// The live chat an archived chat was rolled over into: follow `next_session_id` while each link
/// is itself archived, at most [`crate::voice::MAX_FOLLOW_HOPS`] steps, and answer the first that
/// is not archived (or has been restored). `None` when the chain ends in a missing or still-archived
/// chat, or never starts: today's "gone". The relay tags use this so a roll-over never silently
/// drops a Telegram, voice or speaker tag.
pub(crate) fn live_successor(db: &Database, chat_id: &str) -> Option<String> {
    db.snapshot(|tx| -> rusqlite::Result<Option<String>> {
        let start = tx
            .query_row(
                "SELECT archived, next_session_id FROM chats WHERE id = ?1",
                [chat_id],
                |r| Ok((r.get::<_, bool>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        let mut cur = match start {
            Some((false, _)) => return Ok(None), // not rolled away from
            Some((true, Some(n))) if n != chat_id => n,
            _ => return Ok(None),
        };
        for _ in 0..crate::voice::MAX_FOLLOW_HOPS {
            let row = tx
                .query_row(
                    "SELECT archived, next_session_id FROM chats WHERE id = ?1",
                    [&cur],
                    |r| Ok((r.get::<_, bool>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()?;
            match row {
                None => return Ok(None),
                Some((false, _)) => return Ok(Some(cur)),
                Some((true, Some(n))) if n != cur => cur = n,
                _ => return Ok(None),
            }
        }
        // Still archived after eight links: stop following and let the tag start fresh.
        Ok(None)
    })
    .ok()
    .flatten()
}

/// One line naming a chat for a pointer note: its title and its last plain answer, cut to 300
/// characters together (the speaker lane's own shape for the same idea). `None` when the chat is
/// gone or never answered anything.
pub(crate) fn live_pointer(db: &Database, chat_id: &str) -> Option<String> {
    db.snapshot(|tx| {
        let title: Option<String> = tx
            .query_row("SELECT title FROM chats WHERE id = ?1", [chat_id], |r| {
                r.get(0)
            })
            .optional()?
            .flatten();
        let said: Option<String> = tx
            .query_row(
                "SELECT text FROM messages WHERE chat_id = ?1 AND role = 'assistant'
                 AND active = 1 AND text != '' AND status != 'error'
                 ORDER BY id DESC LIMIT 1",
                [chat_id],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        let Some(title) = title.filter(|t| !t.trim().is_empty()) else {
            return Ok(None);
        };
        let Some(said) = said.filter(|s| !s.trim().is_empty()) else {
            return Ok(None);
        };
        Ok::<_, rusqlite::Error>(Some(
            crate::telegram::cut_chars(&format!("{title} — {said}"), 300).0,
        ))
    })
    .ok()
    .flatten()
}

/// The chat's first context reading — what the newest reply that reports usage held on the way in
/// (input + cache reads + cache writes), oldest such reply. The floor for a channel roll-over size:
/// nothing below what the chat carried into its very first turn counts as growth.
pub(crate) fn first_context(db: &Database, chat_id: &str) -> Option<u64> {
    let row: (i64, i64, i64) = db
        .snapshot(|tx| {
            tx.query_row(
                "SELECT COALESCE(json_extract(details, '$.usage.inputTokens'), 0),
                        COALESCE(json_extract(details, '$.usage.cacheReadTokens'), 0),
                        COALESCE(json_extract(details, '$.usage.cacheWriteTokens'), 0)
                 FROM messages
                 WHERE chat_id = ?1 AND role = 'assistant' AND active = 1
                   AND json_extract(details, '$.usage') IS NOT NULL
                 ORDER BY timestamp ASC, id ASC LIMIT 1",
                [chat_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
        })
        .ok()
        .flatten()?;
    let n = |v: i64| u64::try_from(v).unwrap_or(0);
    Some(n(row.0) + n(row.1) + n(row.2))
}

/// The last assistant answer and the newest non-error one, for a carry-over note or a pointer:
/// role rows only, the four most recent exchanges (eight rows), oldest first. `(who, said)` pairs
/// with `who` in {"They", "Helm"}.
pub(crate) fn last_exchanges(db: &Database, chat_id: &str) -> Vec<(&'static str, String)> {
    db.snapshot(|tx| {
        let mut st = tx.prepare(
            "SELECT role, text FROM messages
             WHERE chat_id = ?1 AND active = 1 AND role IN ('user', 'assistant')
               AND trim(text) <> ''
             ORDER BY id DESC LIMIT 8",
        )?;
        let rows = st
            .query_map([chat_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok::<_, rusqlite::Error>(rows)
    })
    .unwrap_or_default()
    .into_iter()
    .rev()
    .map(|(role, text)| (if role == "user" { "They" } else { "Helm" }, text))
    .collect()
}

/// The active Telegram chat, as Settings shows it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramChatView {
    pub id: String,
    pub title: String,
    pub started_at: i64,
    /// Tokens used since the chat was tagged (what the token limit counts).
    pub tokens_used: u64,
}

/// Settings → Hub's Telegram section: the chat new messages go to, and the limits.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramView {
    /// `None` when no chat holds the tag (or it has expired): the next message starts one.
    pub chat: Option<TelegramChatView>,
    pub max_age_hours: i64,
    pub max_tokens: u64,
    /// Telegram alerts while the user is away ([`crate::notify`]).
    pub away_alerts: bool,
    /// Approval prompts answered with Telegram buttons ([`crate::approve`]).
    pub approvals: bool,
    /// Waiting prompts answered from the hub's Remote page ([`crate::remote`]).
    pub remote_answers: bool,
    /// What chats and Helm send this person goes through their Telegram chat first, which decides
    /// for each item whether it reaches the phone now, waits for the digest or is dropped. Off:
    /// straight to the phone.
    pub gate: bool,
    /// Only what a person asked for reaches this phone, and no away alerts.
    pub asked_only: bool,
    /// Items the Telegram chat holds are gathered into a daily digest at `digest_at`.
    pub digest: bool,
    /// The local time of the daily digest, `HH:MM`.
    pub digest_at: String,
    /// From `quiet_from` to `quiet_until` (local, `HH:MM`) only what was asked for or is urgent
    /// reaches the phone; the rest comes in one message when they end.
    pub quiet: bool,
    pub quiet_from: String,
    pub quiet_until: String,
    /// The model a new Telegram chat opens with; `None`: the same as any other new chat.
    pub model: Option<String>,
    /// The effort a new Telegram chat opens with; `None`: the same as any other new chat.
    pub effort: Option<String>,
    /// Whether this PC takes this person's Telegram, as chosen: always (`true`), never (`false`),
    /// or `None` while nobody has chosen, so saving the view back never makes the choice.
    pub take_telegram: Option<bool>,
    /// The board new Telegram chats are shown on; empty: the one chosen for spoken chats.
    pub board_id: String,
    /// Whether this is the home profile, whose default is to take it always. Every other one
    /// takes it by default only while none of the person's own PCs is on.
    pub home_profile: bool,
}

pub fn telegram_view(
    db: &Database,
    profile_dir: &std::path::Path,
    profile_id: &str,
    now: i64,
) -> TelegramView {
    let paths = crate::people::telegram_paths(profile_dir, profile_id);
    let file = telegram::load_file(&paths.policy);
    let policy = file.check().unwrap_or_default();
    let chat = telegram::load_tag(&paths.tag).and_then(|tag| {
        let facts = chat_facts(db, &tag.chat_id);
        if telegram::expired(&tag, facts, &policy, now).is_some() {
            return None;
        }
        let title: Option<String> = db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT title FROM chats WHERE id = ?1",
                    [&tag.chat_id],
                    |r| r.get(0),
                )
                .optional()
            })
            .ok()
            .flatten()
            .flatten();
        Some(TelegramChatView {
            title: title.unwrap_or_else(|| "Telegram".into()),
            started_at: tag.started_at,
            tokens_used: facts
                .map(|f| f.tokens.saturating_sub(tag.tokens_at_start))
                .unwrap_or(0),
            id: tag.chat_id,
        })
    });
    let (model, effort) = file.new_chat();
    let is_home = db
        .snapshot(|tx| helm_profiles::store::home(tx))
        .ok()
        .flatten()
        .is_some_and(|h| h.id == profile_id);
    TelegramView {
        chat,
        max_age_hours: file.max_age_hours,
        max_tokens: file.max_tokens,
        away_alerts: file.away_alerts,
        approvals: file.approvals,
        remote_answers: file.remote_answers,
        gate: file.gate,
        asked_only: file.asked_only,
        digest: file.digest,
        digest_at: file.digest_at.clone(),
        quiet: file.quiet,
        quiet_from: file.quiet_from.clone(),
        quiet_until: file.quiet_until.clone(),
        model: model.map(str::to_owned),
        effort: effort.map(str::to_owned),
        take_telegram: file.take_telegram,
        board_id: file.board().unwrap_or_default().to_owned(),
        home_profile: is_home,
    }
}

impl RealPort<'_> {
    /// Whether a saved model can be used for a new chat now: a Claude model always, a local one
    /// when its server is set up and switched on and still lists it, and a pay-as-you-go one
    /// never: it is picked for a chat, and no chat opens on one by itself.
    fn model_usable(&self, model: &str) -> bool {
        if model.starts_with(helm_chats::local::PAID_PREFIX) {
            return false;
        }
        let Some((server, name)) = helm_chats::local::split(model) else {
            return !model.starts_with(helm_chats::local::PREFIX);
        };
        self.rt
            .local_models()
            .is_none_or(|l| l.available(server) && !l.missing(server, name))
    }

    /// What a chat opened without its saved model opens on, in words: the model this source's list
    /// picks when the user has listed some, else the app default.
    fn fallback_words(&self) -> &'static str {
        if self
            .rt
            .local_models()
            .is_some_and(|l| !l.source_list(self.source).is_empty())
        {
            "another from your list"
        } else {
            "the usual model"
        }
    }

    /// Keep the word for the chat and the phone that a saved setting was not used. The first
    /// reason stands: a model left out and then a refusal of the effort say one thing.
    fn say_ignored(&self, note: String) {
        self.ignored
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_or_insert(note);
    }
}

impl ChatPort for RealPort<'_> {
    fn facts(&self, chat_id: &str) -> Option<ChatFacts> {
        chat_facts(self.db, chat_id)
    }

    fn successor(&self, chat_id: &str) -> Option<String> {
        live_successor(self.db, chat_id)
    }

    fn create(&self, title: &str) -> Result<String, String> {
        std::fs::create_dir_all(self.folder)
            .map_err(|_| format!("The {} chats' folder could not be made.", self.label))?;
        // `chat_create` takes the source these chats start from, and with no model named opens on
        // the model the source's list picks (the first loaded on the graphics card, else the first
        // installed), else on the new-chat default. No board is named, so the chat goes to the
        // default board (no board has the Telegram folder as its own).
        let mut args = json!({ "cwd": self.folder, "source": self.source });
        // Name the profile the chat is for: `chat_create` then reads that profile's new-chat
        // defaults, not whichever profile happens to be active in the sidebar.
        if let Some(pid) = &self.profile_id {
            args["profileId"] = json!(pid);
        }
        // A saved local model whose server is set up but switched off, or that its server no
        // longer lists, would refuse every turn, leaving the phone with no reason: it is left
        // out, and the chat opens on the model the source's list picks or the app default (the
        // effort, if any, is kept).
        if let Some(b) = &self.board_id {
            args["boardId"] = json!(b);
        }
        let model = self.new_chat_model.as_deref().filter(|m| {
            let usable = self.model_usable(m);
            if !usable {
                log::warn!(
                    "relay: the saved {} model is not available on its local server; opening without it",
                    self.label
                );
                self.say_ignored(format!(
                    "The model picked for new {} chats isn't available, so this one opened on {}. You can change it in Settings > Hub.",
                    self.label,
                    self.fallback_words()
                ));
            }
            usable
        });
        // With no usable saved model, the source's pick is made here rather than by
        // `chat_create`: it may ask the local servers what they hold (a short read each), and a
        // chat is made under the app's maintenance lock, which no network read should hold up.
        let picked = match model {
            Some(_) => None,
            None => self
                .rt
                .local_models()
                .and_then(|l| l.source_pick(self.source, Who::Person)),
        };
        if let Some(m) = model.or(picked.as_ref().map(|(m, _)| m.as_str())) {
            args["model"] = json!(m);
        }
        // The saved effort wins; otherwise the picked entry's own.
        if let Some(e) = self
            .new_chat_effort
            .as_ref()
            .or(picked.as_ref().and_then(|(_, e)| e.as_ref()))
        {
            args["effort"] = json!(e);
        }
        let asked =
            self.new_chat_model.is_some() || self.new_chat_effort.is_some() || picked.is_some();
        let first = self
            .handle
            .block_on(self.ops.invoke("chat_create", args.clone()));
        // A board that refuses the chat must not leave the channel dark: try again with none.
        let first = match first {
            Err(e) if self.board_id.is_some() => {
                log::warn!(
                    "relay: the board chosen for new {} chats refused ({}); opening on the app's own board",
                    self.label,
                    e.message
                );
                if let Some(o) = args.as_object_mut() {
                    o.remove("boardId");
                }
                self.handle.block_on(self.ops.invoke("chat_create", args))
            }
            other => other,
        };
        let chat = match first {
            Ok(chat) => chat,
            Err(e) if !asked => return Err(e.message),
            Err(e) => {
                // A refused saved model or effort — the model's local server was removed from
                // this machine, say — must not leave the channel dark: open the chat without
                // them so it answers on the app default instead.
                log::warn!(
                    "relay: refused the saved {} chat settings ({}); opening on the app default",
                    self.label,
                    e.message
                );
                self.say_ignored(format!(
                    "The model or effort picked for new {} chats was refused ({}), so this one opened on {}. You can change it in Settings > Hub.",
                    self.label,
                    crate::telegram::cut_chars(&e.message, 160).0,
                    self.fallback_words()
                ));
                let mut plain = json!({ "cwd": self.folder, "source": self.source });
                if let Some(pid) = &self.profile_id {
                    plain["profileId"] = json!(pid);
                }
                self.handle
                    .block_on(self.ops.invoke("chat_create", plain))
                    .map_err(|e| e.message)?
            }
        };
        let id = chat["id"]
            .as_str()
            .ok_or("chat_create answered no id")?
            .to_owned();
        helm_chats::titles::rename(self.rt, &id, title).map_err(|e| e.message)?;
        // A person's own channel is their work even when Helm opens the chat to tell them something.
        self.db
            .write(|tx| helm_chats::starter::mark_person(tx, &id))
            .map_err(|e| e.to_string())?;
        // A channel chat belongs to the profile that runs the channel: the chat's owner decides
        // who may see it, who the away alerts route to, and which profile its next message lands
        // in. A refused assignment is not worth losing the chat over: it stays unassigned and
        // the next delivery finds it by its tag as usual.
        if let Some(pid) = &self.profile_id {
            if let Err(e) = self.handle.block_on(self.ops.invoke(
                "profiles_assign_chats",
                json!({ "chatIds": [&id], "profileId": pid }),
            )) {
                log::warn!(
                    "relay: the new {} chat could not be kept to its profile: {}",
                    self.label,
                    e.message
                );
            }
        }
        Ok(id)
    }
}

/// What a delivery did.
#[derive(Clone, Debug, PartialEq)]
pub enum Placed {
    /// Stored as a Telegram-origin submission. `ignored` says, for a chat this message just
    /// opened, that the saved model or effort could not be used (the chat has been told; the
    /// phone is told by the caller). `waiting` says why the message is saved but not handed to
    /// its chat yet (a picture being made, a hold on the graphics card); the phone is told that
    /// too, since the answer will be late.
    Sent {
        chat: String,
        baseline: i64,
        ignored: Option<String>,
        waiting: Option<String>,
    },
    /// Answered the chat's waiting question with `value`.
    Answered {
        chat: String,
        baseline: i64,
        value: String,
    },
    /// This hub id was already stored or already answered a question (a resend): nothing more
    /// to do.
    Already,
}

pub(crate) fn is_answerable(i: &helm_chats::types::Interaction) -> bool {
    i.attention == Some(InteractionAttention::Question)
        && matches!(
            i.method,
            InteractionMethod::Select | InteractionMethod::Input
        )
}

/// The question a chat is waiting on that Telegram may answer: a multiple-choice or free-text
/// question. Approvals, plans and trust prompts are never offered.
pub fn answerable(rt: &ChatRuntime, chat: &str) -> Option<helm_chats::types::Interaction> {
    rt.live_thread(chat)?
        .interactions
        .into_iter()
        .find(is_answerable)
}

/// The first waiting prompt a Telegram reply may not answer (an approval, a plan, a trust
/// prompt). With approving from Telegram on, the ones it asks with buttons are left to it.
fn blocking(
    rt: &ChatRuntime,
    chat: &str,
    approvals: bool,
) -> Option<helm_chats::types::Interaction> {
    rt.live_thread(chat)?.interactions.into_iter().find(|i| {
        i.attention.is_some() && !is_answerable(i) && !(approvals && crate::approve::askable(i))
    })
}

/// The fewest letters and digits a quote's start needs before it can name one message.
const QUOTE_MATCH_MIN: usize = 40;
/// How many of the newest replies are searched for a quoted one.
const QUOTE_SEARCH: i64 = 2_000;

/// The chat and row of the newest reply that holds `preview`, the start of a quoted message.
/// `None` for one too short to tell, or one no chat wrote as a reply.
fn quoted_from(db: &Database, preview: &str) -> Option<(String, i64)> {
    let want = telegram::bare_letters(preview);
    if want.chars().count() < QUOTE_MATCH_MIN {
        return None;
    }
    db.snapshot(|tx| {
        let mut st = tx.prepare(
            "SELECT chat_id, id, text FROM messages
             WHERE role = 'assistant' AND active = 1 ORDER BY id DESC LIMIT ?1",
        )?;
        let mut rows = st.query([QUOTE_SEARCH])?;
        while let Some(r) = rows.next()? {
            if telegram::bare_letters(&r.get::<_, String>(2)?).contains(&want) {
                return Ok(Some((r.get(0)?, r.get(1)?)));
            }
        }
        Ok::<_, rusqlite::Error>(None)
    })
    .ok()
    .flatten()
}

pub(crate) fn max_row(db: &Database, chat: &str) -> i64 {
    db.snapshot(|tx| {
        tx.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM messages WHERE chat_id = ?1",
            [chat],
            |r| r.get(0),
        )
    })
    .unwrap_or(0)
}

/// The profile's display name, so a chat started from the phone carries the person it belongs
/// to in its title. `None` when the row or table is not there: the chat is then named without
/// a name, which is no reason to lose the message.
pub(crate) fn profile_name(db: &Database, profile_id: &str) -> Option<String> {
    db.snapshot(|tx| {
        tx.query_row(
            "SELECT name FROM profiles WHERE id = ?1",
            [profile_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
    })
    .ok()
    .flatten()
}

/// Everything a delivery needs, cloned into the blocking pool. All of it is for one profile:
/// its channel files, its folder, and the hub person its frames carry (`""` when the profile
/// has no person yet).
#[derive(Clone)]
pub struct Ctx {
    pub rt: ChatRuntime,
    pub db: Arc<Database>,
    pub ops: Arc<dyn OpInvoker>,
    pub handle: tokio::runtime::Handle,
    /// The local profile this exchange belongs to.
    pub profile_id: String,
    /// The hub person of that profile, or `""` when it is not linked yet.
    pub person: String,
    pub tag_path: PathBuf,
    /// The folder new Telegram chats start in.
    pub folder: String,
    pub policy: TagPolicy,
    /// This profile's policy file, for a re-read while a mirror runs.
    pub policy_path: PathBuf,
    /// The model and effort saved for a new Telegram chat; `None` each: the new-chat default.
    pub new_chat_model: Option<String>,
    pub new_chat_effort: Option<String>,
    /// Hub ids that answered a question, so a resend does not answer twice (or turn into a
    /// prompt), and the file they are kept in.
    pub answered: Arc<Mutex<VecDeque<String>>>,
    pub answered_path: PathBuf,
    /// Alerts other chats sent the user since the last message ([`telegram::SentNote`]).
    pub sent_path: PathBuf,
    /// The board new Telegram chats are shown on ([`telegram::board_for`]); `None`: the app's own
    /// choice.
    pub board_id: Option<String>,
}

/// How far apart two repair chats for the same service may be. The hub resends its reports about
/// every ten minutes so a PC that waved one off can hear again; this gate keeps the chat work to
/// once an hour, and also covers a second PC, a reconnect and a restart.
pub(crate) const REPAIR_GAP_MS: i64 = 3_600_000;

/// The hub's name for a service, in the words a person would use.
fn service_words(service: &str) -> &str {
    match service {
        "stt" => "speech-to-text",
        other => other,
    }
}

/// How long a service's reports may be waved off as a network blip before the hub's path to it
/// is treated as an outage in its own right ([`wave_off`]). The hub re-sends every report about
/// every ten minutes, so a route that is really broken gets looked at within this window.
pub(crate) const WAVE_OFF_LIMIT_MS: i64 = 30 * 60_000;

/// Note one more report of `service` waved off as a blip, keeping the first time of the run
/// until the service reports itself back (`waved_off`, cleared by its recovery). Answers when the
/// run started and whether it now runs past [`WAVE_OFF_LIMIT_MS`] — at that age the next report
/// takes the ordinary outage path with words about the path itself.
pub(crate) fn wave_off(
    waved: &Mutex<HashMap<String, i64>>,
    service: &str,
    now: i64,
) -> (i64, bool) {
    let mut waved = waved.lock().unwrap_or_else(|p| p.into_inner());
    let first = *waved.entry(service.to_owned()).or_insert(now);
    (first, now - first >= WAVE_OFF_LIMIT_MS)
}

/// True when this outage opens a repair chat, recording the time so the next one inside the
/// hour does not ([`REPAIR_GAP_MS`]).
pub(crate) fn repair_due(last: &Mutex<HashMap<String, i64>>, service: &str, now: i64) -> bool {
    let mut last = last.lock().unwrap_or_else(|p| p.into_inner());
    if last.get(service).is_some_and(|t| now - t < REPAIR_GAP_MS) {
        false
    } else {
        last.insert(service.to_owned(), now);
        true
    }
}

/// The name every repair chat of one service carries. It is set as a manual title, so the
/// automatic titler never changes it — which is what lets [`repair_chats`] find them again after
/// a restart instead of only remembering them in memory.
fn repair_title(service: &str) -> String {
    format!("Fix the {} service", service_words(service))
}

/// How an outage reached the alert path: plainly, or after so many reports were waved off as a
/// network blip that the hub's own path to this PC looks broken in its own right.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum OutageKind {
    Plain,
    PathUnwell,
}

/// The task message one outage report gives its repair chat.
fn outage_text(o: &ServiceOutage, kind: OutageKind) -> String {
    let words = service_words(&o.service);
    if kind == OutageKind::PathUnwell {
        // The server itself answers here; what has not been reaching it for half an hour of
        // reports is the hub's path. The errand changes to that path, and the words say where to
        // look first.
        return format!(
            "The {words} service answers on this PC, but the hub has not reached it since {}: \
             check the address, firewall and what it listens on. Find out why the hub's path to \
             it fails while the service itself is fine, bring that path back, then say it is \
             back.",
            o.since
        );
    }
    let detail = o
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .unwrap_or("no reason was given");
    format!(
        "The {words} service has been unreachable since {} ({detail}). Find out why and bring \
         it back, then say it is back.",
        o.since
    )
}

/// How long the PC's own look at its loopback health address may take before it counts as no
/// answer. A server that is up answers this instantly; only a real problem takes longer.
pub(crate) const LOCAL_PROBE: Duration = Duration::from_secs(3);

/// What asking this machine directly says about a service the hub could not reach.
#[derive(Debug, PartialEq)]
pub(crate) enum LocalHealth {
    /// The service answers here, so only the hub's path to it was down.
    Healthy,
    /// Nothing healthy answered: refused, timed out, or an error of its own.
    Down(String),
}

/// Ask the health address on this machine itself (blocking): when the hub reports a service down
/// and names the port its probe used, this tells a path that dropped requests in bursts from a
/// server that is really not answering. An answer under 400 counts as healthy, and so does a 404
/// or 405 — those mean something is listening here but answers that route differently, which is
/// still not an outage of the service itself. The body is never read back or logged.
pub(crate) fn local_health(port: u16, timeout: Duration) -> LocalHealth {
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .build()
        .new_agent();
    let url = format!("http://127.0.0.1:{port}/health");
    match agent.get(&url).call() {
        Ok(res) => {
            let code = res.status().as_u16();
            if code < 400 || code == 404 || code == 405 {
                LocalHealth::Healthy
            } else {
                LocalHealth::Down(format!("status {code}"))
            }
        }
        Err(e) => LocalHealth::Down(e.to_string()),
    }
}

/// The open repair chats for one service that belong to this profile, newest first. They are
/// found in the database rather than remembered in memory: a restart used to lose track of them,
/// which is how a pile of them could grow. A chat the person archived or deleted simply drops out.
pub(crate) fn repair_chats(c: &Ctx, service: &str) -> Vec<String> {
    let title = repair_title(service);
    c.db.snapshot(|tx| {
        let mut st = tx.prepare(
            "SELECT id FROM chats
                 WHERE archived = 0 AND side_source_id IS NULL AND title = ?1
                 ORDER BY created_at DESC",
        )?;
        let found = st
            .query_map([title.as_str()], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(st);
        Ok::<_, rusqlite::Error>(
            found
                .into_iter()
                .filter(|id| {
                    helm_profiles::store::profile_of_chat(tx, id)
                        .ok()
                        .flatten()
                        .is_some_and(|p| p.id == c.profile_id)
                })
                .collect(),
        )
    })
    .unwrap_or_default()
}

/// Whether only Helm has ever touched this repair chat: every message in it is an App one, the
/// person never answered an approval inside it, they did not pin it, leave words in its composer
/// or rename it. Such a chat belongs to Helm and may be chained onto or put away; anything else
/// means it is the person's now and must be left alone. A read that fails counts as touched — a
/// chat whose state cannot be proved is never reused or archived. (`title`: the repair title it
/// must still carry; renaming it is the person's doing.) The check itself lives in the chats
/// crate, shared with every automation that starts one family of chats over and over.
pub(crate) fn repair_untouched(c: &Ctx, title: &str, chat: &str) -> bool {
    c.db.snapshot(|tx| helm_chats::rollover::untouched_by(tx, chat, "app", Some(title)))
        .unwrap_or(false)
}

/// Whether a fresh repair chat may chain onto this open one and archive it with the roll-over
/// links: untouched (see [`repair_untouched`]) and holding nothing a roll over would lose — no
/// running turn, no undelivered message, no card waiting on the person, no flag. A chat held only
/// because its window is open chains fine: the window follows to the successor, as in a roll over.
fn repair_chain_ready(c: &Ctx, title: &str, chat: &str) -> bool {
    c.db.snapshot(|tx| {
        Ok::<_, rusqlite::Error>(helm_chats::rollover::chain_ready(
            tx,
            chat,
            "app",
            Some(title),
        ))
    })
    .unwrap_or(false)
}

/// Whether this listed chat is still an open chat of its own: not archived and in no roll-over
/// stack yet. A failed read says no — a duplicate whose state cannot be proved is left alone.
fn repair_unchained_open(c: &Ctx, chat: &str) -> bool {
    c.db.snapshot(|tx| {
        tx.query_row(
            "SELECT archived = 0 AND prev_session_id IS NULL AND next_session_id IS NULL
                 FROM chats WHERE id = ?1",
            [chat],
            |r| r.get::<_, i64>(0),
        )
    })
    .unwrap_or(0)
        == 1
}

/// Open the chat that fixes a service the hub cannot reach (blocking): a chat of its own in the
/// profile's repair folder, named for the service, its first message the task. `Ok` is the new
/// chat's id.
pub(crate) fn open_repair_chat(
    c: &Ctx,
    o: &ServiceOutage,
    now: i64,
    kind: OutageKind,
) -> Result<String, String> {
    let folder = plain_path(&PathBuf::from(&c.folder).join("service-repair"));
    std::fs::create_dir_all(&folder)
        .map_err(|_| "The service chats' folder could not be made.".to_owned())?;
    // The profile named at creation decides whose new-chat defaults the repair chat gets.
    let chat = c
        .handle
        .block_on(c.ops.invoke(
            "chat_create",
            json!({ "cwd": folder, "profileId": c.profile_id }),
        ))
        .map_err(|e| e.message)?;
    let id = chat["id"]
        .as_str()
        .ok_or("chat_create answered no id")?
        .to_owned();
    // A name that did not take leaves the chat as it is: the task is still there to run, and
    // giving up here would leave a chat with no profile and no message.
    if let Err(e) = helm_chats::titles::rename(&c.rt, &id, &repair_title(&o.service)) {
        log::warn!("relay: the repair chat was not named: {}", e.message);
    }
    // The repair chat belongs to the profile whose hub line reported the outage. A refused
    // assignment keeps the chat; the task is still there to run.
    if let Err(e) = c.handle.block_on(c.ops.invoke(
        "profiles_assign_chats",
        json!({ "chatIds": [&id], "profileId": c.profile_id }),
    )) {
        log::warn!(
            "relay: the repair chat could not be kept to its profile: {}",
            e.message
        );
    }
    let text = outage_text(o, kind);
    let sid = telegram::submission_id(&format!("repair/{}/{}", o.service, now));
    match host_send(
        &c.rt,
        HostSend {
            chat_id: &id,
            submission_id: &sid,
            text: &text,
            origin: helm_chats::types::SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    ) {
        Ok(_) => Ok(id),
        Err(e) => {
            // The chat never got its task: take it back rather than leave it empty.
            let args = json!({ "chatId": &id });
            let _ = c
                .handle
                .block_on(c.ops.invoke("chat_archive", args.clone()));
            let _ = c.handle.block_on(c.ops.invoke("chat_delete", args));
            Err(e.message)
        }
    }
}

/// Bring one outage report to a repair chat (blocking). A fresh chat always carries the task.
/// When the newest open chat of the service is untouched and idle, it is not sent the task again:
/// the fresh chat chains onto it as its roll-over successor instead, so the old chat becomes its
/// history and only the fresh one stays open. A chat the service's errand is still busy in — a
/// turn running, or a job its worker still runs behind every query's back — keeps today's
/// behaviour: the report goes into it as a message, no new chat. And when the newest open
/// one belongs to the person, the fresh chat opens plainly next to it. Untouched older duplicates
/// are collapsed into one chain and put away either way (a touched or busy duplicate is left
/// alone). A touched or busy chat is never chained, reused or archived. `Ok` is the chat's id and
/// whether an existing one took the message.
pub(crate) fn alert_repair(
    c: &Ctx,
    o: &ServiceOutage,
    now: i64,
    kind: OutageKind,
) -> Result<(String, bool), String> {
    let title = repair_title(&o.service);
    let listed = repair_chats(c, &o.service);
    let latest_untouched = listed
        .first()
        .is_some_and(|id| repair_untouched(c, &title, id));
    // What makes the newest chat too busy to take a chain: not ready for a roll-over by every
    // query, or a job its live worker still runs, which no query can see. Either way the report
    // is restated inside it rather than chained over it.
    let head_busy = listed
        .first()
        .is_some_and(|id| !repair_chain_ready(c, &title, id) || c.rt.holds_live_work(id));
    let busy_reuse = latest_untouched && head_busy;
    let (id, reused) = if busy_reuse {
        // The same outage is already being worked there: restate the task inside it.
        let target = listed.first().cloned().unwrap();
        let text = outage_text(o, kind);
        let sid = telegram::submission_id(&format!("repair/{}/{}", o.service, now));
        host_send(
            &c.rt,
            HostSend {
                chat_id: &target,
                submission_id: &sid,
                text: &text,
                origin: helm_chats::types::SubmissionOrigin::App,
                page: None,
                kind: None,
                wait: None,
            },
        )
        .map_err(|e| e.message)?;
        tidy_old_repair_chats(c, &title, &listed, &target);
        (target, true)
    } else {
        let id = open_repair_chat(c, o, now, kind)?;
        if latest_untouched && !head_busy {
            // The fresh chat chains onto the untouched idle one, which archives with it. Older
            // duplicates of the family collapse among themselves under the tidy-up below: only
            // chats not in a stack yet take part, so an already-chained head is left as it is.
            if let Err(e) = helm_chats::rollover::chain_successor(
                &c.rt,
                listed.first().unwrap(),
                &id,
                "app",
                Some(&title),
            ) {
                log::warn!("relay: the repair chat was not chained onto its predecessor: {e}");
            }
        }
        tidy_old_repair_chats(c, &title, &listed, &id);
        (id, false)
    };
    Ok((id, reused))
}

/// Put away every listed repair chat of a service except `keep` when no fresh successor took them
/// over: untouched duplicates the pile left behind are first chained oldest to newest into one
/// stack — so the archive carries a single entry for them instead of one per duplicate — and the
/// newest of them then goes through the normal archive, where nothing at all may hold it open,
/// since no successor is there to take its window over. A chat the person used, or a busy one,
/// stays alone; a failed step is logged and tried again by the next report. (`listed`: newest
/// first, as [`repair_chats`] returns it.)
fn tidy_old_repair_chats(c: &Ctx, title: &str, listed: &[String], keep: &str) {
    let mut seq: Vec<String> = listed
        .iter()
        .rev()
        .filter(|id| {
            // A chat holding a live background job or subagent is not chain-ready either: the
            // queries below cannot see what only the live worker knows, so ask it directly. Such
            // a chat stays out of the stack and open.
            id.as_str() != keep
                && repair_unchained_open(c, id)
                && repair_chain_ready(c, title, id)
                && !c.rt.holds_live_work(id)
        })
        .cloned()
        .collect();
    if seq.is_empty() {
        return;
    }
    for w in seq.windows(2) {
        if let Err(e) =
            helm_chats::rollover::chain_successor(&c.rt, &w[0], &w[1], "app", Some(title))
        {
            log::warn!("relay: an old repair chat was not chained onto its successor: {e}");
        }
    }
    let last = seq.pop().unwrap_or_default();
    let holds = c.db.snapshot(|tx| {
        helm_chats::finished::keeps_open(
            tx,
            &last,
            crate::speaker_sink::window_open_chat(tx).as_deref(),
        )
    });
    // What the live worker still runs (a background job, a subagent) is invisible to `keeps_open`
    // and would die with the worker; hold those chats too.
    match holds {
        Ok(None) if !c.rt.holds_live_work(&last) => {
            if let Err(e) = c
                .handle
                .block_on(c.ops.invoke("chat_archive", json!({ "chatId": &last })))
            {
                log::warn!("relay: an old repair chat was not put away: {}", e.message);
            }
        }
        Ok(_) => {}
        Err(e) => log::warn!("relay: an old repair chat could not be checked: {e}"),
    }
}

/// What one `service_up` report ended up doing with its service's repair chat.
#[derive(Debug, PartialEq)]
pub(crate) enum StoodDown {
    /// No open repair chat for that service.
    Nothing,
    /// The person had written in it: they only get the word that the service is back.
    Told(String),
    /// Nobody touched it and nothing held it: a transcript line, then it was put away at once.
    Closed(String),
    /// Nobody touched it, but something still holds it: if work is in flight the chat got the
    /// word as a message; a chat merely in view (open window, waiting card, flag) was left
    /// unspoken to and only told in its transcript. Either way [`archive_when_quiet`] puts it
    /// away once nothing holds it — unless a newer message makes it somebody's errand first.
    CloseWhenQuiet(String),
}

/// Tell the newest open repair chat of a recovered service that its errand is over (blocking), so
/// the alert closes itself instead of leaving a chat chasing a dead alarm — or spend a Claude turn
/// doing it. A chat nobody ever wrote in belongs to Helm and is put away rather than woken: idle
/// and free, it gets one transcript line and goes at once; with work in flight, it gets the word
/// as an App message and goes when quiet; held for any other reason (its window open, a card
/// waiting) it is not woken at all — one transcript line, and the watcher puts it away when the
/// last hold lets go. A chat the person used only gets the message, as before. Untouched older
/// duplicates are tidied either way.
pub(crate) fn stand_down_repair_chat(c: &Ctx, b: &ServiceRecovered) -> Result<StoodDown, String> {
    let title = repair_title(&b.service);
    let listed = repair_chats(c, &b.service);
    let Some(chat) = listed.first().cloned() else {
        return Ok(StoodDown::Nothing);
    };
    let words = service_words(&b.service);
    let since = b.since.as_deref().unwrap_or("a while");
    let untouched = repair_untouched(c, &title, &chat);
    // What holds the chat open right now. A read that fails is treated as something holding it:
    // an unsure check must never archive a chat. Only the live worker knows what it still runs
    // itself (a background job, a subagent), so those are folded in here too — archiving would
    // close the worker and kill them; the quiet watcher looks again once they are done.
    let holds = c.db.snapshot(|tx| {
        helm_chats::finished::keeps_open(
            tx,
            &chat,
            crate::speaker_sink::window_open_chat(tx).as_deref(),
        )
    });
    let holds = match holds {
        Ok(None) if c.rt.holds_live_work(&chat) => Some("a job its worker still runs"),
        other => other.unwrap_or(Some("a check that did not finish")),
    };
    let outcome = match (untouched, holds) {
        (false, _) => tell_repair_chat(
            c,
            &b.service,
            &chat,
            &format!(
                "The {words} service answers the hub's health probe again (back at {}; it was \
                 unreachable since {}). If it checks out, say it is back and close this out.",
                b.back, since
            ),
        )
        .map(|_| StoodDown::Told(chat)),
        // Nothing holds it: archive first, and only say "put it away" once that actually worked.
        (true, None) => {
            if let Err(e) = c
                .handle
                .block_on(c.ops.invoke("chat_archive", json!({ "chatId": &chat })))
            {
                log::warn!(
                    "relay: the untouched repair chat {chat} was not put away: {}",
                    e.message
                );
            } else {
                c.rt.add_context_row(
                    &chat,
                    helm_chats::types::ContextKind::Notice,
                    &format!(
                        "The {words} service answers the hub's health probe again (back at {}; it \
                         was unreachable since {}). Nobody wrote in this chat, so Helm put it away.",
                        b.back, since
                    ),
                );
            }
            Ok(StoodDown::Closed(chat))
        }
        // Work in flight: the word goes in as a message — that turn is about to end anyway and
        // should stop working on a dead errand — and the chat goes once it is quiet.
        (true, Some(hold)) if helm_chats::finished::is_work_hold(hold) => tell_repair_chat(
            c,
            &b.service,
            &chat,
            &format!(
                "The {words} service answers the hub's health probe again (back at {}; it was \
                 unreachable since {}). Stop the repair, check it once and say in one line \
                 whether it is back. Helm puts this chat away when this turn ends.",
                b.back, since
            ),
        )
        .map(|_| StoodDown::CloseWhenQuiet(chat)),
        // Idle, but something keeps it in view — the person has it open, a card waits, a flag
        // stands: waking it with an App message would spend a Claude turn on nothing. Say so in
        // the transcript and let the quiet watcher put it away when the last hold lets go.
        (true, Some(_)) => {
            c.rt.add_context_row(
                &chat,
                helm_chats::types::ContextKind::Notice,
                &format!(
                    "The {words} service answers the hub's health probe again (back at {}; it \
                     was unreachable since {}). Nobody wrote in this chat; Helm will put it away \
                     when nothing holds it open.",
                    b.back, since
                ),
            );
            Ok(StoodDown::CloseWhenQuiet(chat))
        }
    }?;
    // `chat` moved into the outcome; the newest listed chat is the one to keep either way.
    let keep = listed.first().map(String::as_str).unwrap_or("");
    tidy_old_repair_chats(c, &title, &listed, keep);
    Ok(outcome)
}

/// Put one App message into a repair chat (blocking).
fn tell_repair_chat(c: &Ctx, service: &str, chat: &str, text: &str) -> Result<(), String> {
    let sid = telegram::submission_id(&format!(
        "repair-up/{}/{c}",
        service,
        c = helm_core::now_ms()
    ));
    host_send(
        &c.rt,
        HostSend {
            chat_id: chat,
            submission_id: &sid,
            text,
            origin: helm_chats::types::SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .map(|_| ())
    .map_err(|e| e.message)
}

/// How often [`archive_when_quiet`] looks at a working repair chat, and how long it tries before
/// giving up on this recovery.
pub(crate) const REPAIR_QUIET_POLL: Duration = Duration::from_secs(5);
pub(crate) const REPAIR_QUIET_MAX: Duration = Duration::from_secs(15 * 60);

/// What one look at a waiting repair chat found.
enum Quiet {
    Archived,
    Touched,
    /// A message newer than the stand-down arrived: the chat is carrying a fresh outage now.
    Relit,
    /// The chat is gone from this recovery's reach already — archived, or chained under a fresh
    /// one that took its place. Nothing to put away and nothing to say into it.
    Gone,
    Busy,
    Failed,
}

/// Put a waiting repair chat away once nothing holds it — as long as nobody wrote in it while we
/// waited (every poll re-checks that first: a chat the person took over mid-wait is left alone for
/// good) and as long as no newer message arrived since the stand-down (`stood_down_at`, the wall
/// clock when that was sent): if the same chat has picked up a fresh outage while we waited, it is
/// working on that now and this recovery's watcher must not put it away; if it has been archived
/// or chained under a fresh chat while we waited, the watcher stops just as silently — that
/// transcript belongs to the new chain now, not to us. A background job the worker itself still
/// runs counts as a hold: only the live actor knows about it. Each look adds nothing; when
/// nothing holds the chat any more it is archived and only then gets its transcript line. Past
/// `limit` the chat is left as it is, and the next report tidies it. Each look takes `serial` —
/// the same lock the outage reports and recoveries of a service are handled under — so a chain
/// made between two reads cannot get our "put away" line dropped into its middle; the lock goes
/// back before each wait.
pub(crate) async fn archive_when_quiet(
    c: Ctx,
    chat: String,
    title: String,
    stood_down_at: i64,
    every: Duration,
    limit: Duration,
    serial: Arc<tokio::sync::Mutex<()>>,
) {
    let began = std::time::Instant::now();
    loop {
        // One look must not interleave with a report or a stand-down for this service: it reads
        // several rows and then writes, and a chain made in between would end up with our
        // "put away" line in its middle. The lock goes back before the wait below.
        let _gate = serial.lock().await;
        let (c2, id, t) = (c.clone(), chat.clone(), title.clone());
        let looked = tokio::task::spawn_blocking(move || {
            // At the very top: if the chat was put away or chained under a fresh one while we
            // waited, its history is somebody else's now — say nothing and touch nothing, so no
            // "put away" line of ours lands in the middle of that new chain.
            let gone = c2.db.snapshot(|tx| {
                use rusqlite::OptionalExtension as _;
                tx.query_row(
                    "SELECT archived = 1 OR next_session_id IS NOT NULL FROM chats WHERE id = ?1",
                    [&id],
                    |r| r.get::<_, bool>(0),
                )
                .optional()
            });
            if matches!(gone, Ok(Some(true)) | Ok(None)) {
                return Quiet::Gone;
            }
            if !repair_untouched(&c2, &t, &id) {
                return Quiet::Touched;
            }
            // A message newer than the stand-down: a fresh outage reached this chat while we
            // waited. It belongs to that errand now; leave it alone and let its own end tidy it.
            let relit = c2.db.snapshot(|tx| {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM submissions WHERE chat_id = ?1 AND created_at > ?2)",
                    rusqlite::params![&id, stood_down_at],
                    |r| r.get::<_, bool>(0),
                )
            });
            if matches!(relit, Ok(true)) {
                return Quiet::Relit;
            }
            let holds = c2.db.snapshot(|tx| {
                helm_chats::finished::keeps_open(
                    tx,
                    &id,
                    crate::speaker_sink::window_open_chat(tx).as_deref(),
                )
            });
            if !matches!(holds, Ok(None)) || c2.rt.holds_live_work(&id) {
                // Still held — by what a query sees, or only by the live worker (a background
                // job it started, a subagent still running: archiving now would kill them); or
                // a check that failed, which is treated the same way. Look again.
                return Quiet::Busy;
            }
            match c2
                .handle
                .block_on(c2.ops.invoke("chat_archive", json!({ "chatId": &id })))
            {
                Ok(_) => {
                    c2.rt.add_context_row(
                        &id,
                        helm_chats::types::ContextKind::Notice,
                        "Helm put this chat away: the service is back and nobody wrote in it.",
                    );
                    Quiet::Archived
                }
                Err(e) => {
                    log::warn!(
                        "relay: the quiet repair chat {id} was not put away: {}",
                        e.message
                    );
                    Quiet::Failed
                }
            }
        })
        .await;
        match looked.unwrap_or(Quiet::Busy) {
            Quiet::Archived => return,
            Quiet::Touched => {
                log::info!("relay: someone wrote in the repair chat {chat}, so it stays open");
                return;
            }
            Quiet::Relit => {
                log::info!(
                    "relay: a newer message reached the repair chat {chat}; this recovery's \
                     watcher leaves it to that errand"
                );
                return;
            }
            Quiet::Gone => {
                log::info!(
                    "relay: the repair chat {chat} is archived or chained already; this \
                     recovery's watcher stops without touching it"
                );
                return;
            }
            Quiet::Failed => return,
            Quiet::Busy => {}
        }
        if began.elapsed() >= limit {
            log::info!(
                "relay: the repair chat {chat} was still working past the wait; left for the \
                 next report"
            );
            return;
        }
        drop(_gate); // never hold the service's serial through the wait
        tokio::time::sleep(every).await;
    }
}

/// The chats port a Telegram delivery uses, built from one delivery context. The tag's chat and
/// the gate's batch share it, so both open a fresh Telegram chat the same way.
fn telegram_port<'a>(c: &'a Ctx) -> RealPort<'a> {
    RealPort {
        db: &c.db,
        rt: &c.rt,
        ops: &*c.ops,
        handle: &c.handle,
        folder: &c.folder,
        label: "Telegram",
        source: ChatSource::Telegram,
        new_chat_model: c.new_chat_model.clone(),
        new_chat_effort: c.new_chat_effort.clone(),
        ignored: Mutex::new(None),
        profile_id: Some(c.profile_id.clone()),
        board_id: c.board_id.clone(),
    }
}

/// The chat that currently holds this profile's Telegram tag, opening a fresh one when there is
/// none or the tagged one has run out (blocking). `.1` says whether it was just created: a new
/// chat is told everything still waiting.
pub(crate) fn gate_chat(c: &Ctx, now: i64) -> Result<(String, bool), String> {
    let port = telegram_port(c);
    let who = profile_name(&c.db, &c.profile_id);
    telegram::active_chat(&c.tag_path, &port, &c.policy, who.as_deref(), now)
}

/// Put one message into its chat (blocking). `Err` leaves it unacknowledged at the hub.
pub fn place(c: &Ctx, msg: &TelegramMessage, now: i64) -> Result<Placed, String> {
    let sid = telegram::submission_id(&msg.id);
    // Already stored (a resend): its chat, whether a turn runs there now, and the row the turn
    // starts after (its user row, or the end of the chat while it is on its way).
    let stored: Option<(String, Option<String>, Option<i64>)> =
        c.db.snapshot(|tx| {
            tx.query_row(
                "SELECT s.chat_id, c.status,
                        (SELECT MAX(m.id) FROM messages m
                         WHERE m.chat_id = s.chat_id AND m.source_key = 'u:' || s.id)
                 FROM submissions s LEFT JOIN chats c ON c.id = s.chat_id WHERE s.id = ?1",
                [&sid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
        })
        .ok()
        .flatten();
    if let Some((chat, status, row)) = stored {
        // While its turn runs, watch it: after a restart between storing it and the hub's
        // acknowledgement, nothing else would tell the phone how that turn goes.
        let busy = status.is_some_and(|s| ChatStatus::parse(&s).is_busy());
        return Ok(if busy {
            let baseline = row.unwrap_or_else(|| max_row(&c.db, &chat));
            Placed::Sent {
                chat,
                baseline,
                ignored: None,
                waiting: None,
            }
        } else {
            Placed::Already
        });
    }
    if c.answered
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(&msg.id)
    {
        return Ok(Placed::Already);
    }
    // A login link is taken out before anything reads the message; its chat is named below.
    let mut msg = msg.clone();
    let held = c.rt.catch_links("", &mut msg.text);
    let msg = &msg;
    let port = telegram_port(c);
    let who = profile_name(&c.db, &c.profile_id);
    let (chat, created) =
        telegram::active_chat(&c.tag_path, &port, &c.policy, who.as_deref(), now)?;
    c.rt.assign_links(&held, &chat);
    // An ongoing Telegram chat that opened from the Telegram list follows it: a new message
    // re-picks, and the chat moves when the pick names another usable model, from its next turn.
    // A model the person saved for Telegram chats is theirs and is kept. A picture in progress
    // waits the move out (the message's own hand-over waits too, and the phone is told). A chat
    // just created already opened on the pick, so it is not re-picked here.
    if !created && c.new_chat_model.is_none() {
        if let Some(waiting) = helm_chats::local::re_pick(&c.rt, &chat, ChatSource::Telegram) {
            log::info!("relay: {waiting}");
        }
    }
    let ignored = port
        .ignored
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    let baseline = max_row(&c.db, &chat);
    if let (Some(said), Some(q)) = (as_answer(msg), answerable(&c.rt, &chat)) {
        let said = said.as_str();
        let value = match q.method {
            InteractionMethod::Select => {
                telegram::question_answer(q.options.as_deref().unwrap_or(&[]), said)
            }
            _ => said.trim().to_owned(),
        };
        c.handle
            .block_on(c.ops.invoke(
                "interaction_answer",
                json!({ "chatId": chat, "requestId": q.id, "value": value }),
            ))
            .map_err(|e| e.message)?;
        let mut a = c.answered.lock().unwrap_or_else(|p| p.into_inner());
        if telegram::remember_answered(&c.answered_path, &mut a, &msg.id).is_err() {
            // Answered all the same; only a resend after a restart could repeat it.
            log::warn!("relay: the answered Telegram message could not be recorded");
        }
        return Ok(Placed::Answered {
            chat,
            baseline,
            value,
        });
    }
    let mut sent = telegram::load_sent(&c.sent_path);
    sent.extend(crate::alerts::said_notes(&msg.alerts));
    // A long quote arrives cut: the link lets the chat read the rest where it was written.
    let source = telegram::cut_quote(&msg.text).and_then(|q| quoted_from(&c.db, q));
    let said = match &source {
        Some((from, row)) => telegram::with_source(&msg.text, from, *row),
        None => msg.text.clone(),
    };
    let mut text = telegram::delivered_text(&said, msg.age_minutes, &sent);
    // Whatever this person's Telegram chat has been holding for later is told to them with their
    // own message: one line each. The rows are closed only once the send below lands.
    let held: Vec<tg_ledger::Row> =
        c.db.snapshot(|tx| tg_ledger::rows(tx, &c.profile_id, &[tg_ledger::State::Held]))
            .unwrap_or_default();
    for r in &held {
        let from = if r.from_title.trim().is_empty() {
            "a Helm chat"
        } else {
            r.from_title.trim()
        };
        text.push_str(&format!("\nHeld for you: from {from}: {}", r.flat_text()));
    }
    // The chat opened without the model or effort saved for it: say so in the chat, where the
    // agent and the user can see it.
    if let Some(why) = &ignored {
        text.push_str(&format!("\n\n[Helm] {why}"));
    }
    // The pictures go in as the composer's do, checked by the same rules; other files are saved
    // where the agent can read them and attached by reference. One the chat will not take does not
    // hold the message back: the text goes without it, saying so.
    let (pictures, mut unreadable) = decode(&msg.images);
    let (files, mut unsaved) = decode(&msg.files);
    let mut with_pictures = !pictures.is_empty();
    let mut with_files = !files.is_empty();
    let started = std::time::Instant::now();
    loop {
        let mut shown = text.clone();
        if let Some(why) = unreadable.as_deref() {
            shown.push_str(&format!(
                "\n\n(A picture came with this message but could not be attached. {why})"
            ));
        }
        if let Some(why) = unsaved.as_deref() {
            shown.push_str(&format!(
                "\n\n(A file came with this message but could not be attached. {why})"
            ));
        }
        let attach: Vec<HostImage> = if with_pictures {
            pictures
                .iter()
                .map(|(name, mime, bytes)| HostImage { name, mime, bytes })
                .collect()
        } else {
            vec![]
        };
        let saved: Vec<HostFile> = if with_files {
            files
                .iter()
                .map(|(name, _, bytes)| HostFile { name, bytes })
                .collect()
        } else {
            vec![]
        };
        let r = host_send_with_attachments(
            &c.rt,
            HostSend {
                chat_id: &chat,
                submission_id: &sid,
                text: &shown,
                origin: TELEGRAM_ORIGIN,
                page: None,
                kind: None,
                wait: None,
            },
            &attach,
            &saved,
        );
        match r {
            Err(e) if e.code == IMAGE_REFUSED && with_pictures => {
                with_pictures = false;
                unreadable = Some(e.message);
            }
            Err(e) if e.code == FILE_REFUSED && with_files => {
                with_files = false;
                unsaved = Some(e.message);
            }
            Ok(handed) => {
                if !sent.is_empty() && telegram::clear_sent(&c.sent_path).is_err() {
                    log::warn!("relay: the notes of alerts sent could not be cleared");
                }
                // Told with this message, so nothing carries them again.
                if !held.is_empty()
                    && c.db
                        .write(|tx| {
                            for r in &held {
                                tg_ledger::decide(
                                    tx,
                                    &r.id,
                                    tg_ledger::State::Sent,
                                    None,
                                    Some("told with the person's next message"),
                                    None,
                                    now,
                                )?;
                            }
                            Ok::<_, rusqlite::Error>(())
                        })
                        .is_err()
                {
                    log::warn!("relay: items told with a Telegram message could not be closed");
                }
                return Ok(Placed::Sent {
                    chat,
                    baseline,
                    ignored,
                    waiting: handed.held_words,
                });
            }
            Err(e)
                if matches!(e.code.as_str(), "busy" | "capacity")
                    && started.elapsed() < BUSY_RETRY =>
            {
                std::thread::sleep(Duration::from_secs(1));
            }
            Err(e) => return Err(e.message),
        }
    }
}

/// A picture or file ready for the chat: its name, type and bytes.
type Decoded = (String, String, Vec<u8>);

/// The pictures or files of a message, and why one could not be read at all.
/// The transcript of a message that is only a voice note the hub could understand: its files are
/// recordings (no pictures), and its text is `[Voice note] <transcript>` with something heard.
/// `None` for anything else, a recording that was not transcribed included.
fn spoken_answer(msg: &crate::client::TelegramMessage) -> Option<String> {
    if !msg.images.is_empty()
        || msg.files.is_empty()
        || !msg.files.iter().all(|f| f.media_type.starts_with("audio/"))
    {
        return None;
    }
    let heard = msg.text.trim().strip_prefix("[Voice note]")?.trim();
    (!heard.is_empty() && !heard.starts_with('(')).then(|| heard.to_owned())
}

/// What a message says when it may answer a chat's question; `None` when it goes in as an ordinary
/// one. A picture or file never answers. A voice note does: the hub attaches the recording, but
/// what answers is its transcript. Somebody else's message, passed on, is not the person's answer.
fn as_answer(msg: &crate::client::TelegramMessage) -> Option<String> {
    if telegram::is_forwarded(&msg.text) {
        return None;
    }
    let bare = msg.images.is_empty() && msg.files.is_empty();
    spoken_answer(msg).or_else(|| bare.then(|| msg.text.clone()))
}

fn decode(images: &[crate::client::TelegramFile]) -> (Vec<Decoded>, Option<String>) {
    use base64::Engine as _;
    let mut out = vec![];
    let mut why = None;
    for i in images {
        match base64::engine::general_purpose::STANDARD.decode(i.data.as_bytes()) {
            Ok(bytes) => out.push((i.name.clone(), i.media_type.clone(), bytes)),
            Err(_) => why = Some("It arrived damaged.".to_owned()),
        }
    }
    (out, why)
}

/// The chat as the mirror sees it (blocking).
pub fn snapshot(
    rt: &ChatRuntime,
    db: &Database,
    chat: &str,
    baseline: i64,
    approvals: bool,
) -> Snap {
    let row = db
        .snapshot(|tx| {
            // The chat's status, and what the mirror needs to word a stop: its error and whether
            // Helm will try again by itself.
            let chat_row: Option<(String, Option<String>, bool)> = tx
                .query_row(
                    &format!(
                        "SELECT c.status, c.error, {} FROM chats c WHERE c.id = ?1",
                        helm_chats::recovery::RETRY_PENDING_SQL
                    ),
                    [chat],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let stopped = chat_row
                .as_ref()
                .and_then(|(status, error, retrying)| Stop::of(status, error.as_deref(), *retrying));
            let status = chat_row.map(|r| r.0);
            let busy = status.as_deref().is_some_and(|s| {
                matches!(
                    ChatStatus::parse(s),
                    ChatStatus::Starting | ChatStatus::Running | ChatStatus::Stopping
                )
            });
            let working = status.as_deref().is_some_and(|s| {
                matches!(
                    ChatStatus::parse(s),
                    ChatStatus::Running | ChatStatus::Stopping
                )
            });
            // A reply still being checked, or sent back, is not the answer yet.
            let reply = helm_chats::finished::reply_elsewhere(
                tx,
                chat,
                baseline,
                working,
                helm_core::now_ms(),
            )?;
            let withheld: Option<String> = match reply.withheld {
                Some(id) => tx
                    .query_row("SELECT text FROM messages WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })
                    .optional()?,
                None => None,
            };
            // The few words stored with the call when it has them, otherwise the bare name.
            let mut st = tx.prepare(
                "SELECT CASE WHEN json_valid(details) THEN \
                 COALESCE(NULLIF(json_extract(details, '$.toolSummary'), ''), tool_name) \
                 ELSE tool_name END \
                 FROM messages WHERE chat_id = ?1 AND id > ?2 \
                 AND tool_name IS NOT NULL ORDER BY id DESC LIMIT 3",
            )?;
            let mut recent: Vec<String> = st
                .query_map(rusqlite::params![chat, baseline], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            recent.reverse();
            // A failed request is never the answer: error rows are left out.
            let final_text: Option<String> = tx
                .query_row(
                    "SELECT text FROM messages WHERE chat_id = ?1 AND id > ?2 AND role = 'assistant'
                     AND active = 1 AND text != '' AND status != 'error' ORDER BY id DESC LIMIT 1",
                    rusqlite::params![chat, reply.after],
                    |r| r.get(0),
                )
                .optional()?;
            // The last row that ended a turn: its stop reason says the exchange's answer is
            // complete. While the chat is busy it counts only once something came after it (a
            // queued message opens the next turn before an idle sample can come): until then the
            // turn is still ending, and its end has yet to be checked.
            let turn_done: Option<(i64, String)> = tx
                .query_row(
                    "SELECT id, text FROM messages m WHERE chat_id = ?1 AND id > ?2 AND role = 'assistant'
                     AND active = 1 AND text != '' AND status != 'error' AND json_valid(details)
                     AND json_extract(details, '$.stopReason') = 'end_turn'
                     AND (NOT ?3 OR EXISTS(SELECT 1 FROM messages n WHERE n.chat_id = m.chat_id
                            AND n.id > m.id AND n.role IN ('user', 'assistant', 'toolResult')))
                     ORDER BY id DESC LIMIT 1",
                    rusqlite::params![chat, reply.after, busy && !reply.released],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let max_id: i64 = tx.query_row(
                "SELECT COALESCE(MAX(id), 0) FROM messages WHERE chat_id = ?1",
                [chat],
                |r| r.get(0),
            )?;
            let held: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM submissions WHERE chat_id = ?1 AND state = 'saved')",
                [chat],
                |r| r.get(0),
            )?;
            let (final_text, turn_done) = if reply.waits {
                (None, None)
            } else {
                (final_text, turn_done)
            };
            Ok::<_, rusqlite::Error>((
                busy || reply.waits,
                recent,
                final_text,
                turn_done,
                max_id,
                stopped,
                held,
                withheld,
            ))
        })
        .unwrap_or_default();
    let (busy, recent, final_text, turn_done, max_id, stopped, held, withheld) = row;
    let live = rt.live_thread(chat);
    // The same few words the dock shows, so the phone and the app describe a call alike.
    let running = live
        .as_ref()
        .map(|t| {
            t.live_tools
                .iter()
                .map(|l| {
                    l.summary
                        .clone()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| l.name.clone())
                })
                .collect()
        })
        .unwrap_or_default();
    let question = answerable(rt, chat).map(|q| {
        let text = match q.method {
            InteractionMethod::Select => telegram::render_question(
                q.title.as_deref(),
                q.message.as_deref(),
                q.options.as_deref().unwrap_or(&[]),
            ),
            _ => telegram::render_question(q.title.as_deref(), q.message.as_deref(), &[]),
        };
        (q.id, text)
    });
    let blocked = blocking(rt, chat, approvals).map(|b| {
        (
            b.id,
            telegram::render_blocked(b.title.as_deref(), b.message.as_deref()),
        )
    });
    Snap {
        busy,
        running,
        recent,
        question,
        blocked,
        final_text,
        turn_done,
        max_id,
        stopped,
        held,
        withheld,
    }
}

/// How long a final answer may go on being refused by the line before the chat is asked to send
/// it again. The mirror offers the answer every half second, so a line that is back within this
/// delivers it itself, and asking sooner would give the phone the answer twice.
pub const UNDELIVERED_GRACE_MS: i64 = 90_000;

/// Decides when the chat is told that its answer did not reach the phone: once, and only after
/// the line has refused the answer for [`UNDELIVERED_GRACE_MS`] without a break.
#[derive(Debug, Default)]
pub struct Undelivered {
    /// When the current run of refusals began.
    since: Option<i64>,
    told: bool,
}

impl Undelivered {
    /// One offer of an answer to the line: `ok` says it was taken. True when the chat is to be
    /// told now.
    pub fn offered(&mut self, ok: bool, now: i64) -> bool {
        if ok {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if self.told || now - since < UNDELIVERED_GRACE_MS {
            return false;
        }
        self.told = true;
        true
    }
}

/// Watch a chat until its Telegram turn has ended.
pub async fn mirror(
    rt: ChatRuntime,
    db: Arc<Database>,
    up: Arc<dyn Upstream>,
    person: String,
    chat: String,
    baseline: i64,
    policy: PathBuf,
) {
    let mut m = Mirror::new(baseline, helm_core::now_ms());
    // When the chat is told its answer could not reach the phone: once per exchange (the message
    // has a fixed id, so it is stored once however often failures come after it), and only when
    // the line stays down, see [`Undelivered`].
    let mut late = Undelivered::default();
    while !m.done {
        tokio::time::sleep(POLL).await;
        let (rt2, db2, chat2, base) = (rt.clone(), db.clone(), chat.clone(), m.baseline);
        let policy = policy.clone();
        let Ok(s) = tokio::task::spawn_blocking(move || {
            let approvals = telegram::load_approvals(&policy);
            snapshot(&rt2, &db2, &chat2, base, approvals)
        })
        .await
        else {
            return;
        };
        for out in m.step(&s, helm_core::now_ms()) {
            match out {
                Up::Status(t) => up.status(&person, &t),
                Up::Final(t) => {
                    let ok = up.final_answer(&person, &t);
                    m.ack(&t, ok);
                    if !late.offered(ok, helm_core::now_ms()) {
                        continue;
                    }
                    // The line has stayed down, so the user cannot see an answer it would not
                    // take. Say so inside the chat, where the agent can act on it: it can send the
                    // answer again, and until it does the user simply has no reply.
                    let note = "[Helm] Your last reply did not reach the user's phone: the Telegram line was down. Only the final message of each turn reaches them. While the user has not answered, send your reply again as your final message.";
                    let sid = telegram::submission_id(&format!("undelivered/{chat}/{baseline}"));
                    let _ = host_send(
                        &rt,
                        HostSend {
                            chat_id: &chat,
                            submission_id: &sid,
                            text: note,
                            origin: helm_chats::types::SubmissionOrigin::App,
                            page: None,
                            kind: None,
                            wait: None,
                        },
                    );
                }
            }
        }
    }
}

/// Why a request could not be answered.
#[derive(Debug, PartialEq)]
pub(crate) enum AnswerError {
    /// It no longer waits (answered in Helm, withdrawn, or not the kind that may be answered).
    Gone,
    /// Helm refused the answer.
    Failed(String),
}

/// Answer a request that still waits, the way the card in Helm does, and leave a line in the chat
/// saying where the answer came from. `accepts` says which waiting requests this way may answer;
/// one that is gone, or not of that kind, answers nothing. Telegram's buttons and the Remote page
/// both answer through here.
pub(crate) async fn answer_request(
    c: &Ctx,
    chat_id: &str,
    request_id: &str,
    args: serde_json::Value,
    accepts: fn(&helm_chats::types::Interaction) -> bool,
    row: (helm_chats::types::ContextKind, String),
) -> Result<(), AnswerError> {
    let still = c.rt.live_thread(chat_id).is_some_and(|t| {
        t.interactions
            .iter()
            .any(|i| i.id == request_id && accepts(i))
    });
    if !still {
        return Err(AnswerError::Gone);
    }
    c.ops
        .invoke("interaction_answer", args)
        .await
        .map_err(|e| AnswerError::Failed(e.message))?;
    c.rt.add_context_row(chat_id, row.0, &row.1);
    Ok(())
}

/// The app's Telegram sink. The executor's wiring gives it the chat runtime and database; the
/// op dispatcher ([`ChatSink::attach_ops`]) and the line ([`ChatSink::attach_line`]) arrive at
/// start.
pub struct ChatSink {
    exec: Arc<AppExecutor>,
    ops: OnceLock<Arc<dyn OpInvoker>>,
    up: OnceLock<Arc<dyn Upstream>>,
    profile_dir: PathBuf,
    serial: tokio::sync::Mutex<()>,
    /// Hub ids that answered a question, per profile id, so a resend does not answer twice
    /// (or turn into a prompt). Built from each profile's file on the first message for it.
    answered: Mutex<std::collections::HashMap<String, Arc<Mutex<VecDeque<String>>>>>,
    /// The mirror task watching each chat, by chat id.
    watching: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    /// Approvals asked on Telegram and not yet answered ([`crate::approve`]).
    pub asks: crate::approve::Asks,
    /// When each profile's person last reached Helm over Telegram (message, tap or stop), for
    /// the ask routing decision ([`crate::approve::on_telegram`]). In memory only.
    pub seen: crate::approve::Seen,
    /// When each hub service's last repair chat was opened, so a standing outage gets one an hour.
    repair: Mutex<HashMap<String, i64>>,
    /// When reports of each hub service first started being waved off as a network blip — the
    /// hub could not reach it but it answers on this PC. A path that stays broken forever would
    /// be waved off for ever otherwise; past [`WAVE_OFF_LIMIT_MS`] the reports are treated as an
    /// outage of their own. Cleared when the service reports itself back.
    waved_off: Mutex<HashMap<String, i64>>,
    /// Keeps one service's report handling in order: the local health look, the hourly gate and
    /// the search for that service's repair chat must not interleave with its recovery (which
    /// clears the gate and stands chats down), nor with the quiet watcher's looks (which put a
    /// stood-down chat away). Shared as an `Arc` so the watcher holds the same lock.
    repair_serial: Arc<tokio::sync::Mutex<()>>,
    /// Each Telegram group's held context and recent turns ([`crate::tg_groups`]).
    groups: crate::tg_groups::Inbox,
}

/// A path the worker can be started in: without Windows' verbatim prefix.
pub(crate) fn plain_path(p: &std::path::Path) -> String {
    let s = p.to_string_lossy().into_owned();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_owned(),
        _ => s,
    }
}

impl ChatSink {
    pub fn new(exec: Arc<AppExecutor>, profile_dir: PathBuf) -> Self {
        ChatSink {
            exec,
            ops: OnceLock::new(),
            up: OnceLock::new(),
            profile_dir,
            serial: tokio::sync::Mutex::new(()),
            answered: Mutex::new(HashMap::new()),
            asks: crate::approve::Asks::default(),
            seen: crate::approve::Seen::default(),
            watching: Mutex::new(HashMap::new()),
            repair: Mutex::new(HashMap::new()),
            waved_off: Mutex::new(HashMap::new()),
            repair_serial: Arc::new(tokio::sync::Mutex::new(())),
            groups: crate::tg_groups::Inbox::default(),
        }
    }

    pub fn attach_ops(&self, ops: Arc<dyn OpInvoker>) {
        let _ = self.ops.set(ops);
    }

    pub fn attach_line(&self, up: Arc<dyn Upstream>) {
        let _ = self.up.set(up);
    }

    /// Whether a phone conversation in `chat` is still open: its mirror task has not ended. The
    /// gate waits for one to close before handing its batch over, so nothing lands in the middle
    /// of an exchange the person started on the phone.
    pub(crate) fn exchange_open(&self, chat: &str) -> bool {
        self.watching
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(chat)
            .is_some_and(|h| !h.is_finished())
    }

    /// The delivery context for the profile that runs the channel of hub person `person`
    /// (`None`: an older hub's frame, the home profile).
    pub(crate) fn ctx(&self, person: Option<&str>) -> Result<Ctx, String> {
        let w = self
            .exec
            .wiring()
            .ok_or("Helm is still starting; the message will be delivered when Helm is ready.")?;
        let ops =
            self.ops.get().cloned().ok_or(
                "Helm is still starting; the message will be delivered when Helm is ready.",
            )?;
        let rt = w
            .services
            .get::<ChatRuntime>()
            .ok_or("Helm's chats are not available.")?;
        let db = w
            .services
            .get::<Database>()
            .ok_or("Helm's database is not available.")?;
        crate::people::migrate(&self.profile_dir, &db);
        let profile = crate::people::profile_for(&db, person)?;
        let paths = crate::people::telegram_paths(&self.profile_dir, &profile.id);
        // Read once per delivery, so a change in Settings applies to the next message.
        let file = telegram::load_file(&paths.policy);
        let (model, effort) = file.new_chat();
        let answered = self
            .answered
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(profile.id.clone())
            .or_insert_with(|| Arc::new(Mutex::new(telegram::load_answered(&paths.answered))))
            .clone();
        Ok(Ctx {
            rt: (*rt).clone(),
            db,
            ops,
            handle: tokio::runtime::Handle::current(),
            person: profile.hub_person_id.unwrap_or_default(),
            profile_id: profile.id.clone(),
            tag_path: paths.tag,
            folder: plain_path(&paths.folder),
            policy: file.check().unwrap_or_default(),
            policy_path: paths.policy,
            new_chat_model: model.map(str::to_owned),
            new_chat_effort: effort.map(str::to_owned),
            answered,
            answered_path: paths.answered,
            sent_path: paths.sent,
            board_id: telegram::board_for(&self.profile_dir, &profile.id, &file),
        })
    }

    /// A tap on a staged settings change: the same one decision the card in Helm makes, so the
    /// first answer wins. The chat must still belong to the profile that was asked; whatever the
    /// outcome the tap is spent and the person is told what happened.
    async fn answer_consent(
        &self,
        c: &Ctx,
        ask: &crate::approve::Ask,
        index: usize,
        up: &Arc<dyn Upstream>,
    ) {
        let label = ask.options[index].clone();
        let unused = |why: &str| format!("Your \"{label}\" was not used: {why}");
        let Some(w) = self.exec.wiring() else {
            up.notify(&c.person, &unused("Helm is still starting."));
            return;
        };
        let (services, events) = (w.services.clone(), w.events.clone());
        let (db, chat, profile) = (c.db.clone(), ask.chat_id.clone(), c.profile_id.clone());
        let owned = tokio::task::spawn_blocking(move || {
            db.snapshot(|tx| helm_profiles::store::profile_of_chat(tx, &chat))
                .ok()
                .flatten()
                .is_some_and(|p| p.id == profile)
        })
        .await
        .unwrap_or(false);
        if !owned {
            up.notify(&c.person, &unused("that chat is not yours."));
            return;
        }
        let ask2 = ask.clone();
        let done = tokio::task::spawn_blocking(move || {
            let d = crate::approve::decide_consent(&services, &events, &ask2, index)?;
            let allowed = d.request.state != helm_consent::RequestState::Denied;
            if let Some(applying) = d.applying {
                let _ = applying.join();
            }
            let kinds = services.get::<helm_consent::AllowKinds>();
            let db = services.need::<Database>()?;
            let outcome = kinds
                .and_then(|k| {
                    helm_consent::store::get(&db, &k, &d.request.id)
                        .ok()
                        .flatten()
                })
                .and_then(|r| r.outcome);
            Ok::<_, helm_ipc::ApiError>((allowed, outcome))
        })
        .await;
        match done {
            Ok(Ok((allowed, outcome))) => {
                c.rt.add_context_row(
                    &ask.chat_id,
                    helm_chats::types::ContextKind::Telegram,
                    &format!("Answered from Telegram: {label}"),
                );
                let said = match (allowed, outcome) {
                    (true, Some(o)) => format!("Approved. {o}"),
                    (true, None) => "Approved.".to_owned(),
                    (false, _) => "Denied: nothing changed.".to_owned(),
                };
                up.notify(&c.person, &said);
            }
            Ok(Err(e)) if e.code == "conflict" => {
                // Somebody answered first: say where, from the shared record.
                let (db, id) = (c.db.clone(), ask.request_id.clone());
                let services = self.exec.wiring().map(|w| w.services.clone());
                let note = tokio::task::spawn_blocking(move || {
                    let kinds = services?.get::<helm_consent::AllowKinds>()?;
                    let r = helm_consent::store::get(&db, &kinds, &id).ok().flatten();
                    Some(crate::approve::settled_note(
                        r.as_ref(),
                        helm_core::now_ms(),
                    ))
                })
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| "It was answered already.".into());
                up.notify(&c.person, &unused(&note));
            }
            Ok(Err(e)) => up.notify(
                &c.person,
                &unused(&format!("Helm could not answer it ({}).", e.message)),
            ),
            Err(_) => up.notify(&c.person, &unused("Helm could not answer it.")),
        }
    }

    /// Answer a `/mode` command between the phone and Helm: it reads and changes the working
    /// mode through the same ops the window's chip uses, and reaches no chat.
    async fn answer_mode(&self, c: &Ctx, up: &Arc<dyn Upstream>, cmd: ModeCommand) {
        up.notify(&c.person, &run_mode_command(c.ops.as_ref(), cmd).await);
    }

    /// Watch `chat` for its profile unless it is already being watched. One task per chat; a
    /// new exchange in a watched chat reuses the task, a chat whose task ended gets a new one.
    fn watch(&self, c: &Ctx, chat: &str, baseline: i64) {
        let Some(up) = self.up.get().cloned() else {
            return;
        };
        let mut w = self.watching.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(h) = w.get(chat) {
            if !h.is_finished() {
                return;
            }
        }
        w.retain(|_, h| !h.is_finished());
        let task = c.handle.spawn(mirror(
            c.rt.clone(),
            c.db.clone(),
            up,
            c.person.clone(),
            chat.to_owned(),
            baseline,
            c.policy_path.clone(),
        ));
        w.insert(chat.to_owned(), task);
    }
}

/// What a `/mode` message is asking for. Only the two user words reach the op; anything else
/// after the command gets the usage line instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeCommand {
    /// Show the mode, the board overrides and the counts.
    Show,
    /// Set the app's mode to the op's word (`run` or `check_in`).
    Set(&'static str),
    /// Something the command does not understand.
    Usage,
}

/// The command behind a Telegram text: the first word exactly `/mode` (a bot handle after `@`
/// allowed, and the word itself read without minding case, as Telegram's own commands are).
/// `None` for anything else — `/modem`, `mode run` and ordinary sentences all stay messages.
pub fn mode_command(text: &str) -> Option<ModeCommand> {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut words = trimmed.split_whitespace();
    let head = words.next()?;
    // The word after the slash, before any `@handle`: exactly `mode`, in any case. This keeps
    // `/modem` and `/modeX` out.
    if !head[1..].split('@').next()?.eq_ignore_ascii_case("mode") {
        return None;
    }
    Some(match words.next() {
        None => ModeCommand::Show,
        Some(w) => match w.to_ascii_lowercase().as_str() {
            "run" | "complete" => ModeCommand::Set("run"),
            "check" | "checkin" | "check-in" | "check_in" | "ask" => ModeCommand::Set("check_in"),
            _ => ModeCommand::Usage,
        },
    })
}

/// A working-mode command said aloud: a whole utterance that asks for a mode and nothing else,
/// such as "switch to run to completion" or "check in mode". A transcript has no slash, so the
/// sentence has to name the mode and either a verb ("switch to") or the word "mode"; anything
/// longer or looser is an ordinary message for a chat.
pub fn spoken_mode_command(text: &str) -> Option<ModeCommand> {
    let lower = text.to_lowercase();
    let mut words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    // How people start and end a request. "Hey" takes the name after it along.
    if words.len() > 1 && words[0] == "hey" {
        words.drain(..2);
    }
    while matches!(
        words.first(),
        Some(&("okay" | "ok" | "please" | "helm" | "can" | "could" | "you"))
    ) {
        words.remove(0);
    }
    while matches!(words.last(), Some(&("please" | "thanks"))) {
        words.pop();
    }
    // The part that asks: a verb and its filler, or "working mode".
    let verb = matches!(
        words.first(),
        Some(&("switch" | "change" | "set" | "go" | "put"))
    );
    let mut at = usize::from(verb);
    let filler: &[&str] = if verb {
        &[
            "us", "me", "it", "helm", "back", "over", "the", "working", "mode", "to", "into", "on",
        ]
    } else {
        &["the", "working", "mode", "to"]
    };
    while words.get(at).is_some_and(|w| filler.contains(w)) {
        at += 1;
    }
    let asked = &words[..at];
    let mode_first = asked.contains(&"mode");
    let led = verb || mode_first;
    let to = asked.iter().any(|w| matches!(*w, "to" | "into"));
    let mut rest = &words[at..];
    let mode_last = rest.last() == Some(&"mode");
    if mode_last {
        rest = &rest[..rest.len() - 1];
    }
    match rest.join(" ").as_str() {
        "run to completion" | "run to complete" | "run until complete" | "run until completion"
            if led || mode_last =>
        {
            Some(ModeCommand::Set("run"))
        }
        "run" if mode_first || (verb && mode_last) => Some(ModeCommand::Set("run")),
        "check in with me" if led || mode_last => Some(ModeCommand::Set("check_in")),
        "check in" if mode_last || mode_first || (verb && to) => Some(ModeCommand::Set("check_in")),
        _ => None,
    }
}

/// Run a mode command through the ops the window's chip uses, and word the answer.
pub(crate) async fn run_mode_command(ops: &dyn OpInvoker, cmd: ModeCommand) -> String {
    let (op, args) = match cmd {
        ModeCommand::Show => ("workmode_get", json!({})),
        ModeCommand::Set(m) => ("workmode_set", json!({ "scope": "app", "mode": m })),
        ModeCommand::Usage => {
            return "Working mode: \"/mode\" shows it, \"/mode run\" and \"/mode check\" change it."
                .to_owned();
        }
    };
    match ops.invoke(op, args).await {
        Ok(view) => mode_answer(cmd, &view)
            .unwrap_or_else(|| "Helm answered the working mode in words it could not read.".into()),
        Err(e) => {
            let what = if op == "workmode_get" {
                "read"
            } else {
                "change"
            };
            format!("Helm could not {what} the working mode ({}).", e.message)
        }
    }
}

/// The user's words for one of the op's mode names.
fn mode_label(word: &str) -> Option<&'static str> {
    match word {
        "run" => Some("Run to completion"),
        "check_in" => Some("Check in with me"),
        _ => None,
    }
}

/// The phone's reply, from the view the ops answered with: the mode and counts for a show, the
/// new mode for a set. `None` when the view does not read as one (which never happens with the
/// real op).
fn mode_answer(cmd: ModeCommand, view: &serde_json::Value) -> Option<String> {
    let mode = mode_label(view.get("app")?.as_str()?)?;
    match cmd {
        ModeCommand::Show => {
            let boards = view
                .get("overrides")
                .and_then(Value::as_array)
                .map_or(0, |a| a.len());
            let counts = view.get("counts")?;
            let decided = counts.get("decided").and_then(Value::as_u64)?;
            let needs = counts.get("needsYou").and_then(Value::as_u64)?;
            Some(format!(
                "Working mode: {mode}.\nBoards with a mode of their own: {boards}.\n\
                 Decided for you: {decided} \u{b7} need you: {needs}"
            ))
        }
        // A board with a mode of its own keeps it, so say so rather than sound complete.
        ModeCommand::Set(_) => Some(
            match view
                .get("overrides")
                .and_then(Value::as_array)
                .map_or(0, |a| a.len())
            {
                0 => format!("Working mode is now {mode}."),
                1 => format!("Working mode is now {mode}. One board keeps its own mode."),
                n => format!("Working mode is now {mode}. {n} boards keep their own mode."),
            },
        ),
        // Usage is answered to the phone before any op runs, so it never comes here.
        ModeCommand::Usage => None,
    }
}

impl TelegramSink for ChatSink {
    fn deliver<'a>(&'a self, msg: TelegramMessage) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            // One at a time: two messages with no tag must not start two chats.
            let _turn = self.serial.lock().await;
            let c = self.ctx(msg.person.as_deref())?;
            // The person showed up over Telegram just now: the ask routing reads this clock
            // to decide whether an ask belongs on the phone or in Helm ([`crate::approve`]).
            self.seen.note(&c.profile_id, helm_core::now_ms());
            crate::tg_sent::replied(&c.db, &c.profile_id, helm_core::now_ms());
            // A working-mode command is answered between the phone and Helm: it opens no chat,
            // sets no tag and starts no watch. One with a picture or file attached is left as a
            // message, so nothing the person sent is silently dropped.
            if msg.images.is_empty() && msg.files.is_empty() {
                if let Some(cmd) = mode_command(&msg.text) {
                    if let Some(up) = self.up.get() {
                        self.answer_mode(&c, up, cmd).await;
                    }
                    return Ok(());
                }
            }
            // The same command spoken into a voice note.
            if let Some(cmd) = spoken_answer(&msg).and_then(|t| spoken_mode_command(&t)) {
                if let Some(up) = self.up.get() {
                    self.answer_mode(&c, up, cmd).await;
                }
                return Ok(());
            }
            let c2 = c.clone();
            let placed = tokio::task::spawn_blocking(move || place(&c2, &msg, helm_core::now_ms()))
                .await
                .map_err(|_| "The delivery did not finish.".to_owned())??;
            let (chat, baseline) = match placed {
                Placed::Already => return Ok(()),
                Placed::Sent {
                    chat,
                    baseline,
                    ignored,
                    waiting,
                } => {
                    // The phone is told too: the first message of a chat that opened without its
                    // saved model would otherwise be answered by a model nobody chose, and a
                    // message that waits (for a picture, say) would otherwise look unanswered.
                    if let Some(up) = self.up.get() {
                        for why in [ignored, waiting].into_iter().flatten() {
                            up.notify(&c.person, &why);
                        }
                    }
                    (chat, baseline)
                }
                Placed::Answered {
                    chat,
                    baseline,
                    value,
                } => {
                    if let Some(up) = self.up.get() {
                        up.final_answer(&c.person, &telegram::render_answered(&value));
                    }
                    (chat, baseline)
                }
            };
            self.watch(&c, &chat, baseline);
            Ok(())
        })
    }

    fn take_channel<'a>(&'a self, person: Option<String>, channel: String) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let Some(w) = self.exec.wiring() else {
                return;
            };
            let taken = w
                .services
                .get::<Database>()
                .ok_or_else(|| "no database".to_owned())
                .and_then(|db| crate::people::profile_for(&db, person.as_deref()))
                .and_then(|p| crate::route_tool::take(&w.services, &*w.events, &p.id, &channel));
            if let Err(e) = taken {
                log::warn!("relay: this PC was chosen for {channel} and could not take it: {e}");
            }
        })
    }

    /// An alert from another program, under the same lock as messages: keeping one and placing
    /// a message both write what goes with the person's next words.
    fn alert<'a>(&'a self, alert: TelegramAlert) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            let _turn = self.serial.lock().await;
            let c = self.ctx(alert.person.as_deref())?;
            // Another program's words can hold a login link too.
            let mut alert = alert;
            c.rt.catch_links("", &mut alert.text);
            let line = self
                .exec
                .wiring()
                .and_then(|w| w.services.get::<LineHandle>());
            tokio::task::spawn_blocking(move || {
                crate::alerts::take(&c, line.as_deref(), &alert, helm_core::now_ms())
            })
            .await
            .map_err(|_| "it was not finished".to_owned())?
        })
    }

    /// A Telegram group's message, under the same one-at-a-time lock as private messages, so two
    /// quick messages of a group with no chat yet make one chat. It never says anything back:
    /// nothing reaches a group unless its chat calls the group tools.
    fn deliver_group<'a>(&'a self, msg: GroupMessage) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            let _turn = self.serial.lock().await;
            let c = self.ctx(msg.person.as_deref())?;
            // Stored already (the acknowledgement was lost): nothing more to do.
            if crate::tg_groups::already_stored(&c.db, &msg.id) {
                return Ok(());
            }
            let now = helm_core::now_ms();
            let sender = msg.from.person.clone();
            let taken =
                crate::tg_groups::take(&self.groups, &self.profile_dir, &c.profile_id, &msg, now);
            let (group, text, people) = match taken {
                crate::tg_groups::Take::Turn {
                    group,
                    text,
                    people,
                } => (group, text, people),
                crate::tg_groups::Take::Held => return Ok(()),
                crate::tg_groups::Take::Drop => {
                    // Settings lists the groups the hub sent that are not set up here.
                    if let Some(w) = self.exec.wiring() {
                        w.events
                            .emit(helm_ipc::AppEvent::new(crate::tg_groups::EVENT));
                    }
                    return Ok(());
                }
                crate::tg_groups::Take::Store {
                    group,
                    text,
                    people,
                } => {
                    // An archive group: the message is stored as a plain row, with no turn and no
                    // worker, and nothing is ever said in the group.
                    let (c2, dir, hub_id) = (c.clone(), self.profile_dir.clone(), msg.id.clone());
                    let g2 = group;
                    let at = msg.sent_at;
                    tokio::task::spawn_blocking(move || {
                        let p = crate::tg_groups::Placing {
                            db: &c2.db,
                            rt: &c2.rt,
                            ops: &*c2.ops,
                            handle: &c2.handle,
                            profile_dir: &dir,
                            profile_id: &c2.profile_id,
                            sender: sender.as_deref(),
                            people: &people,
                        };
                        crate::tg_groups::store_group(&p, &g2, &hub_id, &text, at, now)
                    })
                    .await
                    .map_err(|_| "The delivery did not finish.".to_owned())??;
                    return Ok(());
                }
            };
            let (c2, dir, hub_id) = (c.clone(), self.profile_dir.clone(), msg.id.clone());
            let g2 = group.clone();
            tokio::task::spawn_blocking(move || {
                let p = crate::tg_groups::Placing {
                    db: &c2.db,
                    rt: &c2.rt,
                    ops: &*c2.ops,
                    handle: &c2.handle,
                    profile_dir: &dir,
                    profile_id: &c2.profile_id,
                    sender: sender.as_deref(),
                    people: &people,
                };
                crate::tg_groups::place_group(&p, &g2, &hub_id, &text, now)
            })
            .await
            .map_err(|_| "The delivery did not finish.".to_owned())??;
            self.groups
                .turn_taken(&c.profile_id, &group.group_id, helm_core::now_ms());
            Ok(())
        })
    }

    fn stop<'a>(&'a self, person: Option<String>) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let Ok(c) = self.ctx(person.as_deref()) else {
                return;
            };
            self.seen.note(&c.profile_id, helm_core::now_ms());
            let Some(tag) = telegram::load_tag(&c.tag_path) else {
                return;
            };
            if let Err(e) = c
                .ops
                .invoke("chat_stop", json!({ "chatId": tag.chat_id }))
                .await
            {
                log::warn!("relay: /stop from Telegram failed: {}", e.message);
            }
        })
    }

    fn service_down<'a>(&'a self, o: ServiceOutage) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let Ok(c) = self.ctx(o.person.as_deref()) else {
                log::info!("relay: a service outage named no profile that runs a channel here");
                return;
            };
            // The hub's own path to this PC can drop requests in bursts while a server on it is
            // fine. When the report names the port its probe used, ask this machine directly
            // first: a service that answers here was only unreachable from the hub, and no chat
            // is opened and no gate consumed for that. A frame from an older hub carries no port,
            // so it behaves as before; so does a PC that does not host the server (refused). But
            // counting the wave-offs matters too: a path that has been broken for half an hour
            // straight while the service answers here is unwell in its own right, and each later
            // report says so — otherwise such a path would be waved off for ever.
            let mut kind = OutageKind::Plain;
            if let Some(p) = o.port {
                let health = tokio::task::spawn_blocking(move || local_health(p, LOCAL_PROBE))
                    .await
                    .unwrap_or_else(|_| LocalHealth::Down("the check did not finish".into()));
                if health == LocalHealth::Healthy {
                    let (first_wave, long_run) =
                        wave_off(&self.waved_off, &o.service, helm_core::now_ms());
                    if !long_run {
                        log::info!(
                            "relay: the hub could not reach the {} service, but it answers on \
                             this PC; treated as a network blip (since {})",
                            o.service,
                            helm_afk::digest::hhmm(first_wave)
                        );
                        return;
                    }
                    log::warn!(
                        "relay: every report of the {} service has been waved off since {} \
                         while it answers here; the hub's path to it is treated as an outage",
                        o.service,
                        helm_afk::digest::hhmm(first_wave)
                    );
                    kind = OutageKind::PathUnwell;
                }
            }
            let _gate = self.repair_serial.lock().await;
            let now = helm_core::now_ms();
            if !repair_due(&self.repair, &o.service, now) {
                return;
            }
            let (c2, service) = (c.clone(), o.service.clone());
            let told = tokio::task::spawn_blocking(move || alert_repair(&c2, &o, now, kind))
                .await
                .map_err(|_| "The repair chat did not finish.".to_owned())
                .and_then(|r| r);
            match told {
                Ok((id, true)) => log::info!(
                    "relay: restated the {service} outage in repair chat {id} instead of \
                     opening another"
                ),
                Ok((id, false)) => {
                    log::info!("relay: opened chat {id} to fix the {service} service")
                }
                Err(e) => log::warn!("relay: no repair chat for the {service} service: {e}"),
            }
        })
    }

    fn service_up<'a>(&'a self, b: ServiceRecovered) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let Ok(c) = self.ctx(b.person.as_deref()) else {
                log::info!("relay: a service recovery named no profile that runs a channel here");
                return;
            };
            let _gate = self.repair_serial.lock().await;
            // A recovery clears the hourly gate: a new outage after this one should be met at
            // once, not left waiting out an hour bought by the outage that just ended. The count
            // of blip-wave-offs goes with it — that path is answering again.
            self.repair
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&b.service);
            self.waved_off
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&b.service);
            let (c2, service, title) = (c.clone(), b.service.clone(), repair_title(&b.service));
            let stood = tokio::task::spawn_blocking(move || stand_down_repair_chat(&c2, &b))
                .await
                .unwrap_or_else(|_| Err("the stand-down did not finish.".to_owned()));
            match stood {
                Ok(StoodDown::Nothing) => {
                    log::info!("relay: no repair chat to stand down for the {service} service")
                }
                Ok(StoodDown::Told(id)) => {
                    log::info!("relay: told repair chat {id} that the {service} service is back")
                }
                Ok(StoodDown::Closed(id)) => log::info!(
                    "relay: put the untouched repair chat {id} away; the {service} service is back"
                ),
                Ok(StoodDown::CloseWhenQuiet(id)) => {
                    log::info!(
                        "relay: the repair chat {id} is still held; it goes when nothing holds \
                         it open any more"
                    );
                    // Everything this stand-down wrote predates `stood_down_at`; a newer message
                    // in the chat can only be a fresh outage's, and that one owns the chat now.
                    let stood_down_at = helm_core::now_ms();
                    tokio::spawn(archive_when_quiet(
                        c.clone(),
                        id,
                        title,
                        stood_down_at,
                        REPAIR_QUIET_POLL,
                        REPAIR_QUIET_MAX,
                        self.repair_serial.clone(),
                    ));
                }
                Err(e) => log::warn!(
                    "relay: the repair chat for the {service} service was not told it is back: {e}"
                ),
            }
        })
    }

    fn answer<'a>(&'a self, person: Option<String>, id: String, index: usize) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let Some(up) = self.up.get().cloned() else {
                return;
            };
            let who = person.clone().unwrap_or_default();
            // The tap must come from the person the question was asked of.
            let ask = match self.asks.tap(&id, index, &who, helm_core::now_ms()) {
                crate::approve::Tap::Taken(ask) => ask,
                crate::approve::Tap::Gone => {
                    up.notify(
                        &who,
                        "That request is no longer waiting, so your tap was not used.",
                    );
                    return;
                }
                crate::approve::Tap::Foreign => {
                    up.notify(
                        &who,
                        "That request was not asked of you, so your tap was not used.",
                    );
                    return;
                }
                crate::approve::Tap::Expired => {
                    up.notify(
                        &who,
                        "That request has expired, so your tap was not used. Open Helm to answer it.",
                    );
                    return;
                }
            };
            let label = ask.options[index].clone();
            let nothing =
                format!("Your \"{label}\" was not used: that request is no longer waiting.");
            let Ok(c) = self.ctx(person.as_deref()) else {
                up.notify(&who, &nothing);
                return;
            };
            // A tap is a touch too: the person is answering from Telegram right now.
            self.seen.note(&c.profile_id, helm_core::now_ms());
            if !telegram::load_approvals(&c.policy_path) {
                up.notify(
                    &c.person,
                    &format!(
                        "Your \"{label}\" was not used: approving from Telegram is off in Helm."
                    ),
                );
                return;
            }
            if ask.consent {
                self.answer_consent(&c, &ask, index, &up).await;
                return;
            }
            if let Some(question) = &ask.question {
                // A chat's own question: the tapped option goes back to it as a note from Helm.
                let note = crate::approve::answer_note(&id, question, &label);
                let sid = telegram::submission_id(&format!("ask/{id}"));
                let sent = host_send(
                    &c.rt,
                    HostSend {
                        chat_id: &ask.chat_id,
                        submission_id: &sid,
                        text: &note,
                        origin: helm_chats::types::SubmissionOrigin::App,
                        page: None,
                        // The user tapped an option on their phone: their action, relayed to
                        // the chat that asked.
                        kind: Some(helm_chats::types::MessageKind::UserAction),
                        wait: None,
                    },
                );
                match sent {
                    Ok(_) => c.rt.add_context_row(
                        &ask.chat_id,
                        helm_chats::types::ContextKind::Telegram,
                        &format!("Answered from Telegram: {label}"),
                    ),
                    Err(e) => up.notify(
                        &c.person,
                        &format!("Helm could not pass it on: {}", e.message),
                    ),
                }
                return;
            }
            let row = (
                helm_chats::types::ContextKind::Telegram,
                format!("Answered from Telegram: {label}"),
            );
            match answer_request(
                &c,
                &ask.chat_id,
                &ask.request_id,
                crate::approve::answer_args(&ask, index),
                crate::approve::askable,
                row,
            )
            .await
            {
                Ok(()) => {}
                Err(AnswerError::Gone) => up.notify(&c.person, &nothing),
                Err(AnswerError::Failed(why)) => up.notify(
                    &c.person,
                    &format!("Your \"{label}\" was not used: Helm could not answer it ({why})."),
                ),
            }
        })
    }
}

#[cfg(test)]
#[path = "sink_tests.rs"]
mod tests;
