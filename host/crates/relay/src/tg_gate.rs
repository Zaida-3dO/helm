//! Deciding what reaches a person's phone, made by that person's Telegram chat.
//!
//! Every item headed for the phone waits in the ledger ([`crate::tg_ledger`]) until the chat
//! holding the person's Telegram tag decides it. One tool does that: `app_telegram_gate`, refused
//! for every other caller. Each decision is one of:
//!
//! - **send** — it reaches the phone now, in words the chat chose (the row's own text when none
//!   was given). Sends share an hourly cap ([`crate::notify::OUT_PER_HOUR`]); past it a row goes
//!   to `held` instead, never refused outright. A question keeps its original option labels in
//!   the asks map, so a tapped button still answers the real thing however its labels were
//!   reworded — but only if exactly that many labels come back, or the decision is refused.
//!   A send may answer a message already on the phone (`replyTo`, which pings) or be marked
//!   urgent (a warning mark, and the first line in bold when the hub renders HTML). The same text
//!   twice within a day is refused: a repeat is a short reply or an edit, never the words again.
//! - **edit** — the row's news replaces the text of the newest message already on the phone,
//!   silently, when the hub can edit and the person has not written since ([`crate::tg_sent`]).
//!   It does not count toward the hourly cap. Questions and approvals are never edits.
//! - **standing** — the row's news becomes one short line, under a key, on the person's standing
//!   message: one message, sent silently, pinned and edited in place, listing what needs a look
//!   soon ([`refresh_standing`]). The same key replaces its line. The chat takes lines off again
//!   with `app_telegram_standing`, and the message goes when the last line does.
//! - **hold** — kept for the digest; questions and approvals cannot be held.
//! - **drop** — gone, with a required reason; questions and approvals cannot be dropped.
//!
//! Several plain sends in one call go as one message ([`joined`]), and one that follows within
//! [`APPEND_MS`] of the last joins that message by an edit, so a few small things buzz the phone
//! once. In the person's quiet hours ([`crate::tg_quiet`]) a send that is neither urgent nor asked
//! for is held, and all of it is told in one message when they end.
//!
//! A send that could not go out (the line is down) leaves the row pending for the fallback. A
//! question whose buttons no longer wait is marked `dropped` "no longer open". Rows already
//! decided answer "not open" and change nothing.
//!
//! Handing the queue over is [`GateLoop::step`], run from the away watcher a few times a minute:
//! it lists what waits in one message to the person's Telegram chat ([`batch_text`]), sends
//! anything nobody decided in time to the phone as it came ([`UNFILTERED`]), takes a finished
//! batch's cost off the chat's own token limit, and clears rows that long ago went quiet. It never
//! interrupts an exchange the person is having on their phone, and a chat that starts fresh is
//! handed everything still open. Every batch also lists what is already on the phone: the recent
//! messages and the standing lines. Items the chat holds for later are gathered into one digest
//! batch ([`digest_batch_text`]) at the hour the person chose, or the moment they come back to
//! this PC; a digest nobody decides goes to the phone as a list of what is held ([`fallback`]).

use crate::channel::BATCH_MARK;
use crate::client::{LineHandle, LineState, TgMessageOp, FEATURE_HTML, FEATURE_TG_MESSAGE};
use crate::notify::{self, Channel};
use crate::sink::{self, ChatSink};
use crate::telegram;
use crate::tg_ledger::{self, Kind, Row, State};
use crate::tg_quiet;
use crate::tg_sent::{self, OnPhone, SentKind, StandingStep};
use chrono::{Local, TimeZone};
use helm_chats::submit::{host_send, HostSend};
use helm_chats::types::SubmissionOrigin;
use helm_chats::ChatRuntime;
use helm_hosttools::{HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// The most decisions one call may carry.
const MAX_DECISIONS: usize = 50;
/// The longest reworded text, as in a direct send.
const MAX_DECISION_TEXT: usize = notify::MAX_TEXT;
/// The longest option label, as `app_telegram_ask` takes it.
const MAX_OPTION: usize = 40;
/// The longest drop reason.
const MAX_REASON: usize = 300;
/// Row ids are uuids; anything longer was not handed out by the ledger.
const MAX_ID: usize = 64;

/// The longest message several sends are joined into; what is over it goes as another one.
const MAX_JOINED: usize = 3500;
/// A plain send this soon after the last message joins it, as long as they have not written since.
const APPEND_MS: i64 = 2 * 60_000;

/// The mark in front of an urgent send.
const URGENT_MARK: &str = "\u{26a0}\u{fe0f}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Send,
    Edit,
    Standing,
    Hold,
    Drop,
}

/// One decision as it arrived, trimmed and capped but otherwise untouched.
#[derive(Clone, Debug)]
struct Decision {
    id: String,
    choice: Choice,
    text: Option<String>,
    options: Option<Vec<String>>,
    reason: Option<String>,
    /// For an edit: Telegram's number of the message to change.
    message_id: Option<i64>,
    /// For a send: the number of the message on the phone it answers.
    reply_to: Option<i64>,
    /// For a send: it needs the person today.
    urgent: bool,
    /// For a standing line: the key it goes under.
    key: Option<String>,
}

/// What is to be done with a row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    Send {
        text: String,
        options: Vec<String>,
        reply_to: Option<i64>,
        urgent: bool,
    },
    Edit {
        message_id: i64,
        text: String,
    },
    Standing {
        key: String,
        text: String,
    },
    Hold,
    Drop {
        reason: String,
    },
}

/// The refusal for `replyTo` or `urgent` on anything but a send.
const ONLY_ON_SEND: &str = "replyTo and urgent go only with send: an edit makes no sound, so \
                            anything newly urgent is a new send.";
/// The refusal for an edit missing what it changes.
const EDIT_NEEDS: &str = "edit needs messageId (the number of the message on the phone) and text \
                          (the whole new text of that message).";
/// The refusal for a standing line missing its key or its words.
const STANDING_NEEDS: &str = "standing needs key (a short name for the topic, a-z 0-9 and -) and \
                              text (its one line on the pinned list).";

fn clean(s: &str, cap: usize) -> String {
    s.trim().chars().take(cap).collect()
}

/// The answer for a row that is gone or belongs to another person.
fn not_open(id: &str) -> Value {
    json!({"id": id, "state": "none", "note": "not open: no waiting row of this person has that id."})
}

/// Whether the decision may stand against the row it names. Pure — the caller applies it.
fn plan_decision(row: &Row, d: &Decision) -> Result<Action, String> {
    let original_text = || row.text.clone();
    if d.choice != Choice::Send && (d.reply_to.is_some() || d.urgent) {
        return Err(ONLY_ON_SEND.into());
    }
    if d.choice != Choice::Edit && d.message_id.is_some() {
        return Err("messageId goes only with edit: the number of the message it changes.".into());
    }
    if d.choice != Choice::Standing && d.key.is_some() {
        return Err("key goes only with standing: the topic of a line on the pinned list.".into());
    }
    let send = |options: Vec<String>| Action::Send {
        text: d.text.clone().unwrap_or_else(original_text),
        options,
        reply_to: d.reply_to,
        urgent: d.urgent,
    };
    match row.kind {
        // A question or approval always reaches the phone; only its wording may change, and a
        // tapped button must still land on the original option — same number of labels, same
        // order.
        Kind::Ask | Kind::Approval => {
            if d.choice != Choice::Send {
                return Err(
                    "questions and approvals are always sent: send is the only decision allowed."
                        .into(),
                );
            }
            // Its buttons go up as a new message of their own.
            if d.reply_to.is_some() || d.urgent {
                return Err(
                    "a question goes with its buttons as it is: replyTo and urgent are for \
                     messages."
                        .into(),
                );
            }
            let options = match &d.options {
                None => row.options.clone(),
                Some(o) if o.len() == row.options.len() => o.clone(),
                Some(o) => {
                    return Err(format!(
                        "the question has {} options; send exactly that many labels, reworded in \
                         the same order (this decision sent {}).",
                        row.options.len(),
                        o.len()
                    ))
                }
            };
            Ok(send(options))
        }
        Kind::Digest => match d.choice {
            Choice::Send => Ok(send(d.options.clone().unwrap_or_default())),
            Choice::Edit => edit_action(d),
            Choice::Drop => drop_action(d),
            Choice::Hold => Err("a digest is sent or dropped, not held again.".into()),
            Choice::Standing => Err("a digest is sent or dropped; to pin one of its items, \
                                     decide that item's own row as standing."
                .into()),
        },
        Kind::Message | Kind::Alert => match d.choice {
            Choice::Send => Ok(send(
                d.options.clone().unwrap_or_else(|| row.options.clone()),
            )),
            Choice::Edit => edit_action(d),
            Choice::Standing => standing_action(d),
            Choice::Hold => Ok(Action::Hold),
            Choice::Drop => drop_action(d),
        },
    }
}

fn standing_action(d: &Decision) -> Result<Action, String> {
    match (&d.key, &d.text) {
        (Some(key), Some(text)) => {
            tg_sent::check_standing(key, text)?;
            Ok(Action::Standing {
                key: key.clone(),
                text: text.trim().to_owned(),
            })
        }
        _ => Err(STANDING_NEEDS.into()),
    }
}

fn edit_action(d: &Decision) -> Result<Action, String> {
    match (d.message_id, &d.text) {
        (Some(message_id), Some(text)) => Ok(Action::Edit {
            message_id,
            text: text.clone(),
        }),
        _ => Err(EDIT_NEEDS.into()),
    }
}

/// How an urgent send reads: the warning mark, then its first line (in bold when the hub
/// renders HTML, plain otherwise so no tag ever shows as text), then the rest as written.
pub(crate) fn urgent_text(text: &str, html: bool) -> String {
    let text = text.trim();
    let text = text.strip_prefix(URGENT_MARK).unwrap_or(text).trim_start();
    let (first, rest) = match text.split_once('\n') {
        Some((f, r)) => (f.trim_end(), r.trim_end()),
        None => (text, ""),
    };
    let head = if html {
        format!("{URGENT_MARK} <b>{first}</b>")
    } else {
        format!("{URGENT_MARK} {first}")
    };
    if rest.trim().is_empty() {
        head
    } else {
        format!("{head}\n{rest}")
    }
}

fn drop_action(d: &Decision) -> Result<Action, String> {
    match &d.reason {
        Some(r) => Ok(Action::Drop { reason: r.clone() }),
        None => Err("drop needs a one-line reason.".into()),
    }
}

/// The `decisions` array of the call, shape-checked whole before anything is applied.
fn parse(a: &Value) -> Result<Vec<Decision>, String> {
    let items = a
        .get("decisions")
        .and_then(Value::as_array)
        .filter(|v| !v.is_empty() && v.len() <= MAX_DECISIONS)
        .ok_or_else(|| format!("decisions: 1 to {MAX_DECISIONS} entries."))?;
    let mut out = Vec::with_capacity(items.len());
    for it in items {
        let id = clean(it.get("id").and_then(Value::as_str).unwrap_or(""), MAX_ID);
        if id.is_empty() {
            return Err("every decision needs the row's id.".into());
        }
        let choice = match it.get("action").and_then(Value::as_str) {
            Some("send") => Choice::Send,
            Some("edit") => Choice::Edit,
            Some("standing") => Choice::Standing,
            Some("hold") => Choice::Hold,
            Some("drop") => Choice::Drop,
            _ => {
                return Err(format!(
                    "decision for {id}: action must be send, edit, standing, hold or drop."
                ))
            }
        };
        let number = |key: &str| match it.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v.as_i64().filter(|n| *n >= 1).map(Some).ok_or_else(|| {
                format!(
                    "decision for {id}: {key} must be a message number (a whole number from 1)."
                )
            }),
        };
        let message_id = number("messageId")?;
        let reply_to = number("replyTo")?;
        let urgent = match it.get("urgent") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(format!("decision for {id}: urgent is true or false.")),
        };
        let text = it
            .get("text")
            .and_then(Value::as_str)
            .map(|t| clean(t, MAX_DECISION_TEXT))
            .filter(|t| !t.is_empty());
        let options = match it.get("options") {
            None => None,
            Some(Value::Array(list)) => Some(
                list.iter()
                    .filter_map(|o| o.as_str().map(|s| clean(s, MAX_OPTION)))
                    .filter(|s| !s.is_empty())
                    .collect(),
            ),
            Some(_) => return Err(format!("decision for {id}: options must be short labels.")),
        };
        let reason = it
            .get("reason")
            .and_then(Value::as_str)
            .map(|t| clean(t, MAX_REASON))
            .filter(|t| !t.is_empty());
        // Cut one past the longest key, so an overlong one is refused rather than shortened.
        let key = it
            .get("key")
            .and_then(Value::as_str)
            .map(|k| clean(k, tg_sent::MAX_STANDING_KEY + 1))
            .filter(|k| !k.is_empty());
        out.push(Decision {
            id,
            choice,
            text,
            options,
            reason,
            message_id,
            reply_to,
            urgent,
            key,
        });
    }
    Ok(out)
}

/// The answer for a send that did not go out: the row stays as it was and falls back later.
fn not_sent(row: &Row) -> Value {
    json!({
        "id": &row.id,
        "state": row.state.as_str(),
        "note": "not sent: the line is down; it will fall back",
    })
}

