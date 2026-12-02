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
//! - **hold** — kept for the digest; questions and approvals cannot be held.
//! - **drop** — gone, with a required reason; questions and approvals cannot be dropped.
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
//! handed everything still open. Items the chat holds for later are gathered into one digest
//! batch ([`digest_batch_text`]) at the hour the person chose, or the moment they come back to
//! this PC; a digest nobody decides goes to the phone as a list of what is held ([`fallback`]).

use crate::channel::BATCH_MARK;
use crate::client::{LineHandle, LineState};
use crate::notify::{self, Channel};
use crate::sink::{self, ChatSink};
use crate::telegram;
use crate::tg_ledger::{self, Kind, Row, State};
use chrono::{Local, TimeZone};
use helm_chats::submit::{host_send, HostSend};
use helm_chats::types::SubmissionOrigin;
use helm_chats::ChatRuntime;
use helm_hosttools::{HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Send,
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
}

/// What is to be done with a row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    Send { text: String, options: Vec<String> },
    Hold,
    Drop { reason: String },
}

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
            Ok(Action::Send {
                text: d.text.clone().unwrap_or_else(original_text),
                options,
            })
        }
        Kind::Digest => match d.choice {
            Choice::Send => Ok(Action::Send {
                text: d.text.clone().unwrap_or_else(original_text),
                options: d.options.clone().unwrap_or_default(),
            }),
            Choice::Drop => drop_action(d),
            Choice::Hold => Err("a digest is sent or dropped, not held again.".into()),
        },
        Kind::Message | Kind::Alert => match d.choice {
            Choice::Send => Ok(Action::Send {
                text: d.text.clone().unwrap_or_else(original_text),
                options: d.options.clone().unwrap_or_else(|| row.options.clone()),
            }),
            Choice::Hold => Ok(Action::Hold),
            Choice::Drop => drop_action(d),
        },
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
            Some("hold") => Choice::Hold,
            Some("drop") => Choice::Drop,
            _ => {
                return Err(format!(
                    "decision for {id}: action must be send, hold or drop."
                ))
            }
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
        out.push(Decision {
            id,
            choice,
            text,
            options,
            reason,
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
        if let Some(digest) = &row.digest_id {
            for r in tg_ledger::rows_in_digest(tx, digest)? {
                tg_ledger::decide(tx, &r.id, State::Sent, Some(text), reason, None, now)?;
            }
        }
    }
    Ok(())
}

/// One sender at a time in this process: the Telegram chat's decide tool and the watcher's
/// fallback run on different threads, and reading a row open, sending it and marking it must stay
/// one step — otherwise both can put the same row on the phone.
static SENDING: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
    if matches!(row.kind, Kind::Ask | Kind::Approval) {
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
    } else if !l.telegram_notify(&ch.person, &text) {
        return not_sent(row);
    }
    let wrote = db
        .write(|tx| mark_sent(tx, row, &text, reason, now))
        .is_ok();
    if !wrote {
        // The phone has it; the ledger still shows it open and the fallback may send it again.
        log::warn!("relay: a sent Telegram row could not be marked decided");
    }
    json!({"id": &row.id, "state": "sent"})
}

fn decide(ctx: &ToolCtx, a: Value) -> ToolResult {
    let decisions = parse(&a).map_err(ToolError::refused)?;
    let dir = ctx
        .services
        .get::<helm_core::profile::Profile>()
        .map(|p| p.dir.clone())
        .ok_or_else(|| ToolError::refused("Helm is still starting."))?;
    let db = ctx
        .services
        .get::<helm_core::db::Database>()
        .ok_or_else(|| ToolError::refused("Helm's database is not available."))?;
    let db: &helm_core::db::Database = &db;
    // Only the chat that holds this person's Telegram tag decides their phone.
    let ch = notify::owner_channel(db, &dir, &ctx.caller_chat_id)
        .map_err(|e| ToolError::refused(format!("{e}, so nothing was decided.")))?;
    if ch.tg_chat.as_deref() != Some(ctx.caller_chat_id.as_str()) {
        return Err(ToolError::refused(
            "Only this person's Telegram chat decides what reaches their phone.",
        ));
    }
    let open = db
        .snapshot(|tx| tg_ledger::rows(tx, &ch.profile_id, &[State::Pending, State::Held]))
        .unwrap_or_default();
    let line = ctx.services.get::<LineHandle>();
    let sink = ctx.services.get::<ChatSink>();
    let now = helm_core::now_ms();
    let mut results: Vec<Value> = Vec::with_capacity(decisions.len());
    for d in decisions {
        let Some(row) = open.iter().find(|r| r.id == d.id) else {
            results.push(not_open(&d.id));
            continue;
        };
        match plan_decision(row, &d) {
            Err(e) => results.push(json!({"id": &row.id, "state": row.state.as_str(), "note": e})),
            Ok(Action::Hold) => {
                if mark(db, &row.id, State::Held, None, None, now) {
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
            Ok(Action::Send { text, options }) => {
                if !notify::PHONE.take(now) {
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
                        d.reason.as_deref(),
                        now,
                    ));
                }
            }
        }
    }
    Ok(json!({ "results": results }))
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
            if env.line.state() == LineState::Online {
                fallback(env, ch, now, scale);
            }
            deliver(self, env, ch, now);
            digest_look(self, env, ch, now);
        }
        prune(self, env, now);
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

