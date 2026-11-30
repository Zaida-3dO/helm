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

use crate::client::LineHandle;
use crate::notify;
use crate::sink::ChatSink;
use crate::tg_ledger::{self, Kind, Row, State};
use helm_hosttools::{HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use serde_json::{json, Value};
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
pub(crate) fn plan_decision(row: &Row, d: &Decision) -> Result<Action, String> {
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
            sink.asks.unsent(ask_id);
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
                        line,
                        sink,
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
                Ok("send|The build finished.|"),
            ),
            (
                "a message sent reworded carries the new words",
                row(Kind::Message, "Long original words.", &[], None),
                d(Choice::Send, Some("The build passed."), None, None),
                Ok("send|The build passed.|"),
            ),
            (
                "an alert can be held for the digest",
                row(Kind::Alert, "While you're away: x", &[], None),
                d(Choice::Hold, None, None, None),
                Ok("hold"),
            ),
            (
                "a drop needs its reason",
                row(Kind::Message, "Repeat of yesterday.", &[], None),
                d(Choice::Drop, None, None, Some("already discussed here")),
                Ok("drop|already discussed here"),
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
                d(Choice::Send, Some("Pick a colour."), Some(["Red", "Blue", "Green"]), None),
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
                    Some(["Go ahead", "Cancel"]),
                    None,
                ),
                Ok("send|Ship it?|Go ahead,Cancel"),
            ),
            (
                "a question sent unworded keeps the original text and labels",
                row(Kind::Ask, "Deploy now?", &["Yes", "No"], None),
                d(Choice::Send, None, None, None),
                Ok("send|Deploy now?|Yes,No"),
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
                Ok("drop|stale by now"),
            ),
            (
                "a digest sent unworded carries its own summary",
                row(Kind::Digest, "Three things from today", &[], Some("dg1")),
                d(Choice::Send, None, None, None),
                Ok("send|Three things from today|"),
            ),
        ];
        for (what, r, dec, want) in cases {
            let got = plan_decision(&r, &dec).map(|a| shown(&a));
            assert_eq!(got, want, "{what}");
        }
    }
}