/// Mark a pending or held row decided; `false` when another decision landed first.
fn mark(
    db: &helm_core::db::Database,
    id: &str,
    to: State,
    sent_text: Option<&str>,
    reason: Option<&str>,
    now: i64,
) -> bool {
    db.write(|tx| tg_ledger::decide(tx, id, to, sent_text, reason, None, now))
        .unwrap_or(false)
}

/// Mark the row sent; a digest row carries everything in its digest with it.
fn mark_sent(
    tx: &rusqlite::Transaction<'_>,
    row: &Row,
    text: &str,
    reason: Option<&str>,
    now: i64,
) -> rusqlite::Result<()> {
    tg_ledger::decide(tx, &row.id, State::Sent, Some(text), reason, None, now)?;
    if row.kind == Kind::Digest {
        for r in tg_ledger::rows_in_digest(tx, &row.id)? {
            tg_ledger::decide(tx, &r.id, State::Sent, Some(text), reason, None, now)?;
        }
    }
    Ok(())
}

/// One sender at a time in this process: the Telegram chat's decide tool and the watcher's
/// fallback run on different threads, and reading a row open, sending it and marking it must stay
/// one step — otherwise both can put the same row on the phone.
static SENDING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Run one request to the hub from a blocking thread (the gate's tool runs on the blocking pool,
/// which carries the app's runtime).
fn on_line<T>(f: impl std::future::Future<Output = Result<T, String>>) -> Result<T, String> {
    tokio::runtime::Handle::try_current()
        .map_err(|_| "Helm is still starting".to_owned())?
        .block_on(f)
}

/// The hub's words as part of a sentence: no closing full stop.
fn clause(e: &str) -> &str {
    e.trim().trim_end_matches('.')
}

/// What putting one message on the phone came to.
struct PutMessage {
    /// Telegram's number for it, when the hub said.
    number: Option<i64>,
    /// Something the chat should know about how it went.
    note: Option<&'static str>,
}

/// Put one message on the phone: through the hub's message op when it offers one (a reply to
/// `reply_to` when set, and Telegram's number back), else the plain way, which can neither reply
/// nor say a number. `Err` when it did not go.
fn put_message(
    l: &LineHandle,
    person: &str,
    text: &str,
    reply_to: Option<i64>,
) -> Result<PutMessage, String> {
    if l.has_feature(FEATURE_TG_MESSAGE) {
        let number = on_line(l.tg_message(
            person,
            TgMessageOp::Send {
                text,
                reply_to,
                silent: false,
            },
        ))?;
        return Ok(PutMessage { number, note: None });
    }
    if !l.telegram_notify(person, text) {
        return Err("the line is down".into());
    }
    Ok(PutMessage {
        number: None,
        note: reply_to.map(|_| "sent as a new message: this hub cannot reply to an earlier one"),
    })
}

/// One `send` decision, applied. The line's own calls answer for a line that is down.
#[allow(clippy::too_many_arguments)]
fn send_row(
    db: &helm_core::db::Database,
    ch: &notify::Channel,
    line: Option<&Arc<LineHandle>>,
    sink: Option<&Arc<ChatSink>>,
    row: &Row,
    text: String,
    options: Vec<String>,
    reply_to: Option<i64>,
    urgent: bool,
    reason: Option<&str>,
    now: i64,
) -> Value {
    let Some(l) = line else {
        return not_sent(row);
    };
    // The row may have been decided while this call was being made (by the watcher's fallback,
    // which runs on its own thread): check it is still open under the one-sender lock and send
    // only then.
    let _sending = SENDING.lock().unwrap_or_else(|p| p.into_inner());
    let open = db
        .snapshot(|tx| tg_ledger::state_of(tx, &row.id))
        .ok()
        .flatten();
    if !matches!(open, Some(State::Pending) | Some(State::Held)) {
        return not_open(&row.id);
    }
    let put = if matches!(row.kind, Kind::Ask | Kind::Approval) {
        let Some(sink) = sink else {
            return not_sent(row);
        };
        let Some(ask_id) = row.ask_id.as_deref() else {
            return json!({"id": &row.id, "state": row.state.as_str(),
                "note": "this row carries no open question to send."});
        };
        // The buttons must go out while the question still waits; a tapped-away or answered one
        // is done for.
        if !sink.asks.is_open(ask_id) {
            if row.kind == Kind::Ask {
                // A restart closes open questions: the person must still see what it asked, so
                // it goes as a plain message instead of being dropped.
                if !l.telegram_notify(&ch.person, &text) {
                    return not_sent(row);
                }
                let wrote = db
                    .write(|tx| {
                        mark_sent(
                            tx,
                            row,
                            &text,
                            Some("its buttons were gone, so it went as a message"),
                            now,
                        )?;
                        tg_sent::record_sent(
                            tx,
                            &ch.profile_id,
                            None,
                            SentKind::Message,
                            &text,
                            false,
                            now,
                        )
                    })
                    .is_ok();
                if !wrote {
                    log::warn!("relay: a sent Telegram row could not be marked decided");
                }
                return json!({"id": &row.id, "state": "sent"});
            }
            mark(
                db,
                &row.id,
                State::Dropped,
                None,
                Some("no longer open"),
                now,
            );
            return json!({"id": &row.id, "state": "dropped",
                "note": "the question was no longer open"});
        }
        if !l.telegram_ask(&ch.person, ask_id, &text, &options) {
            // The question stays open: the row is still pending and the fallback will put the
            // buttons up. Forgetting it here would only close a prompt still waiting on this PC.
            return not_sent(row);
        }
        // On the phone it is the newest message, though the plain way says no number for it.
        PutMessage {
            number: None,
            note: None,
        }
    } else {
        match put_message(l, &ch.person, &text, reply_to) {
            Ok(p) => p,
            Err(e) => {
                return json!({
                    "id": &row.id,
                    "state": row.state.as_str(),
                    "note": format!("not sent: {}; it will fall back", clause(&e)),
                })
            }
        }
    };
    let wrote = db
        .write(|tx| {
            mark_sent(tx, row, &text, reason, now)?;
            tg_sent::record_sent(
                tx,
                &ch.profile_id,
                put.number,
                SentKind::Message,
                &text,
                urgent,
                now,
            )
        })
        .is_ok();
    if !wrote {
        // The phone has it; the ledger still shows it open and the fallback may send it again.
        log::warn!("relay: a sent Telegram row could not be marked decided");
    }
    let mut answer = json!({"id": &row.id, "state": "sent"});
    if let Some(n) = put.number {
        answer["messageId"] = json!(n);
    }
    if let Some(note) = put.note {
        answer["note"] = json!(note);
    }
    answer
}

/// One `edit` decision, applied: the row's news replaces the text of a message already on the
/// phone, if that message may still be edited ([`tg_sent::may_edit`]) and the hub can do it.
/// Anything else leaves the row open with a note saying why and what to do instead.
fn edit_row(
    db: &helm_core::db::Database,
    ch: &notify::Channel,
    line: Option<&Arc<LineHandle>>,
    row: &Row,
    message_id: i64,
    text: String,
    now: i64,
) -> Value {
    let refused = |why: &str| {
        json!({
            "id": &row.id,
            "state": row.state.as_str(),
            "note": format!("cannot edit: {}; send it as a new message", clause(why)),
        })
    };
    let Some(l) = line.filter(|l| l.state() == LineState::Online) else {
        return refused("the line to the hub is down");
    };
    if !l.has_feature(FEATURE_TG_MESSAGE) {
        return refused("this hub cannot edit messages");
    }
    // Under the one-sender lock, like a send: the fallback must not put the same row out while
    // this edit is on its way.
    let _sending = SENDING.lock().unwrap_or_else(|p| p.into_inner());
    let open = db
        .snapshot(|tx| tg_ledger::state_of(tx, &row.id))
        .ok()
        .flatten();
    if !matches!(open, Some(State::Pending) | Some(State::Held)) {
        return not_open(&row.id);
    }
    match db.snapshot(|tx| {
        Ok::<_, rusqlite::Error>(tg_sent::may_edit(tx, &ch.profile_id, message_id, now))
    }) {
        Ok(Ok(_)) => {}
        Ok(Err(why)) => return refused(why),
        Err(_) => return refused("Helm could not read what it sent"),
    }
    if let Err(e) = on_line(l.tg_message(
        &ch.person,
        TgMessageOp::Edit {
            message_id,
            text: &text,
        },
    )) {
        return refused(&e);
    }
    let wrote = db
        .write(|tx| {
            tg_sent::record_edit(tx, &ch.profile_id, message_id, &text, now)?;
            mark_sent(tx, row, &text, Some("edited into an earlier message"), now)
        })
        .is_ok();
    if !wrote {
        log::warn!("relay: an edited Telegram message could not be noted");
    }
    json!({"id": &row.id, "state": "sent", "note": format!("edited into message {message_id}")})
}

/// The person whose phone the caller keeps, when the caller is that person's Telegram chat: only
/// the chat that holds their Telegram tag decides their phone. `nothing` ends a refusal ("nothing
/// was decided").
fn callers_phone(
    ctx: &ToolCtx,
    db: &helm_core::db::Database,
    nothing: &str,
) -> Result<notify::Channel, ToolError> {
    let dir = ctx
        .services
        .get::<helm_core::profile::Profile>()
        .map(|p| p.dir.clone())
        .ok_or_else(|| ToolError::refused("Helm is still starting."))?;
    let ch = notify::owner_channel(db, &dir, &ctx.caller_chat_id)
        .map_err(|e| ToolError::refused(format!("{e}, so {nothing}.")))?;
    if ch.tg_chat.as_deref() != Some(ctx.caller_chat_id.as_str()) {
        return Err(ToolError::refused(
            "Only this person's Telegram chat decides what reaches their phone.",
        ));
    }
    Ok(ch)
}

fn decide(ctx: &ToolCtx, a: Value) -> ToolResult {
    let decisions = parse(&a).map_err(ToolError::refused)?;
    let db = ctx
        .services
        .get::<helm_core::db::Database>()
        .ok_or_else(|| ToolError::refused("Helm's database is not available."))?;
    let db: &helm_core::db::Database = &db;
    let ch = callers_phone(ctx, db, "nothing was decided")?;
    let open = db
        .snapshot(|tx| tg_ledger::rows(tx, &ch.profile_id, &[State::Pending, State::Held]))
        .unwrap_or_default();
    let line = ctx.services.get::<LineHandle>();
    let sink = ctx.services.get::<ChatSink>();
    let now = helm_core::now_ms();
    let mut results: Vec<Value> = Vec::with_capacity(decisions.len());
    // Whether a line went onto the standing message: the phone is brought up to date once, after
    // every decision is applied.
    let mut standing_changed = false;
    // Plain sends wait until every decision is read, so that several go as one message. Each
    // keeps its place in the answer.
    let mut plain: Vec<Part<'_>> = Vec::new();
    let quiet = tg_quiet::until(&ch.policy, now);
    let there = tg_quiet::present(sink.as_ref().and_then(|s| s.seen.at(&ch.profile_id)), now);
    for d in decisions {
        let Some(row) = open.iter().find(|r| r.id == d.id) else {
            results.push(not_open(&d.id));
            continue;
        };
        match plan_decision(row, &d) {
            Err(e) => results.push(json!({"id": &row.id, "state": row.state.as_str(), "note": e})),
            Ok(Action::Hold) => {
                // Held in the quiet hours, it is told when they end, not at the digest's time.
                let why = quiet.map(|_| tg_quiet::HELD);
                if mark(db, &row.id, State::Held, None, why, now) {
                    results.push(json!({"id": &row.id, "state": "held"}));
                } else {
                    results.push(not_open(&row.id));
                }
            }
            Ok(Action::Drop { reason }) => {
                if mark(db, &row.id, State::Dropped, None, Some(&reason), now) {
                    results.push(json!({"id": &row.id, "state": "dropped"}));
                } else {
                    results.push(not_open(&row.id));
                }
            }
            Ok(Action::Edit { message_id, text }) => {
                results.push(edit_row(db, &ch, line.as_ref(), row, message_id, text, now))
            }
            Ok(Action::Standing { key, text }) => {
                let answer = standing_row(db, &ch, row, &key, &text, now);
                standing_changed |= answer["state"] == "standing";
                results.push(answer);
            }
            Ok(Action::Send {
                text,
                options,
                reply_to,
                urgent,
            }) => {
                if let Some(until) = quiet.filter(|_| !urgent && tg_quiet::holds(row, there)) {
                    results.push(keep_quiet(db, row, until, now));
                    continue;
                }
                let html = line.as_ref().is_some_and(|l| l.has_feature(FEATURE_HTML));
                let text = if urgent {
                    urgent_text(&text, html)
                } else {
                    text
                };
                // Never the same words twice: a repeat is a short reply to the earlier message
                // or an edit of it. A question keeps its buttons whatever went before.
                let earlier = if matches!(row.kind, Kind::Ask | Kind::Approval) {
                    None
                } else {
                    db.snapshot(|tx| tg_sent::same_text(tx, &ch.profile_id, &text, now))
                        .ok()
                        .flatten()
                };
                if let Some(e) = earlier {
                    results.push(json!({
                        "id": &row.id,
                        "state": row.state.as_str(),
                        "note": repeat_note(&e),
                    }));
                    continue;
                }
                let news = matches!(row.kind, Kind::Message | Kind::Alert);
                if news && !urgent && reply_to.is_none() && options.is_empty() {
                    plain.push(Part {
                        at: results.len(),
                        row,
                        text,
                        reason: d.reason,
                    });
                    results.push(Value::Null);
                    continue;
                }
                if !notify::PHONE.take(&ch.profile_id, now) {
                    // Too many for one hour: kept, not refused — the next window (or the
                    // digest) carries it.
                    let moved = mark(
                        db,
                        &row.id,
                        State::Held,
                        None,
                        Some("the hourly limit for the phone is reached"),
                        now,
                    );
                    results.push(if moved {
                        json!({"id": &row.id, "state": "held",
                            "note": "held: the hourly limit for the phone is reached"})
                    } else {
                        not_open(&row.id)
                    });
                } else {
                    results.push(send_row(
                        db,
                        &ch,
                        line.as_ref(),
                        sink.as_ref(),
                        row,
                        text,
                        options,
                        reply_to,
                        urgent,
                        d.reason.as_deref(),
                        now,
                    ));
                }
            }
        }
    }
    for parts in bundles(plain) {
        for (at, answer) in send_plain(db, &ch, line.as_ref(), parts, now) {
            results[at] = answer;
        }
    }
    let mut answer = json!({ "results": results });
    if standing_changed {
        if let Some(note) = standing_note(db, line.as_deref(), &ch, now) {
            answer["standing"] = json!(note);
        }
    }
    Ok(answer)
}

/// A send in the quiet hours that may not go yet. News is held, to be told with the rest when they
/// end; a question stays open and is handed over again then, or as soon as the person is there.
fn keep_quiet(db: &helm_core::db::Database, row: &Row, until: i64, now: i64) -> Value {
    let at = tg_sent::clock_at(until);
    let kept = if matches!(row.kind, Kind::Ask | Kind::Approval) {
        db.write(|tx| tg_ledger::unmark_delivered(tx, &row.id))
            .map(|_| row.state)
    } else {
        db.write(|tx| {
            let why = Some(tg_quiet::HELD);
            tg_ledger::decide(tx, &row.id, State::Held, None, why, None, now)
        })
        .map(|_| State::Held)
    };
    json!({
        "id": &row.id,
        "state": kept.unwrap_or(row.state).as_str(),
        "note": format!("not sent: it is quiet until {at}, and it comes back to you then"),
    })
}

/// One plain send of a call: where its answer goes, and what it says.
struct Part<'a> {
    at: usize,
    row: &'a Row,
    text: String,
    reason: Option<String>,
}

