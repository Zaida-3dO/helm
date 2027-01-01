//! The stop judge: it looks at a chat's clean turn end while the working mode is run to
//! completion, and decides whether the chat should carry on by itself.
//!
//! The chat runtime offers each turn end it may hand over ([`StopJudge::offer`], on the chat's
//! actor, answered at once). Most never get further: the pure table in [`crate::stoproute`]
//! passes gather-only chats, check-in chats, side chats, spoken replies that do not read like a
//! stop, handed-over chats that ask nothing, and chats with a declared wait. Every other turn end
//! is held, and the judging runs on a thread of its own. A chat on a local model is judged by a
//! local model only, so its words stay on this PC.
//!
//! A turn asked from the phone is judged like any other. While it is held, and while a chat that
//! was told to carry on has not yet, nothing of the reply goes to the phone
//! ([`helm_chats::finished::reply_elsewhere`]); a question that is really the user's is let stop,
//! and reaches them as the reply, with no flag to tell them a second time.
//!
//! A turn end that does not read like a stop ([`crate::stoproute::reads_like_stop`]) gets a light
//! look: a local model is asked first, within limits of its own, the judge acts only when it is
//! sure work is left, and a turn end it lets stop leaves no record. Otherwise:
//!
//! 1. a chat that already needs the user (a pending permission, a flag, a card) is simply let
//!    stop, and so is one whose own background jobs still run: they wake it when they end (a job
//!    that has run for [`OWN_JOB_MS`] is taken for one that never ends, a dev server say);
//! 2. chats it started that are still working get a nudge to wait for them properly;
//! 3. otherwise the short-lived helper reads the end of the conversation and classifies it, and
//!    the host decides ([`crate::stoproute::route`]).
//!
//! The nudges are counted until the user writes in the chat (see [`crate::store::chain`]), so a
//! chat that keeps waking itself does not get a new allowance after each stop, and a stop it was
//! already flagged for is not filed twice.
//!
//! The thread ends with [`Host::verdict`], which the actor applies only while the hold is still
//! its own: a verdict that arrives after the user wrote, the deadline passed or the chat closed
//! finds nothing, and then nothing else happens — no nudge, no flag. A nudge is a message from
//! Helm (never the user's own words), sent only after its verdict was applied.
//!
//! Every other held turn end leaves one `gate_asks` row (channel `stop`): a nudge is a decision made
//! for the user, a stop is an escalation with its class, a finished chat is a pass. A stop is
//! also flagged, so it reaches Needs attention, the badge and the away alerts.

use crate::route::{self, Slot};
use crate::scrub;
use crate::service::Gate;
use crate::settings::GateSettings;
use crate::stoproute::{self, Answer, Class, Facts, Nudge, Phone, Pre, Route, Skip, Usage};
use crate::store::{self, StopRecord};
use crate::workmode::{self, Mode};
use helm_chats::runtime::{ChatRuntime, Judge, GATEKEEPER_TIMEOUT};
use helm_chats::seams::{StopJudge, StopKind, StopOffer, StopOutcome, TurnEnd};
use helm_chats::triage::recent_turns;
use helm_chats::types::SubmissionOrigin;
use helm_core::db::Database;
use helm_ipc::{AppEvent, EventSink};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// How much of the last message the helper reads.
const LAST_CHARS: usize = 6_000;

/// The time a light look gets, so a busy local model does not hold a finished chat for long.
const QUIET_MS: u64 = 20_000;

/// The time any judgement of a spoken exchange gets: someone is waiting to hear the reply.
const SPOKEN_MS: u64 = 20_000;

/// How long after a message from the phone its sender is taken to be waiting there.
const PHONE_OPEN_MS: i64 = 15 * 60_000;

/// How long a background job counts as something the chat waits for. A test run or a build ends
/// and wakes the chat; a dev server or a watcher never does, and must not keep the judge away.
const OWN_JOB_MS: i64 = 30 * 60_000;