/// Whether this row is due for the unfiltered fallback. Anything still waiting gets its turn; a
/// question or approval kept back by the hourly limit is included as well, because a held question
/// must never be lost — only a message or alert the chat chose to hold waits for the digest.
fn falls_back(row: &Row, now: i64, scale: Option<i64>) -> bool {
    match row.state {
        State::Pending => tg_ledger::fallback_due(row, now, scale),
        State::Held if matches!(row.kind, Kind::Ask | Kind::Approval) => {
            let limit = scale.unwrap_or(tg_ledger::FALLBACK_ASK_MS);
            now - row.created_at >= limit
        }
        _ => false,
    }
}

/// Send what nobody decided in time to the phone as it came, marking the row so nothing sends it
/// twice. Questions go through with their buttons — they always reach the person — and a question
/// whose buttons are gone (a restart closed them) goes through as a plain message; an approval
/// whose card is gone is closed, since its watcher asks again afresh.
fn fallback(env: &StepEnv, ch: &Channel, now: i64, scale: Option<i64>) {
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
    for row in rows.iter().filter(|r| falls_back(r, now, scale)) {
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
        let text = format!(
            "{UNFILTERED} {}",
            notify::compose(&row.from_title, &row.text)
        );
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
    if !notify::PHONE.take(now) {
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

/// The row went to the phone as it came: mark it, and write it into the Telegram chat so a reply
/// to it there makes sense.
fn mark_fallback(env: &StepEnv, ch: &Channel, row: &Row, sent: &str, note: &str, now: i64) {
    if let Err(e) = env
        .db
        .write(|tx| tg_ledger::decide(tx, &row.id, State::Fallback, Some(sent), None, None, now))
    {
        log::warn!("relay: an unfiltered Telegram send could not be marked: {e}");
    }
    let from = if row.from_title.trim().is_empty() {
        "Helm"
    } else {
        row.from_title.trim()
    };
    notify::record_sent(Some(&env.rt), ch, from, note, None);
}

/// Hand what waits to the person's Telegram chat as one message it decides with the gate tool. A
/// conversation the person is having on their phone comes first; a fresh chat is handed everything
/// still open, so nothing stays behind in an archived one.
fn deliver(gate: &mut GateLoop, env: &StepEnv, ch: &Channel, now: i64) {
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
            .filter(|r| !shown.contains(r.id.as_str()))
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
    let text = batch_text(&listed, &presence, &clock(), &handover);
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
/// to this PC whatever that switch says.
fn digest_look(gate: &mut GateLoop, env: &StepEnv, ch: &Channel, now: i64) {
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
    if day.is_none() && !env.came_home {
        return;
    }
    submit_digest(gate, env, ch, now, day.as_deref());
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
/// five minutes later it sends the held list unfiltered, so nothing is lost.
fn submit_digest(gate: &mut GateLoop, env: &StepEnv, ch: &Channel, now: i64, day: Option<&str>) {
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
    let covered = match env
        .db
        .snapshot(|tx| tg_ledger::rows_in_digest(tx, row.digest_id.as_deref().unwrap_or("")))
    {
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
            Ok::<_, rusqlite::Error>(())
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
    notify::record_sent(Some(&env.rt), ch, from, &text, None);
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
    line
}

/// The message a batch of rows is handed over as. `presence` and `clock` come from the look;
/// `handover` is what a chat that has just opened inherits from the one before it.
pub(crate) fn batch_text(rows: &[Row], presence: &str, clock: &str, handover: &[Row]) -> String {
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
    out.trim_end().to_owned()
}

/// Old decided rows go once a day: the ledger keeps its recent history for the chat to look back
/// on without growing forever. The first look after Helm starts clears them.
fn prune(gate: &mut GateLoop, env: &StepEnv, now: i64) {
    if now < gate.next_prune {
        return;
    }
    gate.next_prune = now + PRUNE_EVERY_MS;
    if let Err(e) = env
        .db
        .write(|tx| tg_ledger::prune(tx, now - tg_ledger::KEEP_DAYS_MS))
    {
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
             at most, so a tap still answers the original choice), hold (kept back for the \
             digest) or drop (a one-line reason is required). Questions and approvals are always \
             sent, never held or dropped. A row already decided answers not open and changes \
             nothing. Sends past 30 an hour go to held instead of reaching the phone. Answers \
             {results: [{id, state, note}]}. Only this person's Telegram chat may call it.",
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
                                "action": { "enum": ["send", "hold", "drop"] },
                                "text": { "type": "string", "maxLength": MAX_DECISION_TEXT },
                                "options": {
                                    "type": "array",
                                    "items": { "type": "string", "minLength": 1, "maxLength": MAX_OPTION }
                                },
                                "reason": { "type": "string", "maxLength": MAX_REASON }
                            },
                            "required": ["id", "action"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["decisions"],
                "additionalProperties": false
            }),
        ),
        decide,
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
        }
    }

    fn shown(a: &Action) -> String {
        match a {
            Action::Send { text, options } => format!("send|{text}|{}", options.join(",")),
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
        ];
        for (what, r, dec, want) in cases {
            let got = plan_decision(&r, &dec).map(|a| shown(&a));
            assert_eq!(got, want, "{what}");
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
            assert_eq!(falls_back(&row, waited, scale), want, "{what}");
        }
        // The hook itself: a debug build reads it, a release build never does, and junk is no hook.
        assert_eq!(test_fallback_scale(true, Some(" 1000 ")), Some(1_000));
        assert_eq!(test_fallback_scale(true, Some("499")), None);
        assert_eq!(test_fallback_scale(true, Some("600000")), None);
        assert_eq!(test_fallback_scale(true, None), None);
        assert_eq!(test_fallback_scale(false, Some("1000")), None);
    }
}