/// The parts of one phone message, one under the other.
fn joined<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
    texts
        .into_iter()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The plain sends as the messages they go in: all in one, unless that would be longer than
/// [`MAX_JOINED`]. The same words twice are said once.
fn bundles(parts: Vec<Part<'_>>) -> Vec<Vec<Part<'_>>> {
    let mut out: Vec<Vec<Part<'_>>> = Vec::new();
    let mut size = 0;
    for p in parts {
        let len = p.text.chars().count() + 2;
        match out.last_mut() {
            Some(last) if size + len <= MAX_JOINED => {
                size += len;
                last.push(p);
            }
            _ => {
                size = len;
                out.push(vec![p]);
            }
        }
    }
    out
}

/// Put plain sends on the phone as one message, or into the message that went a moment ago.
fn send_plain(
    db: &helm_core::db::Database,
    ch: &notify::Channel,
    line: Option<&Arc<LineHandle>>,
    parts: Vec<Part<'_>>,
    now: i64,
) -> Vec<(usize, Value)> {
    let every = |answer: &dyn Fn(&Part<'_>) -> Value| -> Vec<(usize, Value)> {
        parts.iter().map(|p| (p.at, answer(p))).collect()
    };
    let Some(l) = line else {
        return every(&|p| not_sent(p.row));
    };
    // As in [`send_row`]: open, sent and marked are one step.
    let _sending = SENDING.lock().unwrap_or_else(|p| p.into_inner());
    let is_open = |p: &Part<'_>| {
        matches!(
            db.snapshot(|tx| tg_ledger::state_of(tx, &p.row.id)),
            Ok(Some(State::Pending | State::Held))
        )
    };
    let going: Vec<&Part<'_>> = parts.iter().filter(|p| is_open(p)).collect();
    if going.is_empty() {
        return every(&|p| not_open(&p.row.id));
    }
    let goes = |p: &Part<'_>| going.iter().any(|g| g.at == p.at);
    let mut said: Vec<&str> = Vec::new();
    for p in &going {
        if !said.contains(&p.text.trim()) {
            said.push(p.text.trim());
        }
    }
    let text = joined(said.iter().copied());
    let last = db
        .snapshot(|tx| tg_sent::just_sent(tx, &ch.profile_id, now - APPEND_MS, now))
        .ok()
        .flatten()
        .filter(|_| l.has_feature(FEATURE_TG_MESSAGE))
        .filter(|(_, was)| was.chars().count() + text.chars().count() + 2 <= MAX_JOINED);
    if let Some((number, was)) = last {
        let whole = joined([was.as_str(), text.as_str()]);
        let edit = TgMessageOp::Edit {
            message_id: number,
            text: &whole,
        };
        if on_line(l.tg_message(&ch.person, edit)).is_ok() {
            let wrote = db.write(|tx| {
                tg_sent::record_joined_edit(tx, &ch.profile_id, number, &whole, &said, now)?;
                for p in &going {
                    mark_sent(tx, p.row, &p.text, p.reason.as_deref(), now)?;
                }
                Ok::<_, rusqlite::Error>(())
            });
            if wrote.is_err() {
                log::warn!("relay: a send joined to the last message could not be noted");
            }
            return every(&|p| match goes(p) {
                true => json!({"id": &p.row.id, "state": "sent", "messageId": number,
                    "note": "added to the message that went a moment ago"}),
                false => not_open(&p.row.id),
            });
        }
        // The message is gone or cannot be changed: this goes as one of its own.
    }
    if !notify::PHONE.take(&ch.profile_id, now) {
        // Too many for one hour: kept, not refused — the digest carries it.
        let why = "the hourly limit for the phone is reached";
        return every(&|p| {
            if mark(db, &p.row.id, State::Held, None, Some(why), now) {
                json!({"id": &p.row.id, "state": "held", "note": format!("held: {why}")})
            } else {
                not_open(&p.row.id)
            }
        });
    }
    let put = match put_message(l, &ch.person, &text, None) {
        Ok(p) => p,
        Err(e) => {
            return every(&|p| {
                json!({
                    "id": &p.row.id,
                    "state": p.row.state.as_str(),
                    "note": format!("not sent: {}; it will fall back", clause(&e)),
                })
            })
        }
    };
    let wrote = db.write(|tx| {
        for p in &going {
            mark_sent(tx, p.row, &p.text, p.reason.as_deref(), now)?;
        }
        let kind = SentKind::Message;
        tg_sent::record_joined(
            tx,
            &ch.profile_id,
            put.number,
            kind,
            &text,
            &said,
            false,
            now,
        )
    });
    if wrote.is_err() {
        // The phone has it; the ledger still shows it open and the fallback may send it again.
        log::warn!("relay: a sent Telegram row could not be marked decided");
    }
    every(&|p| {
        if !goes(p) {
            return not_open(&p.row.id);
        }
        let mut answer = json!({"id": &p.row.id, "state": "sent"});
        if let Some(n) = put.number {
            answer["messageId"] = json!(n);
        }
        if going.len() > 1 {
            answer["note"] = json!(format!("in one message with {} more", going.len() - 1));
        }
        answer
    })
}

/// One `standing` decision, applied: the row's line goes onto the person's standing list under
/// its key (replacing the line already there with that key) and the row is marked `standing`, in
/// one step. The phone itself is brought up to date by the caller, once per call.
fn standing_row(
    db: &helm_core::db::Database,
    ch: &notify::Channel,
    row: &Row,
    key: &str,
    text: &str,
    now: i64,
) -> Value {
    // Under the one-sender lock, so the fallback cannot put the same row on the phone meanwhile.
    let _sending = SENDING.lock().unwrap_or_else(|p| p.into_inner());
    let put = db.write(|tx| {
        if !matches!(
            tg_ledger::state_of(tx, &row.id)?,
            Some(State::Pending) | Some(State::Held)
        ) {
            return Ok(None);
        }
        if !tg_sent::standing_set(tx, &ch.profile_id, key, text, now)? {
            return Ok(Some(false));
        }
        tg_ledger::decide(tx, &row.id, State::Standing, Some(text), None, None, now)?;
        Ok::<_, rusqlite::Error>(Some(true))
    });
    match put {
        Ok(Some(true)) => json!({"id": &row.id, "state": "standing"}),
        Ok(Some(false)) => json!({
            "id": &row.id,
            "state": row.state.as_str(),
            "note": format!(
                "the pinned list already has {} lines: take one off with app_telegram_standing, \
                 or send or hold this instead",
                tg_sent::MAX_STANDING_LINES
            ),
        }),
        Ok(None) => not_open(&row.id),
        Err(_) => json!({
            "id": &row.id,
            "state": row.state.as_str(),
            "note": "the line could not be saved; send or hold this instead",
        }),
    }
}

/// Bring the standing message up to date after its lines changed. `None` when the phone shows
/// them; otherwise a note for the chat saying why not (the lines themselves are kept).
fn standing_note(
    db: &helm_core::db::Database,
    line: Option<&LineHandle>,
    ch: &notify::Channel,
    now: i64,
) -> Option<String> {
    let why = match line {
        None => "Helm has no line to the hub".to_owned(),
        Some(l) => match refresh_standing(db, l, &ch.person, &ch.profile_id, now) {
            Ok(()) => return None,
            Err(e) => e,
        },
    };
    Some(format!(
        "the pinned list on the phone was not updated: {}; the lines are kept and go up with the \
         next change",
        clause(&why)
    ))
}

/// One refresh of a standing message at a time in this process: two at once could each post a
/// message of their own.
static REFRESHING: Mutex<()> = Mutex::new(());

/// Bring the person's standing message in line with their standing lines
/// ([`tg_sent::standing_plan`]): post and pin it for the first line, edit it in place as lines
/// change (a failed edit posts a fresh one, pins it and deletes the old), and delete it once the
/// last line goes (a refused delete edits it to say nothing needs a look and unpins it). Against
/// a hub that cannot edit or pin messages it does nothing and says so; the lines wait for a hub
/// that can.
pub(crate) fn refresh_standing(
    db: &helm_core::db::Database,
    line: &LineHandle,
    person: &str,
    profile_id: &str,
    now: i64,
) -> Result<(), String> {
    if !line.has_feature(FEATURE_TG_MESSAGE) {
        return Err("this hub cannot pin or edit messages".into());
    }
    let _one = REFRESHING.lock().unwrap_or_else(|p| p.into_inner());
    let (lines, message) = db
        .snapshot(|tx| {
            Ok::<_, rusqlite::Error>((
                tg_sent::standing_lines(tx, profile_id)?,
                tg_sent::standing_message(tx, profile_id)?,
            ))
        })
        .map_err(|_| "Helm could not read the pinned list".to_owned())?;
    let forget = || {
        if let Err(e) = db.write(|tx| tg_sent::standing_forget(tx, profile_id)) {
            log::warn!("relay: a removed standing message could not be forgotten: {e}");
        }
    };
    match tg_sent::standing_plan(&lines, message.as_ref(), now) {
        StandingStep::Nothing => Ok(()),
        StandingStep::Pin { message_id } => {
            on_line(line.tg_message(person, TgMessageOp::Pin { message_id }))
                .map_err(|_| "the hub could not pin the message".to_owned())?;
            if let Err(e) = db.write(|tx| tg_sent::standing_set_unpinned(tx, profile_id, false)) {
                log::warn!("relay: a pinned standing message could not be noted: {e}");
            }
            Ok(())
        }
        StandingStep::Post { text } => {
            post_standing(db, line, person, profile_id, &text, None, now)
        }
        StandingStep::Edit { message_id, text } => {
            let edit = TgMessageOp::Edit {
                message_id,
                text: &text,
            };
            match on_line(line.tg_message(person, edit)) {
                Ok(_) => {
                    if let Err(e) =
                        db.write(|tx| tg_sent::record_edit(tx, profile_id, message_id, &text, now))
                    {
                        log::warn!("relay: an edited standing message could not be noted: {e}");
                    }
                    Ok(())
                }
                // Most likely gone from the phone (the person deleted it): a fresh one replaces
                // it.
                Err(_) => post_standing(db, line, person, profile_id, &text, Some(message_id), now),
            }
        }
        StandingStep::Remove { message_id } => {
            let deleted =
                on_line(line.tg_message(person, TgMessageOp::Delete { message_id })).is_ok();
            if deleted || clear_standing(line, person, message_id) {
                forget();
                Ok(())
            } else {
                Err("the hub could not remove the pinned message".into())
            }
        }
        StandingStep::Clear { message_id } => {
            if clear_standing(line, person, message_id) {
                forget();
                Ok(())
            } else {
                Err("the hub could not clear the pinned message".into())
            }
        }
        StandingStep::Forget => {
            forget();
            Ok(())
        }
    }
}