/// What the judge needs from the chat runtime. The app's version goes through [`ChatRuntime`];
/// tests stand in for it.
pub trait Host: Send + Sync {
    /// Ask the short-lived helper, and say which kind of model answered; `local` for a chat whose
    /// words may go to a local model only.
    fn run_helper(&self, job: &Value, local: bool) -> Result<(Value, Judge), String>;
    /// Answer for a held turn end; false when the hold was no longer there.
    fn verdict(&self, chat_id: &str, run_id: &str, outcome: StopOutcome) -> bool;
    /// Send the chat a message from Helm.
    fn send(&self, chat_id: &str, submission_id: &str, text: &str) -> Result<(), String>;
    /// Whether the chat is waiting on the user for something it asked.
    fn waiting_on_user(&self, chat_id: &str) -> bool;
    /// When the newest of the background jobs the chat started itself, and that still run, was
    /// started (Unix ms).
    fn own_job_since(&self, chat_id: &str) -> Option<i64>;
    /// Something that changes what needs the user happened.
    fn changed(&self);
    fn shutting_down(&self) -> bool;
    /// How long a judgement may wait for its turn and still leave the helper its time.
    fn wait_for_slot(&self) -> Duration;
    /// How long the helper may run, when a test shortens the hold.
    fn helper_ms(&self) -> Option<u64>;
}

impl Host for ChatRuntime {
    fn run_helper(&self, job: &Value, local: bool) -> Result<(Value, Judge), String> {
        if local {
            self.judge_local(job)
        } else {
            self.judge(job)
        }
    }

    fn verdict(&self, chat_id: &str, run_id: &str, outcome: StopOutcome) -> bool {
        self.stop_verdict(chat_id, run_id, outcome)
    }

    fn send(&self, chat_id: &str, submission_id: &str, text: &str) -> Result<(), String> {
        helm_chats::submit::host_send(
            self,
            helm_chats::submit::HostSend {
                chat_id,
                submission_id,
                text,
                // Helm's own note, never the user's words: it cannot count as consent.
                origin: SubmissionOrigin::App,
                page: None,
                // A stop verdict tells the agent to change course: a nudge.
                kind: Some(helm_chats::types::MessageKind::Nudge),
                wait: None,
            },
        )
        .map(|_| ())
        .map_err(|e| e.message)
    }

    fn waiting_on_user(&self, chat_id: &str) -> bool {
        self.attention().is_ok_and(|s| {
            s.needs_you.iter().any(|r| r.chat_id == chat_id)
                || s.muted.iter().any(|r| r.chat_id == chat_id)
                // A card it raised shows in the chat it works under, and waits there.
                || s.asks.iter().any(|r| r.chat_id == chat_id)
        })
    }

    fn own_job_since(&self, chat_id: &str) -> Option<i64> {
        let live = self.live_thread(chat_id)?;
        live.background_tasks.iter().map(|b| b.started_at).max()
    }

    fn changed(&self) {
        self.publish_attention();
    }

    fn shutting_down(&self) -> bool {
        self.is_shutting_down()
    }

    fn wait_for_slot(&self) -> Duration {
        self.limits()
            .stop_deadline
            .saturating_sub(GATEKEEPER_TIMEOUT)
    }

    fn helper_ms(&self) -> Option<u64> {
        let hold = self.limits().stop_deadline;
        (hold < helm_chats::runtime::STOP_HOLD)
            .then(|| hold.saturating_sub(Duration::from_secs(1)).as_millis() as u64)
    }
}

/// The stop judge.
pub struct StopGate {
    db: Arc<Database>,
    events: Arc<dyn EventSink>,
    host: Arc<dyn Host>,
    gate: Arc<Gate>,
    /// The light looks' own limits.
    quiet: Arc<Gate>,
}

/// A held turn end on its way to the judging thread.
pub(crate) struct Held {
    chat_id: String,
    run_id: String,
    ask_id: String,
    slot: Slot,
    settings: GateSettings,
    started: i64,
    /// It does not read like a stop: a light look.
    quiet: bool,
    phone: Option<Phone>,
    /// When the message from the phone arrived.
    asked_at: i64,
}

enum Offered {
    Pass,
    Hold(Box<Held>),
}

/// What the host read of a turn end before deciding to hold it.
struct Seen {
    profile: String,
    settings: GateSettings,
    title: String,
    skip: Option<Skip>,
    quiet: bool,
    phone: Option<Phone>,
    /// When the message from the phone arrived.
    asked_at: i64,
}

impl StopGate {
    pub fn new(db: Arc<Database>, events: Arc<dyn EventSink>, rt: ChatRuntime) -> Arc<Self> {
        Self::build(db, events, Arc::new(rt))
    }