/// Send a standing message silently, pin it, and record it in place of the one before; a
/// `replaces` number is deleted from the phone once the new one is up.
fn post_standing(
    db: &helm_core::db::Database,
    line: &LineHandle,
    person: &str,
    profile_id: &str,
    text: &str,
    replaces: Option<i64>,
    now: i64,
) -> Result<(), String> {
    let send = TgMessageOp::Send {
        text,
        reply_to: None,
        silent: true,
    };
    let number = on_line(line.tg_message(person, send))?;
    let mut unpinned = false;
    if let Some(n) = number {
        if let Err(e) = on_line(line.tg_message(person, TgMessageOp::Pin { message_id: n })) {
            log::warn!("relay: a standing message could not be pinned: {e}");
            unpinned = true;
        }
    }
    if let Some(old) = replaces {
        // The old one may be gone already; a leftover would only be an old copy.
        let _ = on_line(line.tg_message(person, TgMessageOp::Delete { message_id: old }));
    }
    db.write(|tx| -> rusqlite::Result<()> {
        tg_sent::standing_forget(tx, profile_id)?;
        tg_sent::record_sent(tx, profile_id, number, SentKind::Standing, text, false, now)?;
        if unpinned {
            // The next refresh pins it again.
            tg_sent::standing_set_unpinned(tx, profile_id, true)?;
        }
        Ok(())
    })
    .map_err(|_| "the pinned message went up but could not be recorded".to_owned())
}

/// A standing message whose last line went but that cannot be deleted: say nothing needs a look
/// and unpin it. `true` when the edit went (the unpin is best effort).
fn clear_standing(line: &LineHandle, person: &str, message_id: i64) -> bool {
    let clear = TgMessageOp::Edit {
        message_id,
        text: tg_sent::STANDING_EMPTY,
    };
    let edited = on_line(line.tg_message(person, clear)).is_ok();
    let unpin = TgMessageOp::Unpin {
        message_id: Some(message_id),
    };
    if on_line(line.tg_message(person, unpin)).is_err() {
        log::warn!("relay: a cleared standing message could not be unpinned");
    }
    edited
}

/// `app_telegram_standing`: put lines on the person's standing message or take them off, then
/// bring the phone up to date. Only that person's Telegram chat may call it.
fn standing(ctx: &ToolCtx, a: Value) -> ToolResult {
    let mut set: Vec<(String, String)> = Vec::new();
    match a.get("set") {
        None | Some(Value::Null) => {}
        Some(Value::Array(list)) if list.len() <= tg_sent::MAX_STANDING_LINES => {
            for it in list {
                let key = it.get("key").and_then(Value::as_str).unwrap_or("").trim();
                let text = it.get("text").and_then(Value::as_str).unwrap_or("").trim();
                tg_sent::check_standing(key, text)
                    .map_err(|e| ToolError::refused(format!("set {key:?}: {e}")))?;
                set.push((key.to_owned(), text.to_owned()));
            }
        }
        Some(_) => {
            return Err(ToolError::refused(format!(
                "set: at most {} entries of {{key, text}}.",
                tg_sent::MAX_STANDING_LINES
            )))
        }
    }
    let remove: Vec<String> = match a.get("remove") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => list
            .iter()
            .filter_map(Value::as_str)
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty())
            .collect(),
        Some(_) => return Err(ToolError::refused("remove: a list of keys.")),
    };
    let db = ctx
        .services
        .get::<helm_core::db::Database>()
        .ok_or_else(|| ToolError::refused("Helm's database is not available."))?;
    let db: &helm_core::db::Database = &db;
    let ch = callers_phone(ctx, db, "nothing was changed")?;
    let now = helm_core::now_ms();
    let (changed, full) = db
        .write(|tx| {
            let mut changed = false;
            for k in &remove {
                changed |= tg_sent::standing_remove(tx, &ch.profile_id, k)?;
            }
            let mut full: Vec<String> = Vec::new();
            for (k, t) in &set {
                if tg_sent::standing_set(tx, &ch.profile_id, k, t, now)? {
                    changed = true;
                } else {
                    full.push(k.clone());
                }
            }
            Ok::<_, rusqlite::Error>((changed, full))
        })
        .map_err(|_| ToolError::refused("The pinned list could not be saved."))?;
    let mut notes: Vec<String> = Vec::new();
    if !full.is_empty() {
        notes.push(format!(
            "not added, the list already has {} lines: {}",
            tg_sent::MAX_STANDING_LINES,
            full.join(", ")
        ));
    }
    if changed {
        let line = ctx.services.get::<LineHandle>();
        if let Some(n) = standing_note(db, line.as_deref(), &ch, now) {
            notes.push(n);
        }
    }
    let lines = db
        .snapshot(|tx| tg_sent::standing_lines(tx, &ch.profile_id))
        .unwrap_or_default();
    let mut answer = json!({
        "lines": lines
            .iter()
            .map(|(k, t)| json!({"key": k, "text": t}))
            .collect::<Vec<_>>(),
    });
    if !notes.is_empty() {
        answer["note"] = json!(notes.join("; "));
    }
    Ok(answer)
}

/// The answer for a send whose words already went to the phone today.
fn repeat_note(earlier: &tg_sent::SentMessage) -> String {
    let at = tg_sent::clock_at(earlier.sent_at);
    match earlier.message_id {
        Some(n) => format!(
            "not sent: the same text went at {at} (message {n}); reply to it with a short line \
             (replyTo) or drop it"
        ),
        None => format!("not sent: the same text went at {at}; drop it, or send something new"),
    }
}

// ---- handing the queue over ----------------------------------------------------------------

/// What goes in front of a row the phone gets without the chat having filtered it.
const UNFILTERED: &str = "(unfiltered)";
/// A batch lists at most this many rows, so one turn can decide all of it; the rest follow on the
/// next look. It stays under [`MAX_DECISIONS`] so every row of a batch can be decided in one call.
const MAX_BATCH_ROWS: usize = 40;
/// Decided rows are cleared from the ledger this often, keeping [`tg_ledger::KEEP_DAYS_MS`] of them.
const PRUNE_EVERY_MS: i64 = 86_400_000;
/// Idle at this PC for this long says nobody is at the keys, whatever the away service makes of it.
const DESK_IDLE_MS: i64 = 10 * 60 * 1000;

/// The end-to-end test hook: in a debug build only, `HELM_TEST_TG_GATE_FALLBACK_MS` shortens both
/// fallback timers to the same length, so a check does not wait five minutes for a fallback.
pub(crate) const TEST_FALLBACK_ENV: &str = "HELM_TEST_TG_GATE_FALLBACK_MS";

/// What [`TEST_FALLBACK_ENV`] stands for: a whole number of milliseconds from 500 up to the longer
/// of the two real timers, in a debug build. Anything else is no override. One value scales both,
/// so it also shortens a question's fallback; that is what the end-to-end check expects.
pub(crate) fn test_fallback_scale(debug: bool, raw: Option<&str>) -> Option<i64> {
    if !debug {
        return None;
    }
    let ms: i64 = raw?.trim().parse().ok()?;
    (500..=tg_ledger::FALLBACK_MESSAGE_MS)
        .contains(&ms)
        .then_some(ms)
}

/// What one look needs from the app, plus what the watcher found. Everything here is a handle the
/// step can use on a blocking thread.
pub(crate) struct StepEnv {
    pub rt: ChatRuntime,
    pub db: Arc<helm_core::db::Database>,
    pub line: Arc<LineHandle>,
    pub sink: Arc<ChatSink>,
    /// Every linked profile's channel, as this look read it.
    pub channels: Vec<Channel>,
    /// Whether the person is away from this PC right now (as the away watcher sees it).
    pub away: bool,
    /// Whether the person has just come back to this PC — away on the watcher's last look and
    /// not now. Held items reach them at that moment, whatever their digest switch says.
    pub came_home: bool,
}

/// The queue watcher's own state: per profile which batch and which digest run are still open,
/// and when the ledger was last cleared. One of these lives in the watcher for the whole session.
#[derive(Default)]
pub(crate) struct GateLoop {
    /// Per profile: the chat a batch went into, and the tokens it had when it was submitted. Once
    /// that turn ends its cost is credited to the tag, so gate work alone never rotates the
    /// conversation.
    open_batch: HashMap<String, (String, u64)>,
    /// Per profile: the ledger row of a digest run whose batch was handed over and still waits
    /// to be decided. While it waits no second digest stacks onto the same items; the entry goes
    /// when that row leaves `pending` (decided, fallen back or pruned).
    open_digest: HashMap<String, String>,
    /// When to clear old decided rows next (0: the first look does it).
    next_prune: i64,
}

impl GateLoop {
    /// One look over every person whose phone is kept behind their Telegram chat (blocking): take
    /// a finished batch's cost off its chat's limit, send unfiltered what nobody decided in time,
    /// hand over what waits, gather held items into a digest when one is due, and clear rows that
    /// went quiet long ago. A line that is down only stops the unfiltered sends; the queue itself
    /// keeps working.
    pub(crate) fn step(&mut self, env: &StepEnv, now: i64) {
        let scale = test_fallback_scale(
            cfg!(debug_assertions),
            std::env::var(TEST_FALLBACK_ENV).ok().as_deref(),
        );
        // A person the hub does not know has no queue behind any chat: rows for them go out the
        // direct way instead (see [`crate::notify`]).
        for ch in env
            .channels
            .iter()
            .filter(|c| c.policy.gate && !c.person.is_empty())
        {
            close_batch(self, env, ch);
            if ch.policy.asked_only {
                drop_unasked(env, ch, now);
            }
            let seen = env.sink.seen.at(&ch.profile_id);
            let quiet = Quiet {
                until: tg_quiet::until(&ch.policy, now),
                seen,
                there: tg_quiet::present(seen, now),
            };
            if env.line.state() == LineState::Online {
                fallback(env, ch, now, scale, &quiet);
            }
            deliver(self, env, ch, now, &quiet);
            digest_look(self, env, ch, now, &quiet);
        }
        prune(self, env, now);
    }
}

/// The quiet hours as one look finds them.
struct Quiet {
    /// When they end; `None` outside them.
    until: Option<i64>,
    /// When they last wrote on Telegram.
    seen: Option<i64>,
    /// Whether the person is on Telegram now.
    there: bool,
}

impl Quiet {
    fn holds(&self, row: &Row) -> bool {
        self.until.is_some() && tg_quiet::holds(row, self.there)
    }
}

/// Credit a handed-over batch's tokens to the tag once its turn is over, so the conversation's own
/// use is what trips the chat's limits. A tag that no longer names that chat (a roll over, a new
/// day) has nothing left to credit: the entry just goes.
fn close_batch(gate: &mut GateLoop, env: &StepEnv, ch: &Channel) {
    let Some((chat, at_submit)) = gate.open_batch.get(&ch.profile_id).cloned() else {
        return;
    };
    if env
        .db
        .snapshot(|tx| helm_chats::finished::holds_turn(tx, &chat))
        .unwrap_or(true)
    {
        return;
    }
    if let Some(mut tag) = telegram::load_tag(&ch.paths.tag) {
        if tag.chat_id == chat {
            if let Some(f) = sink::chat_facts(&env.db, &chat) {
                let used = f.tokens.saturating_sub(at_submit);
                if used > 0 {
                    tag.gate_tokens = tag.gate_tokens.saturating_add(used);
                    if let Err(e) = telegram::save_tag(&ch.paths.tag, Some(&tag)) {
                        log::warn!("relay: a batch's tokens could not be credited: {e}");
                    }
                }
            }
        }
    }
    gate.open_batch.remove(&ch.profile_id);
}

/// For a person who gets only what was asked for: close every waiting row nobody asked for, such
/// as what was queued before their switch went on, so neither their Telegram chat nor the
/// unfiltered fallback puts it on the phone.
fn drop_unasked(env: &StepEnv, ch: &Channel, now: i64) {
    let rows = env
        .db
        .snapshot(|tx| tg_ledger::rows(tx, &ch.profile_id, &[State::Pending, State::Held]))
        .unwrap_or_default();
    for row in rows.iter().filter(|r| !r.wanted()) {
        let why = Some("nobody asked for it");
        match env
            .db
            .write(|tx| tg_ledger::decide(tx, &row.id, State::Dropped, None, why, None, now))
        {
            Ok(_) => {
                if let Some(id) = &row.ask_id {
                    env.sink.asks.unsent(id);
                }
            }
            Err(e) => log::warn!("relay: a Telegram row nobody asked for could not be closed: {e}"),
        }
    }
}

/// Whether this row is due for the unfiltered fallback. Anything still waiting gets its turn; a
/// question or approval kept back by the hourly limit is included as well, because a held question
/// must never be lost — only a message or alert the chat chose to hold waits for the digest. The
/// wait counts from `since` ([`tg_ledger::fallback_due`]).
fn falls_back(row: &Row, since: i64, now: i64, scale: Option<i64>) -> bool {
    match row.state {
        State::Pending => tg_ledger::fallback_due(row, since, now, scale),
        State::Held if matches!(row.kind, Kind::Ask | Kind::Approval) => {
            let limit = scale.unwrap_or(tg_ledger::FALLBACK_ASK_MS);
            now - since >= limit
        }
        _ => false,
    }
}

/// Send what nobody decided in time to the phone as it came, marking the row so nothing sends it
/// twice. Questions go through with their buttons — they always reach the person — and a question
/// whose buttons are gone (a restart closed them) goes through as a plain message; an approval
/// whose card is gone is closed, since its watcher asks again afresh. What the quiet hours hold
/// waits, and several messages due at once go as one.
fn fallback(env: &StepEnv, ch: &Channel, now: i64, scale: Option<i64>, quiet: &Quiet) {
    let rows = match env
        .db
        .snapshot(|tx| tg_ledger::rows(tx, &ch.profile_id, &[State::Pending, State::Held]))
    {
        Ok(rows) => rows,
        Err(e) => {
            log::warn!("relay: the Telegram queue could not be read for its fallback: {e}");
            return;
        }
    };
    let due = |r: &&Row| {
        // What the quiet hours never hold keeps its usual wait. A question they held may go once
        // the person is there: its wait starts then, so their chat can word it first.
        let since = if !tg_quiet::holds(r, false) {
            r.created_at
        } else if quiet.until.is_some() {
            r.created_at.max(quiet.seen.unwrap_or(r.created_at))
        } else {
            tg_quiet::waiting_since(&ch.policy, r.created_at)
        };
        !quiet.holds(r) && falls_back(r, since, now, scale)
    };
    let (news, rest): (Vec<&Row>, Vec<&Row>) = rows
        .iter()
        .filter(due)
        .partition(|r| matches!(r.kind, Kind::Message | Kind::Alert));
    if news.len() > 1 {
        fallback_news(env, ch, &news, now);
    } else {
        fallback_each(env, ch, &news, now);
    }
    fallback_each(env, ch, &rest, now);
}

/// Several messages or alerts whose wait ran out, as one message with a line for each.
fn fallback_news(env: &StepEnv, ch: &Channel, rows: &[&Row], now: i64) {
    let _sending = SENDING.lock().unwrap_or_else(|p| p.into_inner());
    let mut text = UNFILTERED.to_owned();
    let mut going: Vec<&Row> = Vec::new();
    for row in rows {
        let open = env.db.snapshot(|tx| tg_ledger::state_of(tx, &row.id));
        if !matches!(open, Ok(Some(State::Pending | State::Held))) {
            continue;
        }
        let line = format!("\n\u{2022} {}", row.text.trim());
        // What does not fit goes with the next look.
        if !going.is_empty() && text.chars().count() + line.chars().count() > MAX_JOINED {
            break;
        }
        text.push_str(&line);
        going.push(row);
    }
    if going.is_empty() {
        return;
    }
    if !notify::PHONE.take(&ch.profile_id, now) {
        let why = Some("the hourly limit for the phone is reached");
        for row in going {
            mark(&env.db, &row.id, State::Held, None, why, now);
        }
        return;
    }
    if !env.line.telegram_notify(&ch.person, &text) {
        log::warn!("relay: undecided Telegram messages could not be sent unfiltered");
        return;
    }
    let wrote = env.db.write(|tx| {
        for row in &going {
            tg_ledger::decide(tx, &row.id, State::Fallback, Some(&text), None, None, now)?;
        }
        let kind = SentKind::Message;
        // The words inside the joined text, so a later send of one of them reads as the repeat.
        let parts: Vec<&str> = going.iter().map(|r| r.text.trim()).collect();
        tg_sent::record_joined(tx, &ch.profile_id, None, kind, &text, &parts, false, now)
    });
    if let Err(e) = wrote {
        log::warn!("relay: an unfiltered Telegram send could not be marked: {e}");
    }
    notify::record_sent(Some(&env.rt), ch, "Helm", &text, None, None);
}

/// Send each of these rows to the phone as it came.
fn fallback_each(env: &StepEnv, ch: &Channel, rows: &[&Row], now: i64) {
    for row in rows {
        // The rows were read before this loop; one may have been decided since, by the chat's
        // decide tool running on another thread. Re-read it under the one-sender lock: whatever
        // has already gone out or been settled here is passed by, not sent again.
        let _sending = SENDING.lock().unwrap_or_else(|p| p.into_inner());
        let open = env
            .db
            .snapshot(|tx| tg_ledger::state_of(tx, &row.id))
            .ok()
            .flatten();
        if !matches!(open, Some(State::Pending) | Some(State::Held)) {
            continue;
        }
        if row.kind == Kind::Digest {
            // Its text is the list of what it carried; see its own path below.
            fallback_digest(env, ch, row, now);
            continue;
        }
        // The row's own words, with no chat title in front: a title is a chat's name, which
        // means nothing on the phone.
        let text = format!("{UNFILTERED} {}", row.text.trim());
        if matches!(row.kind, Kind::Ask | Kind::Approval) {
            let Some(ask_id) = row.ask_id.as_deref() else {
                // A question with no buttons to send: say what it asked instead of losing it.
                fallback_message(env, ch, row, &text, now);
                continue;
            };
            if !env.sink.asks.is_open(ask_id) {
                if row.kind == Kind::Ask {
                    // A restart closed its question: the person must still see what it asked, so
                    // it goes as a plain message rather than being lost.
                    fallback_message(env, ch, row, &text, now);
                } else if let Err(e) = env.db.write(|tx| {
                    tg_ledger::decide(
                        tx,
                        &row.id,
                        State::Dropped,
                        None,
                        Some("no longer open"),
                        None,
                        now,
                    )
                }) {
                    log::warn!("relay: an answered Telegram approval could not be closed: {e}");
                }
                continue;
            }
            // The buttons stay open here so the next look can put them up again: forgetting them
            // would close the very prompt this row exists to keep in front of the person.
            if !env
                .line
                .telegram_ask(&ch.person, ask_id, &text, &row.options)
            {
                log::warn!("relay: a queued Telegram question could not be sent unfiltered");
                continue;
            }
            mark_fallback(env, ch, row, &text, &format!("asked: {}", row.text), now);
        } else {
            fallback_message(env, ch, row, &text, now);
        }
    }
}

/// A message or alert whose wait ran out. Past the hourly limit for the phone it is kept back for
/// the digest instead of pushed through; a line that dropped leaves it waiting to be tried again.
fn fallback_message(env: &StepEnv, ch: &Channel, row: &Row, text: &str, now: i64) {
    if !notify::PHONE.take(&ch.profile_id, now) {
        let _ = env.db.write(|tx| {
            tg_ledger::decide(
                tx,
                &row.id,
                State::Held,
                None,
                Some("the hourly limit for the phone is reached"),
                None,
                now,
            )
        });
        return;
    }
    if !env.line.telegram_notify(&ch.person, text) {
        log::warn!("relay: an undecided Telegram message could not be sent unfiltered");
        return;
    }
    mark_fallback(env, ch, row, text, &row.text, now);
}

/// The row went to the phone as it came: mark it, note it among what the phone shows (with no
/// number, so never editable), and write it into the Telegram chat so a reply to it there makes
/// sense.
fn mark_fallback(env: &StepEnv, ch: &Channel, row: &Row, sent: &str, note: &str, now: i64) {
    if let Err(e) = env.db.write(|tx| {
        tg_ledger::decide(tx, &row.id, State::Fallback, Some(sent), None, None, now)?;
        tg_sent::record_sent(
            tx,
            &ch.profile_id,
            None,
            SentKind::Message,
            sent,
            false,
            now,
        )
    }) {
        log::warn!("relay: an unfiltered Telegram send could not be marked: {e}");
    }
    let from = if row.from_title.trim().is_empty() {
        "Helm"
    } else {
        row.from_title.trim()
    };
    notify::record_sent(Some(&env.rt), ch, from, note, None, None);
}

/// Hand what waits to the person's Telegram chat as one message it decides with the gate tool. A
/// conversation the person is having on their phone comes first; a fresh chat is handed everything
/// still open, so nothing stays behind in an archived one.
fn deliver(gate: &mut GateLoop, env: &StepEnv, ch: &Channel, now: i64, quiet: &Quiet) {
    if let Some(tag) = ch.tg_chat.as_deref() {
        // The person wrote to Helm from their phone and that exchange is still going: wait.
        if env.sink.exchange_open(tag) {
            return;
        }
        // Its own last batch is still being worked through: one at a time.
        if env
            .db
            .snapshot(|tx| helm_chats::finished::holds_turn(tx, tag))
            .unwrap_or(true)
        {
            return;
        }
    }
    let all = match env
        .db
        .snapshot(|tx| tg_ledger::undelivered(tx, &ch.profile_id))
    {
        Ok(rows) => rows,
        Err(e) => {
            log::warn!("relay: the Telegram queue could not be read for its batch: {e}");
            return;
        }
    };
    // News is handed over in the quiet hours too, since some of it may be urgent. A question can
    // only be sent, so it stays here until it may be.
    let all: Vec<Row> = all
        .into_iter()
        .filter(|r| !(matches!(r.kind, Kind::Ask | Kind::Approval) && quiet.holds(r)))
        .collect();
    if all.is_empty() || !tg_ledger::flush_due(&all, now) {
        return;
    }
    let c = match env.sink.ctx(Some(&ch.person)) {
        Ok(c) => c,
        Err(e) => {
            log::warn!("relay: a Telegram batch had no delivery context: {e}");
            return;
        }
    };
    // The queue belongs to this profile's chat. A person not linked to the hub has no channel of
    // their own here, and the fallback carries their rows meanwhile.
    if c.profile_id != ch.profile_id {
        log::warn!("relay: a Telegram queue had no channel for its profile; its rows wait");
        return;
    }
    let (chat, created) = match sink::gate_chat(&c, now) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("relay: the Telegram chat for a batch could not be opened: {e}");
            return;
        }
    };
    let listed: Vec<Row> = all.iter().take(MAX_BATCH_ROWS).cloned().collect();
    let handover: Vec<Row> = if created {
        // Everything this chat's turn is not about: what was already handed to the old one, and
        // what waits beyond this batch. A row this batch leaves out stays unlisted, so the next
        // look hands it over on its own.
        let shown: HashSet<&str> = all.iter().map(|r| r.id.as_str()).collect();
        env.db
            .snapshot(|tx| tg_ledger::rows(tx, &ch.profile_id, &[State::Pending, State::Held]))
            .unwrap_or_default()
            .into_iter()
            .filter(|r| !shown.contains(r.id.as_str()) && !quiet.holds(r))
            .collect()
    } else {
        Vec::new()
    };
    let presence = presence_line(
        env.away,
        env.sink.seen.at(&ch.profile_id),
        helm_afk::signals::idle_secs(),
        now,
    );
    // What is already on the phone, so the chat can edit or answer it instead of repeating it.
    let hub_edits = env.line.has_feature(FEATURE_TG_MESSAGE);
    let on_phone = env
        .db
        .snapshot(|tx| tg_sent::on_phone(tx, &ch.profile_id, now, hub_edits))
        .unwrap_or_default();
    let standing = env
        .db
        .snapshot(|tx| tg_sent::standing_lines(tx, &ch.profile_id))
        .unwrap_or_default();
    let presence = match quiet.until {
        Some(until) => format!("{presence} {}", tg_quiet::line(until)),
        None => presence,
    };
    let text = batch_text(
        &listed,
        &presence,
        &clock(),
        &handover,
        &on_phone,
        &standing,
    );
    let sid = telegram::submission_id(&format!("tg-gate/{}/{}", ch.profile_id, listed[0].id));
    if let Err(e) = host_send(
        &c.rt,
        HostSend {
            chat_id: &chat,
            submission_id: &sid,
            text: &text,
            origin: SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    ) {
        log::warn!(
            "relay: a Telegram batch could not be handed over: {}",
            e.message
        );
        return;
    }
    let mut ids: Vec<String> = listed.iter().map(|r| r.id.clone()).collect();
    ids.extend(handover.iter().map(|r| r.id.clone()));
    if let Err(e) = env.db.write(|tx| tg_ledger::mark_delivered(tx, &ids, now)) {
        log::warn!("relay: a handed-over Telegram batch could not be marked: {e}");
    }
    let tokens = sink::chat_facts(&env.db, &chat)
        .map(|f| f.tokens)
        .unwrap_or(0);
    gate.open_batch
        .insert(ch.profile_id.clone(), (chat, tokens));
}

// ---- digests -------------------------------------------------------------------------------

/// One look at what is being held: retire a finished digest run, and start a new one when it is
/// due — at the hour the person chose if their digest switch is on, or the moment they came back
/// to this PC whatever that switch says. What the quiet hours held goes as a batch of its own as
/// soon as they end, and in them coming back to the PC sends nothing.
fn digest_look(gate: &mut GateLoop, env: &StepEnv, ch: &Channel, now: i64, quiet: &Quiet) {
    if let Some(id) = gate.open_digest.get(&ch.profile_id).cloned() {
        let still_open = env
            .db
            .snapshot(|tx| tg_ledger::state_of(tx, &id))
            .ok()
            .flatten()
            == Some(State::Pending);
        if still_open {
            return;
        }
        gate.open_digest.remove(&ch.profile_id);
    }
    let day = ch.policy.digest.then(|| due_day(env, ch, now)).flatten();
    if day.is_some() || (env.came_home && quiet.until.is_none()) {
        submit_digest(gate, env, ch, now, day.as_deref(), false);
    } else if quiet.until.is_none() {
        submit_digest(gate, env, ch, now, None, true);
    }
}

/// Has this PC's local clock reached today's digest time, with the day not stamped yet? Answers
/// the local day a run should stamp; `None` when nothing is due.
fn due_day(env: &StepEnv, ch: &Channel, now: i64) -> Option<String> {
    let off = Local
        .timestamp_millis_opt(now)
        .single()?
        .offset()
        .local_minus_utc() as i64;
    let today = tg_ledger::local_day(now, off)?;
    let sent_today = env
        .db
        .snapshot(|tx| tg_ledger::digest_sent_on(tx, &ch.profile_id, &today))
        .unwrap_or(true);
    tg_ledger::digest_due(now, off, &ch.policy.digest_at, sent_today)
}