    pub(crate) fn build(
        db: Arc<Database>,
        events: Arc<dyn EventSink>,
        host: Arc<dyn Host>,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            events,
            host,
            gate: Arc::new(Gate::with_caps(stoproute::STOP_CAPS)),
            quiet: Arc::new(Gate::with_caps(stoproute::QUIET_CAPS)),
        })
    }

    /// Everything the table before any model needs, read at once. `None` on any read error:
    /// the turn end finishes as it always did.
    fn see(&self, chat_id: &str) -> Option<Seen> {
        self.db
            .snapshot(|tx| -> rusqlite::Result<Option<Seen>> {
                let gather = crate::gather::is_on(tx, chat_id);
                let run_mode = workmode::effective(tx, chat_id).mode == Mode::Run;
                let profile = store::chat_profile(tx, chat_id);
                let settings = store::load_settings(tx, &profile)?;
                let Some((title, side)) = tx
                    .query_row(
                        "SELECT title, side_source_id IS NOT NULL FROM chats WHERE id = ?1",
                        [chat_id],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
                    )
                    .optional()?
                else {
                    return Ok(None);
                };
                // Gather only outranks the mode and every other row: a gathering chat's turn
                // end is never judged, whatever it looks like.
                if gather {
                    return Ok(Some(Seen {
                        profile,
                        settings,
                        title,
                        skip: Some(Skip::GatherOnly),
                        quiet: false,
                        phone: None,
                        asked_at: 0,
                    }));
                }
                // A chat in check-in mode is never looked at further: stop reading here.
                if !run_mode {
                    return Ok(Some(Seen {
                        profile,
                        settings,
                        title,
                        skip: Some(Skip::CheckIn),
                        quiet: false,
                        phone: None,
                        asked_at: 0,
                    }));
                }
                let last = last_message(tx, chat_id)?;
                let (phone, asked_at) = phone_of(tx, chat_id)?;
                let group = phone == Some(Phone::Text) && in_group_area(tx, chat_id)?;
                let pre = Pre {
                    // A gathering chat returned above; this keeps the table's shape honest.
                    gather_only: false,
                    run_mode,
                    side_chat: side,
                    phone,
                    group,
                    last: &last,
                    open_wait: !helm_waits::store::open(tx, Some(chat_id))?.is_empty(),
                    handed_over: helm_chats::finished::handed_over(tx, chat_id)?,
                };
                Ok(Some(Seen {
                    profile,
                    settings,
                    title,
                    skip: stoproute::pre_model(&pre),
                    quiet: !stoproute::reads_like_stop(&last),
                    phone,
                    asked_at,
                }))
            })
            .ok()
            .flatten()
    }

    /// Decide whether to hold a turn end, and open its record if so. Everything but starting the
    /// judging thread.
    fn begin(&self, chat_id: &str, end: &TurnEnd) -> Offered {
        let Some(seen) = self.see(chat_id) else {
            return Offered::Pass;
        };
        let now = helm_core::now_ms();
        if let Some(skip) = seen.skip {
            // It ended without asking for anything: what it had is finished, so work handed to it
            // from now on starts a new count.
            if seen.quiet && matches!(skip, Skip::HandedOver | Skip::Gathering | Skip::OpenWait) {
                let _ = self.db.write(|tx| store::note_end(tx, chat_id, now));
            }
            return Offered::Pass;
        }
        let ask_id = uuid::Uuid::new_v4().to_string();
        let gate = self.gate_for(seen.quiet);
        let admitted = gate.lock().admit(now);
        let slot = match admitted {
            Ok(s) => s,
            Err(_) if seen.quiet => {
                let _ = self.db.write(|tx| store::note_end(tx, chat_id, now));
                return Offered::Pass;
            }
            Err(why) => {
                let reason = match why {
                    route::PassReason::Paused => "paused",
                    _ => "limit",
                };
                let _ = self.db.write(|tx| {
                    store::pass_stop(
                        tx,
                        &ask_id,
                        &seen.profile,
                        chat_id,
                        &seen.title,
                        &end.run_id,
                        reason,
                        now,
                    )
                });
                return Offered::Pass;
            }
        };
        let opened = self.db.write(|tx| {
            store::open_stop_ask(
                tx,
                &ask_id,
                &seen.profile,
                chat_id,
                &seen.title,
                &end.run_id,
                now,
            )
        });
        if !matches!(opened, Ok(true)) {
            // The record could not be opened, or this run already has one.
            gate.release(slot);
            return Offered::Pass;
        }
        Offered::Hold(Box::new(Held {
            chat_id: chat_id.to_owned(),
            run_id: end.run_id.clone(),
            ask_id,
            slot,
            settings: seen.settings,
            started: now,
            quiet: seen.quiet,
            phone: seen.phone,
            asked_at: seen.asked_at,
        }))
    }

    fn gate_for(&self, quiet: bool) -> &Gate {
        if quiet {
            &self.quiet
        } else {
            &self.gate
        }
    }

    /// Judge one held turn end, and answer for it. Runs on a thread of its own.
    pub(crate) fn finish(&self, held: Held) {
        let mut slot = held.slot;
        let mut decided = self.decide(&held, &mut slot);
        // The helper is done: the next waiting judgement may start while this one settles.
        self.gate_for(held.quiet).release(slot);
        if held.quiet && matches!(decided.call, Call::Failed) {
            // Nothing said it was stopping short: it finishes as it would have.
            decided = Decided::quiet("unchecked");
        }
        self.apply(&held, decided);
    }

    /// The judge's say, without applying it.
    fn decide(&self, h: &Held, slot: &mut Slot) -> Decided {
        let now = helm_core::now_ms();
        let failed = Decided::failed;
        if self.host.shutting_down() {
            return failed();
        }
        if self.host.waiting_on_user(&h.chat_id) {
            // What it waits on is already in front of the user.
            return Decided::quiet("needs_you");
        }
        let job = self.host.own_job_since(&h.chat_id);
        if job.is_some_and(|since| now - since < OWN_JOB_MS) {
            // Its own job wakes it when it ends: it waits on that, not on the user.
            return Decided::quiet("own_jobs");
        }
        let Ok(read) = self.read_facts(&h.chat_id, h.settings.bar(), now) else {
            return failed();
        };
        let facts = read.facts();
        // Waiting for the chats it started is what a chat that says work is left should be doing:
        // only one that reads as about to wait for the user is told to declare the wait.
        if read.children_busy > 0 && !stoproute::looks_like_stop(&read.last) {
            return Decided::quiet("children");
        }
        if read.children_busy > 0 {
            let call = match stoproute::bound(
                Nudge::Children {
                    count: read.children_busy,
                },
                &facts,
            ) {
                Route::Continue(n) => Call::Continue(n),
                Route::Stop { kind, line } => Call::Stop {
                    kind,
                    line,
                    question: String::new(),
                },
                Route::Done => Call::Done,
            };
            return Decided {
                call,
                nudges: read.untold(),
                by: "rule",
                ..failed()
            }
            .unless_repeated(&read.chain);
        }
        // The helper runs only when a slot is free, within the time the hold leaves it.
        let gate = self.gate_for(h.quiet);
        if !gate.wait_to_run(*slot, self.host.wait_for_slot()) {
            log::info!("the stop judge was busy too long for chat {}", h.chat_id);
            return failed();
        }
        *slot = Slot::Running;
        let mut job = json!({
            "kind": "stop",
            "title": read.title,
            "turns": read.turns,
            "last": read.last_tail,
            "facts": {
                "usedPct": read.usage.pct(),
                "limitReached": matches!(read.usage, Usage::Reached(_)),
                "localWorking": read.local_working,
                "nudges": read.chain.nudges,
                "lastNudgeQuestion": read.chain.last_question,
                "childrenBusy": read.children_busy,
            },
            "policy": h.settings.policy_text(),
            "bar": h.settings.bar(),
            "model": h.settings.model,
        });
        if let Some(phone) = h.phone {
            job["facts"]["phone"] = json!(match phone {
                Phone::Text => "text",
                Phone::Spoken => "spoken",
            });
        }
        if let Some(ms) = self.host.helper_ms() {
            job["timeoutMs"] = json!(ms);
        } else if h.quiet {
            job["timeoutMs"] = json!(QUIET_MS);
        } else if h.phone == Some(Phone::Spoken) {
            job["timeoutMs"] = json!(SPOKEN_MS);
        }
        let mut by = Judge::Claude;
        let ran = if h.quiet && !read.local {
            // A local model is enough for a light look; the chat's own judge stands in for it.
            self.host
                .run_helper(&job, true)
                .or_else(|_| self.host.run_helper(&job, false))
        } else {
            self.host.run_helper(&job, read.local)
        };
        let answer = match ran {
            Ok((v, judge)) => {
                by = judge;
                let a = stoproute::parse_answer(&v);
                if a.is_none() {
                    let said = v
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("not a verdict");
                    log::warn!(
                        "the stop helper gave no verdict for chat {}: {said}",
                        h.chat_id
                    );
                }
                a
            }
            Err(e) => {
                log::warn!("the stop helper did not answer for chat {}: {e}", h.chat_id);
                None
            }
        };
        let Some(answer) = answer else {
            // A local model too busy to answer says nothing about the judge of the other chats.
            if !read.local
                && !self.host.shutting_down()
                && gate.lock().note_failure(helm_core::now_ms())
            {
                log::warn!("the stop judge paused itself after repeated failures");
            }
            return failed();
        };
        // A turn end that does not read like a stop is acted on only for work surely left: any
        // other word on it would be the model's guess about a chat that asked for nothing.
        let left = matches!(answer.class, Class::Continue | Class::Unfinished)
            && answer.confidence >= h.settings.bar();
        if h.quiet && !left && answer.class != Class::Done {
            return Decided::quiet("not_asked");
        }
        let call = match stoproute::route(&answer, &facts) {
            Route::Continue(n) => Call::Continue(n),
            Route::Stop { kind, line } => Call::Stop {
                kind,
                line,
                question: answer.question.clone(),
            },
            Route::Done => Call::Done,
        };
        Decided {
            call,
            answer: Some(answer),
            nudges: read.untold(),
            by: by.as_str(),
            ..failed()
        }
        .unless_repeated(&read.chain)
    }

    fn read_facts(&self, chat_id: &str, bar: f64, now: i64) -> rusqlite::Result<Read> {
        let chain = self.db.write(|tx| store::chain(tx, chat_id, now))?;
        self.db.snapshot(|tx| {
            let (title, model, local): (String, Option<String>, bool) = tx.query_row(
                &format!(
                    "SELECT title, model, {} FROM chats WHERE id = ?1",
                    helm_chats::local::not_claude_sql("provider")
                ),
                [chat_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            // The same rules the queue holds its next turn by.
            let plan = helm_core::plan_limits::read_in(tx, now)?;
            let who = helm_chats::starter::who(tx, chat_id, None, now)?;
            let used = [plan.five_hour, plan.week]
                .into_iter()
                .flatten()
                .map(|f| f.pct)
                .reduce(f64::max);
            let usage = match (plan.may_start(who, model.as_deref(), now), used) {
                (Some(w), _) => Usage::Reached(w.pct.or(used).unwrap_or(100.0)),
                (None, Some(p)) => Usage::Below(p),
                (None, None) => Usage::Unknown,
            };
            let last = last_message(tx, chat_id)?;
            Ok(Read {
                title,
                local,
                turns: recent_turns(tx, chat_id)?,
                last_tail: stoproute::tail(&last, LAST_CHARS),
                last,
                usage,
                local_working: local_working(tx)?,
                children_busy: children_busy(tx, chat_id)?,
                chain,
                bar,
            })
        })
    }

    /// Apply the judge's say through the chat runtime, then write the record once.
    fn apply(&self, h: &Held, d: Decided) {
        let now = helm_core::now_ms();
        let chat = h.chat_id.as_str();
        if h.quiet && matches!(d.call, Call::Done) {
            self.let_finish(h, &d, now);
            return;
        }
        let scrubbed =
            |s: &str, max: usize| -> String { scrub::scrub(s).chars().take(max).collect() };
        let (reason, confidence) = match &d.answer {
            Some(a) => (a.reason.clone(), Some(a.confidence)),
            None => Default::default(),
        };
        let mut rec = Rec::default();
        let applied = match d.call {
            Call::Continue(nudge) => {
                let applied = self.host.verdict(chat, &h.run_id, StopOutcome::Continue);
                rec.verdict = "decided";
                rec.question = scrubbed(&nudge.question(), 400);
                rec.choice = Some(scrubbed(&nudge.default(), 400));
                rec.reason = Some(scrubbed(&reason, 240)).filter(|r| !r.is_empty());
                rec.confidence = confidence;
                if applied {
                    // Count the nudge before it goes out, so a crash never loses the count.
                    let counted = self
                        .db
                        .write(|tx| store::add_nudge(tx, chat, &nudge.question(), now));
                    if let Err(e) = counted {
                        log::warn!("the stop judge could not count a nudge for chat {chat}: {e}");
                    }
                    // The record is written before the message goes out.
                    rec.state = "open";
                    self.write_record(h, d.by, &rec, now);
                    if let Err(e) =
                        self.host
                            .send(chat, &h.ask_id, &stoproute::nudge_text(&nudge, h.phone))
                    {
                        // The chat is quiet and nobody was told it finished: put it in front of
                        // the user.
                        log::warn!("the stop judge could not nudge chat {chat}: {e}");
                        self.flag(
                            chat,
                            "Helm could not tell this chat to carry on",
                            "Failure: the automatic nudge did not reach the chat.",
                            "normal",
                            now,
                        );
                    }
                    return;
                }
                false
            }
            Call::Stop {
                kind,
                line,
                question: asked,
            } => {
                let raised = stop_key(&asked, &line).to_owned();
                let line = scrubbed(&line, 300);
                let shown = match d.nudges {
                    0 => line.clone(),
                    1 => format!("{line} \u{b7} 1 choice was made for you on the way"),
                    n => format!("{line} \u{b7} {n} choices were made for you on the way"),
                };
                let applied =
                    self.host
                        .verdict(chat, &h.run_id, StopOutcome::Stop { kind, line: shown });
                rec.verdict = "escalated";
                rec.stop_class = Some(class_word(kind));
                rec.question = scrubbed(&asked, 400);
                rec.reason = Some(line.clone());
                rec.confidence = confidence;
                if applied {
                    let _ = self
                        .db
                        .write(|tx| store::note_stop(tx, chat, class_word(kind), &raised, now));
                }
                // While they are on the phone the reply already puts it to them: a flag would
                // tell them twice. A chat that stops long after still raises it.
                let in_reply = h.phone.is_some() && now - h.asked_at < PHONE_OPEN_MS;
                if applied && !in_reply {
                    self.flag(
                        chat,
                        &Some(scrubbed(&asked, 300))
                            .filter(|q| !q.is_empty())
                            .unwrap_or_else(|| "Helm stopped this chat".into()),
                        &format!("{}: {line}", flag_word(kind)),
                        if kind == StopKind::Blocker {
                            "high"
                        } else {
                            "normal"
                        },
                        now,
                    );
                }
                applied
            }
            Call::Done => {
                let line = finished_line(d.nudges);
                let applied = self
                    .host
                    .verdict(chat, &h.run_id, StopOutcome::Done { line });
                rec.verdict = "passed";
                rec.pass_reason = Some(d.pass_reason.unwrap_or("done"));
                rec.reason = Some(scrubbed(&reason, 240)).filter(|r| !r.is_empty());
                rec.confidence = confidence;
                // A chat let stop without a look at its work has not finished it.
                if applied && d.pass_reason.is_none() {
                    let _ = self.db.write(|tx| store::note_done(tx, chat, now));
                }
                applied
            }
            Call::Failed => {
                let applied = self.host.verdict(chat, &h.run_id, StopOutcome::Failed);
                rec.verdict = "failed";
                rec.reason = Some("The check did not finish.".into());
                applied
            }
        };
        // A verdict that finds no hold never acted: the user wrote first, the deadline had
        // passed or the chat had closed. The record says so, so History never lists a choice
        // Helm did not make as one it did.
        rec.state = if applied { "open" } else { "withdrawn" };
        self.write_record(h, d.by, &rec, now);
    }

    /// A light look found nothing to act on: the turn finishes, and no record stays of it.
    fn let_finish(&self, h: &Held, d: &Decided, now: i64) {
        let chat = h.chat_id.as_str();
        // Only a model that called the work done has seen it finished.
        let done = d.pass_reason.is_none();
        let line = done.then(|| finished_line(d.nudges)).flatten();
        let applied = self
            .host
            .verdict(chat, &h.run_id, StopOutcome::Done { line });
        let _ = self.db.write(|tx| {
            if applied && done {
                store::note_done(tx, chat, now)?;
            } else if applied {
                store::note_end(tx, chat, now)?;
            }
            store::drop_ask(tx, &h.ask_id)
        });
        self.events.emit(
            AppEvent::new("gate")
                .with("askId", h.ask_id.clone())
                .with("chatId", h.chat_id.clone())
                .with("what", "passed".to_owned()),
        );
    }

    fn write_record(&self, h: &Held, by: &str, rec: &Rec, now: i64) {
        let model = (by == "claude").then(|| h.settings.model.clone());
        let wrote = self.db.write(|tx| {
            store::finish_stop_ask(
                tx,
                &h.ask_id,
                &StopRecord {
                    verdict: rec.verdict,
                    pass_reason: rec.pass_reason,
                    decided_by: by,
                    model: model.as_deref(),
                    confidence: rec.confidence,
                    question: &rec.question,
                    reason: rec.reason.as_deref(),
                    choice: rec.choice.as_deref(),
                    stop_class: rec.stop_class,
                    took_ms: now.max(h.started) - h.started,
                    state: rec.state,
                },
            )
        });
        if matches!(wrote, Ok(true)) {
            self.events.emit(
                AppEvent::new("gate")
                    .with("askId", h.ask_id.clone())
                    .with("chatId", h.chat_id.clone())
                    .with("what", rec.verdict.to_owned()),
            );
        }
    }

    /// Put a stop in front of the user as the chat's own flag, so it reaches Needs attention,
    /// the badge and the away alerts (a muted chat's goes to the Muted group).
    fn flag(&self, chat_id: &str, question: &str, reason: &str, priority: &str, now: i64) {
        let filed = self
            .db
            .write(|tx| helm_chats::flags::file(tx, chat_id, question, reason, priority, now));
        if matches!(filed, Ok(Some(f)) if f != helm_chats::flags::Filed::Duplicate) {
            self.host.changed();
        }
    }
}

impl StopJudge for StopGate {
    fn runs_to_completion(&self, chat_id: &str) -> bool {
        self.db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(workmode::effective(tx, chat_id).mode))
            .is_ok_and(|mode| mode == Mode::Run)
    }

    fn offer(&self, chat_id: &str, end: &TurnEnd) -> StopOffer {
        match self.begin(chat_id, end) {
            Offered::Pass => StopOffer::Pass,
            Offered::Hold(held) => {
                let this = self.clone_handle();
                std::thread::spawn(move || this.finish(*held));
                StopOffer::Hold
            }
        }
    }

    /// What the dispatched turn is told about its standing: the working-mode line when it
    /// changed since launch, and the gather-only line while that switch is on (or once after it
    /// went off). Either may be absent; both are separated by a blank line.
    fn turn_line(&self, chat_id: &str) -> Option<String> {
        match (
            workmode::turn_line(&self.db, chat_id),
            crate::gather::turn_line(&self.db, chat_id),
        ) {
            (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
            (only @ Some(_), None) | (None, only @ Some(_)) => only,
            (None, None) => None,
        }
    }

    fn agent_board_move_begin(&self, chat_id: &str) -> Option<String> {
        Some(
            workmode::mode_before_move(&self.db, chat_id)
                .as_str()
                .to_owned(),
        )
    }

    fn agent_board_move_done(&self, chat_id: &str, board_id: &str, before: Option<&str>) {
        let before = before.and_then(workmode::Mode::parse).unwrap_or_default();
        workmode::note_agent_move(&self.db, chat_id, board_id, before);
    }

    fn agent_chat_made(&self, creator: &str, chat_id: &str, board_id: &str) {
        workmode::note_agent_made(&self.db, creator, chat_id, board_id);
    }

    fn agent_mode_carried(&self, from: &str, to: &str) {
        workmode::carry_mark(&self.db, from, to);
    }
}

impl StopGate {
    fn clone_handle(&self) -> StopGate {
        StopGate {
            db: self.db.clone(),
            events: self.events.clone(),
            host: self.host.clone(),
            gate: self.gate.clone(),
            quiet: self.quiet.clone(),
        }
    }
}

/// What the judge made of a held turn end.
struct Decided {
    call: Call,
    answer: Option<Answer>,
    pass_reason: Option<&'static str>,
    /// `claude` after a model's answer, `rule` for the host's own table.
    by: &'static str,
    /// Nudges the user has not been told about yet.
    nudges: i64,
}

impl Decided {
    fn failed() -> Self {
        Self {
            call: Call::Failed,
            answer: None,
            pass_reason: None,
            by: "rule",
            nudges: 0,
        }
    }

    /// Let the chat stop, saying nothing: no nudge, no stop row, no flag.
    fn quiet(why: &'static str) -> Self {
        Self {
            call: Call::Done,
            pass_reason: Some(why),
            ..Self::failed()
        }
    }

    /// A stop the user was already told about is not told again: the chat woke by itself and
    /// ended on the same question, and the user has not written since.
    fn unless_repeated(self, chain: &store::Chain) -> Self {
        match &self.call {
            Call::Stop {
                kind,
                line,
                question,
            } if class_word(*kind) == chain.stop_class
                && stoproute::same_question(stop_key(question, line), &chain.stop_question) =>
            {
                Self {
                    call: Call::Done,
                    pass_reason: Some("asked_before"),
                    nudges: 0,
                    ..self
                }
            }
            _ => self,
        }
    }
}

/// What the chat's transcript says of the choices made for the user in a finished run.
fn finished_line(nudges: i64) -> Option<String> {
    (nudges > 0).then(|| {
        let made = if nudges == 1 {
            "choice was"
        } else {
            "choices were"
        };
        format!("Run finished: {nudges} {made} made for you on the way.")
    })
}

/// What a stop is recognised by when it comes back: its question, or its line when it has none.
fn stop_key<'a>(question: &'a str, line: &'a str) -> &'a str {
    if question.trim().is_empty() {
        line
    } else {
        question
    }
}

enum Call {
    Continue(Nudge),
    Stop {
        kind: StopKind,
        line: String,
        question: String,
    },
    Done,
    Failed,
}

/// What the record will say.
#[derive(Default)]
struct Rec {
    verdict: &'static str,
    pass_reason: Option<&'static str>,
    question: String,
    reason: Option<String>,
    choice: Option<String>,
    confidence: Option<f64>,
    stop_class: Option<&'static str>,
    state: &'static str,
}

/// What the host read for the judging itself.
struct Read {
    /// The chat runs on a local model.
    local: bool,
    title: String,
    turns: Vec<Value>,
    last: String,
    last_tail: String,
    usage: Usage,
    local_working: i64,
    children_busy: i64,
    chain: store::Chain,
    bar: f64,
}

impl Read {
    /// Nudges the user has not been told about yet.
    fn untold(&self) -> i64 {
        (self.chain.nudges - self.chain.told).max(0)
    }

    fn facts(&self) -> Facts<'_> {
        Facts {
            bar: self.bar,
            usage: self.usage,
            local_working: self.local_working,
            nudges: self.chain.nudges,
            last_nudge_question: &self.chain.last_question,
            last: &self.last,
        }
    }
}