/// Hand the rows the person's chat has been holding over as one digest batch: a ledger row of its
/// own, every held row tied to it so that one `send` on that row carries them all ([`mark_sent`]),
/// and the batch message. A day name stamps the scheduled run so the same day never digests
/// twice; a return-to-the-keys run stamps nothing. If the hand-over fails its row still waits:
/// five minutes later it sends the held list unfiltered, so nothing is lost. `overnight` takes
/// only what the quiet hours held; without it a run takes everything.
fn submit_digest(
    gate: &mut GateLoop,
    env: &StepEnv,
    ch: &Channel,
    now: i64,
    day: Option<&str>,
    overnight: bool,
) {
    // A digest interrupts a phone exchange no more than an ordinary batch does.
    if let Some(tag) = ch.tg_chat.as_deref() {
        if env.sink.exchange_open(tag) {
            return;
        }
        if env
            .db
            .snapshot(|tx| helm_chats::finished::holds_turn(tx, tag))
            .unwrap_or(true)
        {
            return;
        }
    }
    let held = match env
        .db
        .snapshot(|tx| tg_ledger::rows(tx, &ch.profile_id, &[State::Held]))
    {
        Ok(rows) => rows,
        Err(e) => {
            log::warn!("relay: the Telegram digest could not read what was held: {e}");
            return;
        }
    };
    let held: Vec<Row> = held
        .into_iter()
        .filter(|r| !overnight || r.reason.as_deref() == Some(tg_quiet::HELD))
        .collect();
    if held.is_empty() {
        return;
    }
    let own = format!("A digest of {} held items.", held.len());
    let ids: Vec<String> = held.iter().map(|r| r.id.clone()).collect();
    let digest_id = match env.db.write(|tx| {
        let id = tg_ledger::insert(
            tx,
            &tg_ledger::NewRow {
                profile_id: &ch.profile_id,
                from_chat_id: "",
                from_title: "Helm",
                kind: Kind::Digest,
                text: &own,
                options: &[],
                ask_id: None,
                asked: None,
            },
            now,
        )?;
        tg_ledger::link_digest(tx, &ids, &id)?;
        Ok::<_, rusqlite::Error>(id)
    }) {
        Ok(id) => id,
        Err(e) => {
            log::warn!("relay: a Telegram digest could not open its ledger row: {e}");
            return;
        }
    };
    // This run is now the open one — even if the hand-over below fails, its row will carry the
    // list out on the fallback.
    gate.open_digest
        .insert(ch.profile_id.clone(), digest_id.clone());
    let c = match env.sink.ctx(Some(&ch.person)) {
        Ok(c) => c,
        Err(e) => {
            log::warn!("relay: a Telegram digest had no delivery context: {e}");
            return;
        }
    };
    if c.profile_id != ch.profile_id {
        log::warn!("relay: a Telegram digest had no channel for its profile; its items wait");
        return;
    }
    let (chat, _created) = match sink::gate_chat(&c, now) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("relay: the Telegram chat for a digest could not be opened: {e}");
            return;
        }
    };
    let presence = presence_line(
        env.away,
        env.sink.seen.at(&ch.profile_id),
        helm_afk::signals::idle_secs(),
        now,
    );
    let text = digest_batch_text(&held, &digest_id, &presence, &clock());
    let sid = telegram::submission_id(&format!("tg-digest/{}/{}", ch.profile_id, digest_id));
    if let Err(e) = host_send(
        &c.rt,
        HostSend {
            chat_id: &chat,
            submission_id: &sid,
            text: &text,
            origin: SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    ) {
        log::warn!(
            "relay: a Telegram digest could not be handed over: {}",
            e.message
        );
        return;
    }
    if let Err(e) = env.db.write(|tx| {
        tg_ledger::mark_delivered(tx, std::slice::from_ref(&digest_id), now)?;
        if let Some(d) = day {
            tg_ledger::note_digest_day(tx, &ch.profile_id, d, now)?;
        }
        Ok::<_, rusqlite::Error>(())
    }) {
        log::warn!("relay: a handed-over Telegram digest could not be marked: {e}");
    }
    // Its turn costs the tag no more than any other batch's.
    let tokens = sink::chat_facts(&env.db, &chat)
        .map(|f| f.tokens)
        .unwrap_or(0);
    gate.open_batch
        .insert(ch.profile_id.clone(), (chat, tokens));
}

/// What a digest batch reads as: the same header an ordinary batch carries, then the items that
/// were held and the one row whose single send is meant to cover them.
pub(crate) fn digest_batch_text(
    held: &[Row],
    digest_id: &str,
    presence: &str,
    clock: &str,
) -> String {
    let mut out = format!(
        "{BATCH_MARK} Not from the person. Decide every row with app_telegram_gate, then end the turn with no reply.\n\
         Now {clock}. {presence}\n\
         These items were held for the person today. Answer with one send on row {digest_id} \
         covering them, and drop any that no longer matter.\n"
    );
    let mut n = 0usize;
    for r in held {
        n += 1;
        out.push_str(&row_line(n, r));
        out.push('\n');
    }
    out.trim_end().to_owned()
}

/// A digest nobody decided goes to the phone as a list of what is still held — one line per item
/// — and every row it carried is marked with it, so nothing tells them again. If its items were
/// each decided meanwhile the digest only closes; if the send could not go out the digest stays
/// due and this look tries again.
fn fallback_digest(env: &StepEnv, ch: &Channel, row: &Row, now: i64) {
    let covered = match env.db.snapshot(|tx| tg_ledger::rows_in_digest(tx, &row.id)) {
        Ok(rows) => rows,
        Err(e) => {
            log::warn!("relay: a Telegram digest could not read the items it carried: {e}");
            return;
        }
    };
    let open: Vec<&Row> = covered.iter().filter(|r| r.state == State::Held).collect();
    if open.is_empty() {
        // Everything on its list was told or dropped on the chat's own say-so already.
        mark(
            &env.db,
            &row.id,
            State::Dropped,
            None,
            Some("its items were each decided already"),
            now,
        );
        return;
    }
    let mut text = format!("{UNFILTERED} Held for you today:");
    for r in &open {
        let from = if r.from_title.trim().is_empty() {
            "a Helm chat"
        } else {
            r.from_title.trim()
        };
        text.push_str(&format!("\n• {from}: {}", r.flat_text()));
    }
    if !env.line.telegram_notify(&ch.person, &text) {
        log::warn!("relay: a queued Telegram digest could not be sent unfiltered");
        return;
    }
    let wrote = env
        .db
        .write(|tx| {
            tg_ledger::decide(tx, &row.id, State::Fallback, Some(&text), None, None, now)?;
            for r in &open {
                tg_ledger::decide(tx, &r.id, State::Fallback, Some(&text), None, None, now)?;
            }
            // The words inside the joined text, so a later send of one of them reads as the
            // repeat it is.
            let parts: Vec<&str> = open.iter().map(|r| r.text.trim()).collect();
            tg_sent::record_joined(
                tx,
                &ch.profile_id,
                None,
                SentKind::Message,
                &text,
                &parts,
                false,
                now,
            )
        })
        .is_ok();
    if !wrote {
        // The phone has it; the ledger still shows it open and may send it again.
        log::warn!("relay: a sent Telegram digest could not be marked");
    }
    let from = if row.from_title.trim().is_empty() {
        "Helm"
    } else {
        row.from_title.trim()
    };
    notify::record_sent(Some(&env.rt), ch, from, &text, None, None);
}

/// How long ago `at` was, in words a person would read: minutes within an hour, hours past it.
fn span_text(now: i64, at: i64) -> String {
    let mins = ((now - at) / 60_000).max(0);
    if mins < 1 {
        return "under a minute".to_owned();
    }
    if mins < 60 {
        return format!("{mins} min");
    }
    let (h, m) = (mins / 60, mins % 60);
    if m == 0 {
        format!("{h} h")
    } else {
        format!("{h} h {m} min")
    }
}

/// What the batch says about where the person is: away from this PC, at it, or unknown — and when
/// they last showed up over Telegram. The same signals the ask routing reads.
pub(crate) fn presence_line(
    away: bool,
    telegram_at: Option<i64>,
    idle_secs: Option<u64>,
    now: i64,
) -> String {
    let desk = idle_secs.map(|s| now - (s as i64) * 1000);
    let mut parts: Vec<String> = Vec::new();
    if away {
        parts.push("The person is away".to_owned());
    } else if let Some(d) = desk {
        if now - d >= DESK_IDLE_MS {
            parts.push(format!(
                "This PC has been untouched for {}",
                span_text(now, d)
            ));
        } else {
            parts.push("The person is at this PC".to_owned());
        }
    } else {
        parts.push("Helm cannot tell where the person is".to_owned());
    }
    if let Some(at) = telegram_at {
        parts.push(format!("last on Telegram {} ago", span_text(now, at)));
    }
    format!("{}.", parts.join("; "))
}

/// The local clock the batch names, `HH:MM`.
fn clock() -> String {
    chrono::Local::now().format("%H:%M").to_string()
}

/// One row as the chat reads it: its number and id, what kind it is, who it came from, what it
/// says (in one line), and a question's option labels.
fn row_line(n: usize, r: &Row) -> String {
    let flat = r.flat_text();
    let from = if r.from_title.trim().is_empty() {
        "a Helm chat"
    } else {
        r.from_title.trim()
    };
    let kind = match r.kind {
        Kind::Message => "message",
        Kind::Ask => "question",
        Kind::Approval => "approval",
        Kind::Alert => "alert",
        Kind::Digest => "digest",
    };
    let mut line = format!("{n}. id {} · {kind} from \"{from}\": {flat}", r.id);
    if !r.options.is_empty() {
        line.push_str(&format!(" · options: {}", r.options.join(" | ")));
    }
    if let Some(asked) = &r.asked {
        let asked = asked.split_whitespace().collect::<Vec<_>>().join(" ");
        line.push_str(&format!(" · asked for by {asked}"));
    }
    line
}

/// The longest stretch of an earlier message a batch quotes.
const ON_PHONE_QUOTE: usize = 160;

/// One message already on the phone as the chat reads it: its number (the one to edit or reply
/// to), when it went, its words on one line, and whether the person wrote since.
fn on_phone_line(o: &OnPhone) -> String {
    let flat = o.msg.text.split_whitespace().collect::<Vec<_>>().join(" ");
    let quote = if flat.chars().count() > ON_PHONE_QUOTE {
        let cut: String = flat.chars().take(ON_PHONE_QUOTE - 1).collect();
        format!("{}\u{2026}", cut.trim_end())
    } else {
        flat
    };
    let what = match o.msg.message_id {
        Some(n) => format!("message {n}"),
        None => "a message with no number".to_owned(),
    };
    let replied = if o.msg.replied_at.is_some() {
        "replied since"
    } else {
        "no reply since"
    };
    let mut line = format!("{what} \u{b7} {} \u{b7} \"{quote}\" \u{b7} {replied}", o.at);
    if o.can_edit {
        line.push_str(" \u{b7} can edit");
    }
    line
}

/// The message a batch of rows is handed over as. `presence` and `clock` come from the look;
/// `handover` is what a chat that has just opened inherits from the one before it; `on_phone` is
/// what Helm sent the person lately, oldest first; `standing` is the lines on their standing
/// message as (key, line).
pub(crate) fn batch_text(
    rows: &[Row],
    presence: &str,
    clock: &str,
    handover: &[Row],
    on_phone: &[OnPhone],
    standing: &[(String, String)],
) -> String {
    let mut out = format!(
        "{BATCH_MARK} Not from the person. Decide every row with app_telegram_gate, then end the turn with no reply.\n\
         Now {clock}. {presence}\n"
    );
    let mut n = 0usize;
    for r in rows {
        n += 1;
        out.push_str(&row_line(n, r));
        out.push('\n');
    }
    if !handover.is_empty() {
        out.push('\n');
        out.push_str("Carried over from the previous Telegram chat — decide these too:\n");
        for r in handover {
            n += 1;
            out.push_str(&row_line(n, r));
            out.push('\n');
        }
    }
    if !on_phone.is_empty() {
        out.push('\n');
        out.push_str("Already on the phone (newest last):\n");
        for o in on_phone {
            out.push_str(&on_phone_line(o));
            out.push('\n');
        }
    }
    if !standing.is_empty() {
        out.push('\n');
        out.push_str("On the pinned list (key: line):\n");
        for (key, line) in standing {
            out.push_str(&format!("{key}: {line}\n"));
        }
    }
    out.trim_end().to_owned()
}

/// Old decided rows go once a day: the ledger keeps its recent history for the chat to look back
/// on without growing forever. The first look after Helm starts clears them.
fn prune(gate: &mut GateLoop, env: &StepEnv, now: i64) {
    if now < gate.next_prune {
        return;
    }
    gate.next_prune = now + PRUNE_EVERY_MS;
    if let Err(e) = env.db.write(|tx| {
        tg_ledger::prune(tx, now - tg_ledger::KEEP_DAYS_MS)?;
        tg_sent::prune(tx, now - tg_sent::KEEP_MS)
    }) {
        log::warn!("relay: old Telegram queue rows could not be cleared: {e}");
    }
}

/// The gatekeeper's tool.
pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.blocking(
        ToolSpec::write(
            "app_telegram_gate",
            "Decide what the items queued for this person on Telegram do, one entry per row id: \
             send (reaches the phone now; text reworded, 2000 characters at most, and options \
             only for questions — exactly as many labels as the question has, each 40 characters \
             at most, so a tap still answers the original choice), edit (messageId and text: the \
             whole new text of the message on the phone that the batch marks can edit; it makes \
             no sound and does not count toward the hourly limit), standing (key and text: one \
             line, at most 200 characters, on the pinned list of what needs a look soon; key is \
             1-40 characters of a-z, 0-9 and -, and the same key replaces its line), hold (kept \
             back for the digest) or drop (a one-line reason is required). A send may carry \
             replyTo, the number of a message already on the phone: the new message answers it \
             and pings. \
             urgent: true marks a send that needs them today: it arrives with a warning mark and \
             its first line stands out. The same text twice within a day is refused. Questions \
             and approvals are always sent as they are, never held, dropped, edited, pinned, \
             urgent or replies. A row already decided answers not open and changes nothing. \
             Sends past 30 an hour go to held instead of reaching the phone. Plain sends of one \
             call arrive as one message, in the order given, so decide a whole batch in one call. \
             In the person's quiet hours a send that is not urgent and that nobody asked for is \
             held, and comes back when they end. Answers {results: \
             [{id, state, note, messageId}], standing} (messageId: the new message's number, \
             when the hub gave one; standing: why the pinned list on the phone was not updated, \
             when it was not). Only this person's Telegram chat may call it.",
            json!({
                "type": "object",
                "properties": {
                    "decisions": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_DECISIONS as u64,
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string", "minLength": 1, "maxLength": MAX_ID },
                                "action": { "enum": ["send", "edit", "standing", "hold", "drop"] },
                                "text": { "type": "string", "maxLength": MAX_DECISION_TEXT },
                                "options": {
                                    "type": "array",
                                    "items": { "type": "string", "minLength": 1, "maxLength": MAX_OPTION }
                                },
                                "reason": { "type": "string", "maxLength": MAX_REASON },
                                "messageId": { "type": "integer", "minimum": 1 },
                                "replyTo": { "type": "integer", "minimum": 1 },
                                "urgent": { "type": "boolean" },
                                "key": {
                                    "type": "string",
                                    "minLength": 1,
                                    "maxLength": tg_sent::MAX_STANDING_KEY
                                }
                            },
                            "required": ["id", "action"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["decisions"],
                "additionalProperties": false
            }),
        )
        // A send or edit waits on the hub for up to 15 seconds; a call carrying several must not
        // be cut off halfway through.
        .timeout_ms(60_000),
        decide,
    );
    r.blocking(
        ToolSpec::write(
            "app_telegram_standing",
            "Change the pinned list on this person's phone: one message, sent silently, pinned \
             and edited in place, that lists what needs a look soon, one short line per topic. \
             set: [{key, text}] puts lines on it (key: 1-40 characters of a-z, 0-9 and -, naming \
             the topic; text: one line, at most 200 characters, in plain words; the same key \
             replaces its line). remove: [key] takes lines off, for example once the thing is \
             dealt with. When the last line goes the message is removed. At most 20 lines. \
             Answers {lines: [{key, text}], note} (note: anything not done, such as a hub that \
             cannot pin messages; the lines are kept either way). Only this person's Telegram \
             chat may call it.",
            json!({
                "type": "object",
                "properties": {
                    "set": {
                        "type": "array",
                        "maxItems": tg_sent::MAX_STANDING_LINES as u64,
                        "items": {
                            "type": "object",
                            "properties": {
                                "key": {
                                    "type": "string",
                                    "minLength": 1,
                                    "maxLength": tg_sent::MAX_STANDING_KEY
                                },
                                "text": {
                                    "type": "string",
                                    "minLength": 1,
                                    "maxLength": tg_sent::MAX_STANDING_LINE
                                }
                            },
                            "required": ["key", "text"],
                            "additionalProperties": false
                        }
                    },
                    "remove": {
                        "type": "array",
                        "items": { "type": "string", "minLength": 1 }
                    }
                },
                "additionalProperties": false
            }),
        )
        // Bringing the phone up to date may take a send, a pin and a delete on the hub.
        .timeout_ms(60_000),
        standing,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: Kind, text: &str, options: &[&str], digest_id: Option<&str>) -> Row {
        Row {
            id: "r1".into(),
            profile_id: "p".into(),
            from_chat_id: "c1".into(),
            from_title: "Report chat".into(),
            kind,
            text: text.into(),
            options: options.iter().map(|s| s.to_string()).collect(),
            ask_id: matches!(kind, Kind::Ask | Kind::Approval).then(|| "a1".to_owned()),
            created_at: 0,
            state: State::Pending,
            delivered_at: None,
            decided_at: None,
            sent_text: None,
            reason: None,
            digest_id: digest_id.map(str::to_owned),
            asked: None,
        }
    }

    fn d(
        choice: Choice,
        text: Option<&str>,
        options: Option<&[&str]>,
        reason: Option<&str>,
    ) -> Decision {
        Decision {
            id: "r1".into(),
            choice,
            text: text.map(str::to_owned),
            options: options.map(|o| o.iter().map(|s| s.to_string()).collect()),
            reason: reason.map(str::to_owned),
            message_id: None,
            reply_to: None,
            urgent: false,
            key: None,
        }
    }

    impl Decision {
        fn of_message(mut self, n: i64) -> Self {
            self.message_id = Some(n);
            self
        }
        fn replying_to(mut self, n: i64) -> Self {
            self.reply_to = Some(n);
            self
        }
        fn urgent(mut self) -> Self {
            self.urgent = true;
            self
        }
        fn under(mut self, key: &str) -> Self {
            self.key = Some(key.to_owned());
            self
        }
    }

    fn shown(a: &Action) -> String {
        match a {
            Action::Send {
                text,
                options,
                reply_to,
                urgent,
            } => {
                let mut s = format!("send|{text}|{}", options.join(","));
                if let Some(r) = reply_to {
                    s.push_str(&format!("|reply to {r}"));
                }
                if *urgent {
                    s.push_str("|urgent");
                }
                s
            }
            Action::Edit { message_id, text } => format!("edit|{message_id}|{text}"),
            Action::Standing { key, text } => format!("standing|{key}|{text}"),
            Action::Hold => "hold".into(),
            Action::Drop { reason } => format!("drop|{reason}"),
        }
    }

    const ALWAYS_SENT: &str =
        "questions and approvals are always sent: send is the only decision allowed.";

    #[test]
    fn a_gate_decision_sends_holds_or_drops_and_keeps_asks_whole() {
        // (what it checks, row, decision, expected action text or refusal)
        let cases: Vec<(&str, Row, Decision, Result<String, String>)> =
            vec![
            (
                "a message sent unworded keeps its own words",
                row(Kind::Message, "The build finished.", &[], None),
                d(Choice::Send, None, None, None),
                Ok("send|The build finished.|".into()),
            ),
            (
                "a message sent reworded carries the new words",
                row(Kind::Message, "Long original words.", &[], None),
                d(Choice::Send, Some("The build passed."), None, None),
                Ok("send|The build passed.|".into()),
            ),
            (
                "an alert can be held for the digest",
                row(Kind::Alert, "While you're away: x", &[], None),
                d(Choice::Hold, None, None, None),
                Ok("hold".into()),
            ),
            (
                "a drop needs its reason",
                row(Kind::Message, "Repeat of yesterday.", &[], None),
                d(Choice::Drop, None, None, Some("already discussed here")),
                Ok("drop|already discussed here".into()),
            ),
            (
                "a drop without a reason is refused",
                row(Kind::Message, "x", &[], None),
                d(Choice::Drop, None, None, None),
                Err("drop needs a one-line reason.".into()),
            ),
            (
                "a question cannot be held",
                row(Kind::Ask, "Deploy now?", &["Yes", "No"], None),
                d(Choice::Hold, None, None, None),
                Err(ALWAYS_SENT.into()),
            ),
            (
                "an approval cannot be dropped",
                row(Kind::Approval, "Waiting for an approval", &["Allow"], None),
                d(Choice::Drop, None, None, Some("noise")),
                Err(ALWAYS_SENT.into()),
            ),
            (
                "a question with a changed label count is refused",
                row(Kind::Ask, "Which colour?", &["Red", "Blue"], None),
                d(Choice::Send, Some("Pick a colour."), Some(&["Red", "Blue", "Green"][..]), None),
                Err(
                    "the question has 2 options; send exactly that many labels, reworded in the \
                     same order (this decision sent 3)."
                        .into(),
                ),
            ),
            (
                "a question with reworded labels of the right count is accepted",
                row(Kind::Ask, "Deploy now?", &["Yes", "No"], None),
                d(
                    Choice::Send,
                    Some("Ship it?"),
                    Some(&["Go ahead", "Cancel"][..]),
                    None,
                ),
                Ok("send|Ship it?|Go ahead,Cancel".into()),
            ),
            (
                "a question sent unworded keeps the original text and labels",
                row(Kind::Ask, "Deploy now?", &["Yes", "No"], None),
                d(Choice::Send, None, None, None),
                Ok("send|Deploy now?|Yes,No".into()),
            ),
            (
                "a digest cannot be held again",
                row(Kind::Digest, "Held since morning", &[], Some("dg1")),
                d(Choice::Hold, None, None, None),
                Err("a digest is sent or dropped, not held again.".into()),
            ),
            (
                "a digest can be dropped with a reason",
                row(Kind::Digest, "Held since morning", &[], Some("dg1")),
                d(Choice::Drop, None, None, Some("stale by now")),
                Ok("drop|stale by now".into()),
            ),
            (
                "a digest sent unworded carries its own summary",
                row(Kind::Digest, "Three things from today", &[], Some("dg1")),
                d(Choice::Send, None, None, None),
                Ok("send|Three things from today|".into()),
            ),
            (
                "a message can be edited into one already on the phone",
                row(Kind::Message, "Nine plants need water.", &[], None),
                d(Choice::Edit, Some("Nine plants need water."), None, None).of_message(812),
                Ok("edit|812|Nine plants need water.".into()),
            ),
            (
                "an alert can be edited in too",
                row(Kind::Alert, "The vacuum is stuck.", &[], None),
                d(Choice::Edit, Some("Chores: bins out, and the vacuum is stuck."), None, None)
                    .of_message(40),
                Ok("edit|40|Chores: bins out, and the vacuum is stuck.".into()),
            ),
            (
                "a digest can be edited into the last one",
                row(Kind::Digest, "Two more things", &[], Some("dg1")),
                d(Choice::Edit, Some("Today: four things."), None, None).of_message(7),
                Ok("edit|7|Today: four things.".into()),
            ),
            (
                "a question is never an edit",
                row(Kind::Ask, "Deploy now?", &["Yes", "No"], None),
                d(Choice::Edit, Some("Deploy now?"), None, None).of_message(812),
                Err(ALWAYS_SENT.into()),
            ),
            (
                "an edit needs the number of the message it changes",
                row(Kind::Message, "x", &[], None),
                d(Choice::Edit, Some("New words."), None, None),
                Err(EDIT_NEEDS.into()),
            ),
            (
                "an edit needs the whole new text",
                row(Kind::Message, "x", &[], None),
                d(Choice::Edit, None, None, None).of_message(812),
                Err(EDIT_NEEDS.into()),
            ),
            (
                "a send may reply to a message on the phone",
                row(Kind::Message, "The parcel came.", &[], None),
                d(Choice::Send, Some("It came."), None, None).replying_to(812),
                Ok("send|It came.||reply to 812".into()),
            ),
            (
                "a send may be urgent",
                row(Kind::Alert, "The freezer is warm.", &[], None),
                d(Choice::Send, None, None, None).urgent(),
                Ok("send|The freezer is warm.||urgent".into()),
            ),
            (
                "urgent is only for a send: an edit makes no sound",
                row(Kind::Message, "x", &[], None),
                d(Choice::Edit, Some("y"), None, None).of_message(812).urgent(),
                Err(ONLY_ON_SEND.into()),
            ),
            (
                "a held row replies to nothing",
                row(Kind::Message, "x", &[], None),
                d(Choice::Hold, None, None, None).replying_to(812),
                Err(ONLY_ON_SEND.into()),
            ),
            (
                "a message number belongs to an edit",
                row(Kind::Message, "x", &[], None),
                d(Choice::Send, None, None, None).of_message(812),
                Err("messageId goes only with edit: the number of the message it changes.".into()),
            ),
            (
                "a message can go onto the pinned list under a key",
                row(Kind::Message, "Seven plants need water.", &[], None),
                d(Choice::Standing, Some(" Seven plants need water. "), None, None).under("plants"),
                Ok("standing|plants|Seven plants need water.".into()),
            ),
            (
                "an alert can too",
                row(Kind::Alert, "The car is due a service.", &[], None),
                d(Choice::Standing, Some("The car is due a service."), None, None)
                    .under("car-service"),
                Ok("standing|car-service|The car is due a service.".into()),
            ),
            (
                "a standing line needs its key",
                row(Kind::Message, "x", &[], None),
                d(Choice::Standing, Some("A line."), None, None),
                Err(STANDING_NEEDS.into()),
            ),
            (
                "a standing line needs its own words",
                row(Kind::Message, "x", &[], None),
                d(Choice::Standing, None, None, None).under("plants"),
                Err(STANDING_NEEDS.into()),
            ),
            (
                "a key is lowercase letters, digits and dashes",
                row(Kind::Message, "x", &[], None),
                d(Choice::Standing, Some("A line."), None, None).under("Car service"),
                Err(tg_sent::check_standing("Car service", "A line.").unwrap_err()),
            ),
            (
                "a standing line is one line",
                row(Kind::Message, "x", &[], None),
                d(Choice::Standing, Some("One.\nTwo."), None, None).under("plants"),
                Err(tg_sent::check_standing("plants", "One.\nTwo.").unwrap_err()),
            ),
            (
                "a standing line is short",
                row(Kind::Message, "x", &[], None),
                d(Choice::Standing, Some(&"x".repeat(201)), None, None).under("plants"),
                Err(tg_sent::check_standing("plants", &"x".repeat(201)).unwrap_err()),
            ),
            (
                "a question never goes onto the pinned list",
                row(Kind::Ask, "Deploy now?", &["Yes", "No"], None),
                d(Choice::Standing, Some("Deploy?"), None, None).under("deploy"),
                Err(ALWAYS_SENT.into()),
            ),
            (
                "a digest's items are pinned one by one",
                row(Kind::Digest, "Two things", &[], Some("dg1")),
                d(Choice::Standing, Some("Two things."), None, None).under("today"),
                Err("a digest is sent or dropped; to pin one of its items, decide that item's \
                     own row as standing."
                    .into()),
            ),
            (
                "a key belongs to a standing line",
                row(Kind::Message, "x", &[], None),
                d(Choice::Send, None, None, None).under("plants"),
                Err("key goes only with standing: the topic of a line on the pinned list.".into()),
            ),
            (
                "a standing line makes no sound",
                row(Kind::Message, "x", &[], None),
                d(Choice::Standing, Some("A line."), None, None).under("plants").urgent(),
                Err(ONLY_ON_SEND.into()),
            ),
            (
                "a question is neither urgent nor a reply",
                row(Kind::Ask, "Deploy now?", &["Yes", "No"], None),
                d(Choice::Send, None, None, None).urgent(),
                Err("a question goes with its buttons as it is: replyTo and urgent are for \
                     messages."
                    .into()),
            ),
        ];
        for (what, r, dec, want) in cases {
            let got = plan_decision(&r, &dec).map(|a| shown(&a));
            assert_eq!(got, want, "{what}");
        }

        // An urgent send reads the same way every time: the warning mark and the first line in
        // bold when the hub renders HTML; without that, the same words with no tag at all.
        let cases: [(&str, bool, &str); 4] = [
            (
                "The freezer is warm.\nIt has been off since noon.",
                true,
                "\u{26a0}\u{fe0f} <b>The freezer is warm.</b>\nIt has been off since noon.",
            ),
            (
                "The freezer is warm.\nIt has been off since noon.",
                false,
                "\u{26a0}\u{fe0f} The freezer is warm.\nIt has been off since noon.",
            ),
            (
                "\u{26a0}\u{fe0f} The door is open.",
                true,
                "\u{26a0}\u{fe0f} <b>The door is open.</b>",
            ),
            (
                "  The door is open.\n  ",
                false,
                "\u{26a0}\u{fe0f} The door is open.",
            ),
        ];
        for (text, html, want) in cases {
            assert_eq!(urgent_text(text, html), want, "{text:?}, html {html}");
            if !html {
                assert!(
                    !urgent_text(text, html).contains('<'),
                    "no tags without html"
                );
            }
        }

        // The call's own shape: edit, its number and the send extras are read; a number that is
        // not one, or an urgent that is not true or false, refuses the whole call.
        let parsed = parse(&json!({"decisions": [
            {"id": "r1", "action": "edit", "messageId": 812, "text": "Nine plants."},
            {"id": "r2", "action": "send", "replyTo": 812, "urgent": true},
            {"id": "r3", "action": "standing", "key": "plants", "text": "Nine plants."},
        ]}))
        .unwrap();
        assert_eq!(
            (
                parsed[0].choice,
                parsed[0].message_id,
                parsed[1].reply_to,
                parsed[1].urgent
            ),
            (Choice::Edit, Some(812), Some(812), true)
        );
        assert_eq!(
            (parsed[2].choice, parsed[2].key.as_deref()),
            (Choice::Standing, Some("plants"))
        );
        for bad in [
            json!({"id": "r1", "action": "edit", "messageId": 0, "text": "x"}),
            json!({"id": "r1", "action": "send", "replyTo": "812"}),
            json!({"id": "r1", "action": "send", "urgent": "yes"}),
        ] {
            assert!(parse(&json!({ "decisions": [bad] })).is_err(), "{bad}");
        }
    }

    /// A row with its id, sender and state set for a delivery test.
    fn made(mut r: Row, id: &str, from: &str, state: State) -> Row {
        r.id = id.into();
        r.from_title = from.into();
        r.state = state;
        r
    }

    #[test]
    fn a_batch_lists_every_row_once_and_carries_over_what_a_new_chat_missed() {
        let fresh_message = made(
            row(
                Kind::Message,
                "The build passed.\nPushing it now.",
                &[],
                None,
            ),
            "m1",
            "Report chat",
            State::Pending,
        );
        let question = made(
            row(Kind::Ask, "Deploy now?", &["Go ahead", "Cancel"], None),
            "q1",
            "",
            State::Pending,
        );
        let approval = made(
            row(Kind::Approval, "Waiting for an approval", &["Allow"], None),
            "a1",
            "  ",
            State::Held,
        );
        let alert = made(
            row(
                Kind::Alert,
                "While you're away:\n• Docs needs you",
                &[],
                None,
            ),
            "l1",
            "Helm",
            State::Pending,
        );
        let digest = made(
            row(Kind::Digest, "Three things today", &[], None),
            "d1",
            "Helm",
            State::Held,
        );

        // A batch of its own: two rows, each on one line, a question carrying its labels, and an
        // unnamed sender called what the phone would call it.
        let got = batch_text(
            &[fresh_message.clone(), question.clone()],
            "The person is away; last on Telegram 12 min ago.",
            "14:05",
            &[],
            &[],
            &[],
        );
        assert_eq!(
            got,
            "[Helm · Telegram gate] Not from the person. Decide every row with \
             app_telegram_gate, then end the turn with no reply.\n\
             Now 14:05. The person is away; last on Telegram 12 min ago.\n\
             1. id m1 · message from \"Report chat\": The build passed. Pushing it now.\n\
             2. id q1 · question from \"a Helm chat\": Deploy now? · options: Go ahead | Cancel"
        );

        // A chat that has just opened is handed what the old one never finished, numbered on from
        // the rows in front of it, under its own heading.
        let got = batch_text(
            std::slice::from_ref(&alert),
            "The person is at this PC.",
            "09:00",
            &[approval.clone(), digest.clone()],
            &[],
            &[],
        );
        assert_eq!(
            got,
            "[Helm · Telegram gate] Not from the person. Decide every row with \
             app_telegram_gate, then end the turn with no reply.\n\
             Now 09:00. The person is at this PC.\n\
             1. id l1 · alert from \"Helm\": While you're away: • Docs needs you\n\n\
             Carried over from the previous Telegram chat — decide these too:\n\
             2. id a1 · approval from \"a Helm chat\": Waiting for an approval · options: Allow\n\
             3. id d1 · digest from \"Helm\": Three things today"
        );

        // What Helm sent lately follows, newest last: each with the number to edit or reply to,
        // the time, its words on one line (a long one cut), whether the person wrote since, and
        // "can edit" on the one an edit is allowed for. One without a number says so. The lines
        // on the pinned list come last, each under its key.
        let sent = |n: Option<i64>, text: &str, replied: bool| tg_sent::SentMessage {
            id: 1,
            message_id: n,
            kind: SentKind::Message,
            text: text.into(),
            sent_at: 0,
            edited_at: None,
            replied_at: replied.then_some(1),
            urgent: false,
            unpinned: false,
            parts: vec![],
        };
        let on_phone = [
            OnPhone {
                msg: sent(Some(812), "Seven plants\nneed water.", true),
                at: "09:14".into(),
                can_edit: false,
            },
            OnPhone {
                msg: sent(None, "Dinner is at seven.", false),
                at: "09:30".into(),
                can_edit: false,
            },
            OnPhone {
                msg: sent(Some(815), &"a".repeat(200), false),
                at: "10:02".into(),
                can_edit: true,
            },
        ];
        let got = batch_text(
            std::slice::from_ref(&fresh_message),
            "The person is away.",
            "10:05",
            &[],
            &on_phone,
            &[
                ("plants".to_owned(), "Nine plants need water.".to_owned()),
                ("car".to_owned(), "The car is due a service.".to_owned()),
            ],
        );
        assert_eq!(
            got,
            format!(
                "[Helm · Telegram gate] Not from the person. Decide every row with \
                 app_telegram_gate, then end the turn with no reply.\n\
                 Now 10:05. The person is away.\n\
                 1. id m1 · message from \"Report chat\": The build passed. Pushing it now.\n\n\
                 Already on the phone (newest last):\n\
                 message 812 · 09:14 · \"Seven plants need water.\" · replied since\n\
                 a message with no number · 09:30 · \"Dinner is at seven.\" · no reply since\n\
                 message 815 · 10:02 · \"{}\u{2026}\" · no reply since · can edit\n\n\
                 On the pinned list (key: line):\n\
                 plants: Nine plants need water.\n\
                 car: The car is due a service.",
                "a".repeat(159)
            )
        );

        // A digest batch: the same header, a line saying one send must cover the list, then the
        // held rows numbered as always.
        let got = digest_batch_text(
            &[fresh_message.clone(), alert.clone()],
            "dg9",
            "The person is at this PC.",
            "18:05",
        );
        assert_eq!(
            got,
            "[Helm · Telegram gate] Not from the person. Decide every row with \
             app_telegram_gate, then end the turn with no reply.\n\
             Now 18:05. The person is at this PC.\n\
             These items were held for the person today. Answer with one send on row dg9 \
             covering them, and drop any that no longer matter.\n\
             1. id m1 · message from \"Report chat\": The build passed. Pushing it now.\n\
             2. id l1 · alert from \"Helm\": While you're away: • Docs needs you"
        );

        // Where the person is, in words: away, at the keys, idle at the keys, and unknown.
        let now = 1_800_000_000_000_i64;
        assert_eq!(
            presence_line(true, Some(now - 7_200_000), Some(3), now),
            "The person is away; last on Telegram 2 h ago."
        );
        assert_eq!(
            presence_line(false, None, Some(5), now),
            "The person is at this PC."
        );
        assert_eq!(
            presence_line(false, Some(now - 20 * 60_000), Some(30 * 60), now),
            "This PC has been untouched for 30 min; last on Telegram 20 min ago."
        );
        assert_eq!(
            presence_line(false, Some(now - 45_000), Some(5), now),
            "The person is at this PC; last on Telegram under a minute ago."
        );
        assert_eq!(
            presence_line(false, None, None, now),
            "Helm cannot tell where the person is."
        );
    }

    #[test]
    fn an_undecided_row_falls_back_but_what_the_chat_held_waits_for_the_digest() {
        // (what it checks, row kind and state, how long it has waited, whether it goes now)
        let cases: Vec<(&str, Kind, State, i64, bool)> = vec![
            (
                "a message five minutes on",
                Kind::Message,
                State::Pending,
                300_000,
                true,
            ),
            (
                "a message still in its wait",
                Kind::Message,
                State::Pending,
                299_999,
                false,
            ),
            (
                "an alert is a message's speed",
                Kind::Alert,
                State::Pending,
                300_000,
                true,
            ),
            (
                "a question after a minute",
                Kind::Ask,
                State::Pending,
                60_000,
                true,
            ),
            (
                "an approval is a question's speed",
                Kind::Approval,
                State::Pending,
                59_000,
                false,
            ),
            (
                "a question kept by the hourly limit still goes out",
                Kind::Ask,
                State::Held,
                60_000,
                true,
            ),
            (
                "but not before its own wait is up",
                Kind::Approval,
                State::Held,
                59_999,
                false,
            ),
            // A message or alert the chat chose to hold is for the digest: the fallback must never
            // push it through.
            (
                "a held message waits for the digest",
                Kind::Message,
                State::Held,
                900_000,
                false,
            ),
            ("an alert too", Kind::Alert, State::Held, 900_000, false),
            // Decided rows are done: nothing more reaches the phone for them.
            ("a sent row", Kind::Message, State::Sent, 900_000, false),
            (
                "a dropped row",
                Kind::Message,
                State::Dropped,
                900_000,
                false,
            ),
            (
                "a row already sent unfiltered",
                Kind::Ask,
                State::Fallback,
                900_000,
                false,
            ),
            // The test hook shortens both waits; in a release build it is ignored.
            (
                "the debug scale reaches the longer wait too",
                Kind::Message,
                State::Pending,
                30_000,
                true,
            ),
        ];
        let total = cases.len();
        for (i, (what, kind, state, waited, want)) in cases.into_iter().enumerate() {
            let row = made(row(kind, "x", &[], None), "r", "Chat", state);
            let scale = if i + 1 == total { Some(30_000) } else { None };
            assert_eq!(
                falls_back(&row, row.created_at, waited, scale),
                want,
                "{what}"
            );
        }
        // The hook itself: a debug build reads it, a release build never does, and junk is no hook.
        assert_eq!(test_fallback_scale(true, Some(" 1000 ")), Some(1_000));
        assert_eq!(test_fallback_scale(true, Some("499")), None);
        assert_eq!(test_fallback_scale(true, Some("600000")), None);
        assert_eq!(test_fallback_scale(true, None), None);
        assert_eq!(test_fallback_scale(false, Some("1000")), None);
    }
}