fn class_word(kind: StopKind) -> &'static str {
    match kind {
        StopKind::Blocker => "blocker",
        StopKind::Limit => "limit",
        StopKind::Failure => "failure",
        StopKind::Asked => "asked",
    }
}

fn flag_word(kind: StopKind) -> &'static str {
    match kind {
        StopKind::Blocker => "Blocker",
        StopKind::Limit => "Limit",
        StopKind::Failure => "Failure",
        StopKind::Asked => "Stopped to ask",
    }
}

/// The chat's last assistant message ("" when it has none).
fn last_message(tx: &rusqlite::Connection, chat_id: &str) -> rusqlite::Result<String> {
    Ok(tx
        .query_row(
            "SELECT text FROM messages
             WHERE chat_id = ?1 AND role = 'assistant' AND active = 1 AND text <> ''
             ORDER BY timestamp DESC, id DESC LIMIT 1",
            [chat_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
}

/// Whether the chat is a Telegram group's.
fn in_group_area(tx: &rusqlite::Connection, chat_id: &str) -> rusqlite::Result<bool> {
    let cwd: Option<String> = tx
        .query_row(
            "SELECT p.path FROM chats c JOIN projects p ON p.id = c.project_id WHERE c.id = ?1",
            [chat_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let area = format!("/{}/", helm_chats::finished::GROUP_AREA);
    Ok(cwd.is_some_and(|c| c.replace('\\', "/").contains(&area)))
}

/// The phone channel the user's latest message in the chat came in by, when it did, and when.
fn phone_of(tx: &rusqlite::Connection, chat_id: &str) -> rusqlite::Result<(Option<Phone>, i64)> {
    let origin: Option<(String, i64)> = tx
        .query_row(
            "SELECT s.origin, m.timestamp FROM messages m
             JOIN submission_meta s ON m.source_key = 'u:' || s.submission_id
             WHERE m.chat_id = ?1 AND m.role = 'user' AND m.active = 1
               AND s.origin IN ('typed', 'answer', 'remote', 'telegram', 'voice', 'speaker', 'action', 'notification')
             ORDER BY m.timestamp DESC, m.id DESC LIMIT 1",
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (origin, at) = origin.unzip();
    let phone = match origin.as_deref() {
        Some("telegram") => Some(Phone::Text),
        Some("voice" | "speaker") => Some(Phone::Spoken),
        _ => None,
    };
    Ok((phone, at.unwrap_or(0)))
}

/// Local-model chats working, or with a message waiting to start. Read from the database only:
/// no server is asked.
fn local_working(tx: &rusqlite::Connection) -> rusqlite::Result<i64> {
    tx.query_row(
        &format!(
            "SELECT COUNT(*) FROM chats c
             WHERE {} AND c.archived = 0
               AND (c.status IN ('starting', 'running', 'stopping')
                    OR EXISTS(SELECT 1 FROM submissions s
                              WHERE s.chat_id = c.id
                                AND s.state IN ('saved', 'dispatching', 'accepted')))",
            helm_chats::local::uses_card_sql("c.provider")
        ),
        [],
        |r| r.get(0),
    )
}

/// Chats this one started that are working now.
fn children_busy(tx: &rusqlite::Connection, chat_id: &str) -> rusqlite::Result<i64> {
    tx.query_row(
        "SELECT COUNT(*) FROM chats
         WHERE created_by_chat = ?1 AND archived = 0 AND status IN ('starting', 'running', 'stopping')",
        params![chat_id],
        |r| r.get(0),
    )
}

#[cfg(test)]
#[path = "stops_tests.rs"]
mod tests;
