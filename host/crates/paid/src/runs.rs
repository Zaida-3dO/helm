//! A set of clips and pictures, from the yes on its card to the files on this PC.
//!
//! The order of the steps is what keeps the money right. A run starts once: moving it from waiting
//! to making is one change in the database that only one caller can win. The price of every item is
//! held against the monthly limit before the first is sent. An item is marked as being sent before
//! it is sent, and the one call that costs money is made once: an item found in that state after a
//! restart is given up and counted as paid, never sent again. An item fal took is followed by the
//! addresses fal gave for it, over a restart too, until its file is here.

use crate::budget::{usd, Reservation};
use crate::fal::{self, Cancelled, Status, Trouble};
use crate::keys::{self, Service};
use crate::media;
use crate::service::Paid;
use crate::store::{self, Item, Run, Spend, Ticket};
use crate::types::{MediaKind, PaidItemState, PaidRun, PaidRunState};
use helm_consent::{AllowKind, AllowKinds, Applier, ApplyJob, Canonical};
use helm_core::now_ms;
use helm_ipc::AppEvent;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The consent kind of a run: one yes for everything on its card.
pub const KIND: &str = "paid_media";
/// How many items are under way at once.
const AT_ONCE: usize = 4;
/// How long an item is followed before Helm gives up on it.
const FOLLOW_FOR: i64 = 6 * 60 * 60 * 1000;
/// How many times in a row fal may refuse a question about an item.
const MAX_REFUSALS: u32 = 5;
const MAX_CANCELS: u32 = 3;
/// The waits between tries at fetching a finished file: about forty minutes in all, because the
/// file is paid for.
const FETCH_WAITS: &[u64] = &[3, 10, 30, 60, 300, 600, 1200];
/// How long a finished run waits for its chat to take the note about it.
const NOTE_TRIES: u32 = 360;

const UNWRITTEN: &str =
    "Helm could not write down that it was sending this, so it did not. Nothing was charged.";
const ALREADY: &str =
    "It was answered already; app_make_media with action status says how it stands.";

/// What fal says it charges for the endpoints of a run, against the prices on the card.
pub(crate) enum Live {
    /// Every one of them is a price Helm knows.
    Same,
    /// These endpoints have another price now, and this is a unit's.
    Other(BTreeMap<String, f64>),
    /// fal did not say.
    Unknown,
}

fn state_error(e: rusqlite::Error) -> String {
    format!("The run could not be read or saved: {e}")
}

/// The models whose endpoints are the keys of `prices`, for a sentence.
fn names(prices: &Value) -> String {
    let mut names: Vec<&str> = prices
        .as_object()
        .into_iter()
        .flat_map(|o| o.keys())
        .filter_map(|e| media::name_of(e))
        .collect();
    names.dedup();
    names.join(" and ")
}

/// A wait for a step to end, cut short by a stop.
fn pause(for_: Duration, stop: &AtomicBool) {
    let until = Instant::now() + for_;
    while !stop.load(Ordering::SeqCst) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(Duration::from_millis(250)));
    }
}

/// "3 clips", "1 clip and 2 pictures".
pub(crate) fn count_words(items: &[Item]) -> String {
    let clips = items.iter().filter(|i| i.kind == MediaKind::Video).count();
    let some = |n: usize, one: &str| match n {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {one}s")),
    };
    [some(clips, "clip"), some(items.len() - clips, "picture")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" and ")
}

/// "Kling 4, 5 s, 1080p".
pub(crate) fn facts(i: &Item) -> String {
    let seconds = i.seconds.map(|s| format!(", {s} s")).unwrap_or_default();
    format!("{}{seconds}, {}", i.model_name, i.resolution)
}

impl Paid {
    pub(crate) fn run(&self, id: &str) -> Result<Option<Run>, String> {
        self.db
            .snapshot(|tx| store::run(tx, id))
            .map_err(state_error)
    }

    /// A run one of this chat's sessions asked for: after a roll-over the next session may still
    /// look at it and stop it.
    fn run_of(&self, chat: &str, id: &str) -> Result<Run, String> {
        let run = self.run(id)?.ok_or("This chat has no such run.")?;
        if run.chat_id == chat || self.newest_session(&run.chat_id) == chat {
            Ok(run)
        } else {
            Err("This chat has no such run.".to_owned())
        }
    }

    /// The session that reads what comes back to `chat` now.
    fn newest_session(&self, chat: &str) -> String {
        self.db
            .snapshot(|tx| helm_chats::store::stack_latest(tx, chat))
            .unwrap_or_else(|_| chat.to_owned())
    }

    /// A run as it stands. One nobody has answered reads its card, so there is no second clock: a
    /// card that was refused or ran out is a run that was declined.
    pub(crate) fn run_view(&self, chat: &str, id: &str) -> Result<PaidRun, String> {
        let mut run = self.run_of(chat, id)?;
        if run.state == PaidRunState::Waiting && self.declined(&run)? {
            run.state = PaidRunState::Declined;
        }
        Ok(run.view())
    }

    fn card_state(&self, run: &Run) -> Result<Option<String>, String> {
        let Some(request) = &run.request_id else {
            return Ok(None);
        };
        self.db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT CASE WHEN (state = 'pending' AND expires_at <= ?2)
                                   OR (state = 'allowed' AND grant_expires_at <= ?2)
                                 THEN 'expired' ELSE state END
                     FROM consent_requests WHERE id = ?1",
                    rusqlite::params![request, now_ms()],
                    |r| r.get(0),
                )
                .optional()
            })
            .map_err(state_error)
    }

    fn declined(&self, run: &Run) -> Result<bool, String> {
        Ok(match self.card_state(run)? {
            Some(s) => s == "denied" || s == "expired",
            None => run.request_id.is_some(),
        })
    }

    pub(crate) fn live_prices(&self, key: &str, items: &[Item]) -> Result<Live, String> {
        let mut endpoints: Vec<&str> = items.iter().map(|i| i.endpoint.as_str()).collect();
        endpoints.sort_unstable();
        endpoints.dedup();
        let got = match fal::prices(&self.bases, key, &endpoints) {
            Ok(p) => p,
            // The key itself is refused: nothing could be made with it.
            Err(Trouble::Refused(401, why)) => return Err(why),
            Err(_) => return Ok(Live::Unknown),
        };
        let mut other = BTreeMap::new();
        let mut all_known = true;
        for i in items {
            match got.get(&i.endpoint) {
                Some(p) if media::price_known(&i.endpoint, *p) => {}
                Some(p) => {
                    other.insert(i.endpoint.clone(), *p);
                }
                None => all_known = false,
            }
        }
        Ok(if !other.is_empty() {
            Live::Other(other)
        } else if all_known {
            Live::Same
        } else {
            Live::Unknown
        })
    }

    // ---- the yes ----------------------------------------------------------------------------

    /// The person said yes to this run's card. Answers what the chat is told. Returns at once: the
    /// work is done on threads of its own.
    /// `told`: the prices the card said are not the ones Helm knows.
    fn approved(self: &Arc<Self>, chat: &str, id: &str, told: &Value) -> String {
        match self.begin(chat, id, told) {
            Ok(said) => said,
            Err(why) => {
                self.changed(Some(chat));
                format!("Not sent, and nothing was charged: {why}")
            }
        }
    }

    fn begin(self: &Arc<Self>, chat: &str, id: &str, told: &Value) -> Result<String, String> {
        let run = self
            .run(id)?
            .filter(|r| r.chat_id == chat)
            .ok_or("those clips and pictures are no longer there.")?;
        match run.state {
            PaidRunState::Waiting => {}
            PaidRunState::Stopped => return Err("it was called off before the answer.".into()),
            _ => return Ok(ALREADY.to_owned()),
        }
        let refuse = |why: String| {
            self.end_unsent(&run, &why);
            why
        };
        let key = keys::read(&self.creds, Service::Fal).ok_or_else(|| {
            refuse("no fal.ai key is saved. It is typed in Settings > Pay as you go.".into())
        })?;
        match self.live_prices(&key, &run.items).map_err(refuse)? {
            // Only the prices the card was made with are what the person said yes to.
            Live::Other(now) if json!(now) != *told => {
                return Err(refuse(format!(
                    "fal.ai has another price for {} than the card said. Ask again with app_make_media.",
                    names(&json!(now))
                )))
            }
            _ => {}
        }
        let prices: Vec<f64> = run.items.iter().map(|i| i.price).collect();
        let held = self.budget.reserve_all(&prices).map_err(refuse)?;
        let won = self
            .db
            .write(|tx| {
                store::move_run(
                    tx,
                    id,
                    PaidRunState::Waiting,
                    PaidRunState::Making,
                    now_ms(),
                )
            })
            .map_err(state_error)?;
        if !won {
            return Ok(ALREADY.to_owned());
        }
        let words = count_words(&run.items);
        let many = run.items.len() != 1;
        let work = run.items.iter().cloned().zip(held).collect();
        self.clone().spawn(run, work)?;
        self.changed(Some(chat));
        Ok(format!(
            "The {words} {} being made now. The user watches them on the card in this chat, and a note with the files comes to you when they are done. Carry on with other work, or end your turn.",
            if many { "are" } else { "is" }
        ))
    }

    /// End a run none of whose items were sent.
    fn end_unsent(&self, run: &Run, why: &str) {
        let now = now_ms();
        let ended = self.db.write(|tx| {
            for i in &run.items {
                store::set_state(tx, &run.id, i.index, PaidItemState::Failed, Some(why), now)?;
            }
            store::move_run(tx, &run.id, run.state, PaidRunState::Done, now)
        });
        if let Err(e) = ended {
            log::error!(
                "pay as you go: a run could not be ended: {}",
                state_error(e)
            );
        }
        self.forget_files(&run.id);
    }

    fn forget_files(&self, id: &str) {
        let dir = self.dir.join(id);
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("pay as you go: a run's copies could not be removed: {e}");
            }
        }
    }

    fn spawn(self: Arc<Self>, run: Run, work: Vec<(Item, Reservation)>) -> Result<(), String> {
        let stop = Arc::new(AtomicBool::new(false));
        self.working
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(run.id.clone(), stop.clone());
        let id = run.id.clone();
        let paid = self.clone();
        std::thread::Builder::new()
            .name("paid-run".into())
            .spawn(move || paid.work(&run, work, &stop))
            .map(|_| ())
            .map_err(|e| {
                self.working
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                log::error!("pay as you go: a run could not start: {e}");
                "Helm could not start the work.".to_owned()
            })
    }

    fn work(&self, run: &Run, work: Vec<(Item, Reservation)>, stop: &AtomicBool) {
        let queue: Mutex<VecDeque<(Item, Reservation)>> = Mutex::new(work.into());
        let next = || queue.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
        std::thread::scope(|s| {
            for _ in 0..AT_ONCE.min(run.items.len()) {
                s.spawn(|| {
                    while let Some((item, held)) = next() {
                        Job {
                            paid: self,
                            run,
                            item: &item,
                            stop,
                        }
                        .go(held);
                    }
                });
            }
        });
        self.finish(run, stop.load(Ordering::SeqCst));
        self.working
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&run.id);
        self.changed(Some(&run.chat_id));
    }

    /// Tell the chat, then close the run: in that order, so a restart in between tells it again
    /// under the same id, which a chat takes once.
    fn finish(&self, run: &Run, stopped: bool) {
        self.forget_files(&run.id);
        let now = match self.run(&run.id) {
            Ok(Some(r)) => r,
            Ok(None) => return, // the chat was deleted
            Err(e) => return log::error!("pay as you go: {e}"),
        };
        self.tell(&now, stopped);
        let end = if stopped {
            PaidRunState::Stopped
        } else {
            PaidRunState::Done
        };
        let ended = self
            .db
            .write(|tx| store::move_run(tx, &run.id, PaidRunState::Making, end, now_ms()));
        if let Err(e) = ended {
            log::error!(
                "pay as you go: a run could not be closed: {}",
                state_error(e)
            );
        }
    }

    fn tell(&self, run: &Run, stopped: bool) {
        let Some(rt) = self.runtime.get() else {
            return;
        };
        let text = self.note(run, stopped);
        for _ in 0..NOTE_TRIES {
            // Asked each time: the chat can roll over while its clips are made.
            let chat = self.newest_session(&run.chat_id);
            let sent = helm_chats::submit::host_send(
                rt,
                helm_chats::submit::HostSend {
                    chat_id: &chat,
                    submission_id: &run.id,
                    text: &text,
                    origin: helm_chats::types::SubmissionOrigin::App,
                    page: None,
                    kind: None,
                    wait: None,
                },
            );
            match sent {
                Ok(_) => return,
                Err(e) if e.code == "not_found" || e.code == "refused" => {
                    log::info!(
                        "a note about clips and pictures was not taken: {}",
                        e.message
                    );
                    return;
                }
                Err(_) => std::thread::sleep(Duration::from_secs(10)),
            }
        }
        log::warn!("a note about clips and pictures was given up: its chat stayed busy");
    }

    fn note(&self, run: &Run, stopped: bool) -> String {
        let ready = run
            .items
            .iter()
            .filter(|i| i.state == PaidItemState::Ready)
            .count();
        let cost: f64 = self
            .db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT COALESCE(SUM(usd), 0.0) FROM paid_spend WHERE id LIKE ?1 || ':%'",
                    [&run.id],
                    |r| r.get(0),
                )
            })
            .unwrap_or(run.price);
        let mut out = format!(
            "[Helm] \"{}\" {}: {ready} of {} ready, {} spent. The user sees them on the card in this chat.",
            run.title,
            if stopped { "was stopped" } else { "is finished" },
            run.items.len(),
            usd(cost)
        );
        for i in &run.items {
            let what = match (&i.path, &i.error) {
                (Some(p), _) => p.clone(),
                (None, Some(e)) => format!("not made. {e}"),
                (None, None) => "stopped.".to_owned(),
            };
            out.push_str(&format!("\n{}. {}: {what}", i.index + 1, facts(i)));
        }
        out
    }

    // ---- stop -------------------------------------------------------------------------------

    pub(crate) fn stop_run(&self, chat: &str, id: &str) -> Result<PaidRun, String> {
        let run = self.run_of(chat, id)?;
        let now = now_ms();
        if run.state == PaidRunState::Waiting {
            let won = self
                .db
                .write(|tx| {
                    let won =
                        store::move_run(tx, id, PaidRunState::Waiting, PaidRunState::Stopped, now)?;
                    if won {
                        for i in &run.items {
                            store::set_state(tx, id, i.index, PaidItemState::Stopped, None, now)?;
                        }
                        if let Some(card) = &run.request_id {
                            helm_consent::store::withdraw(tx, card, now)?;
                        }
                    }
                    Ok::<_, rusqlite::Error>(won)
                })
                .map_err(state_error)?;
            if won {
                self.forget_files(id);
                self.events
                    .emit(AppEvent::new("consent").with("chatId", run.chat_id.clone()));
            }
        }
        if let Some(flag) = self
            .working
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
        {
            flag.store(true, Ordering::SeqCst);
        }
        self.changed(Some(&run.chat_id));
        self.run_view(chat, id)
    }

    // ---- after a restart --------------------------------------------------------------------

    /// Take up every run that had not ended when Helm last stopped.
    pub(crate) fn resume(self: &Arc<Self>) {
        let open = match self.db.snapshot(|tx| store::open_runs(tx)) {
            Ok(o) => o,
            Err(e) => return log::error!("pay as you go: {}", state_error(e)),
        };
        let mut kept: Vec<String> = Vec::new();
        for id in open {
            let run = match self.run(&id) {
                Ok(Some(r)) => r,
                Ok(None) => continue,
                Err(e) => {
                    log::error!("pay as you go: {e}");
                    kept.push(id);
                    continue;
                }
            };
            if run.state == PaidRunState::Waiting {
                if self.still_waiting(&run) {
                    kept.push(id);
                }
                continue;
            }
            match self.take_up(run) {
                Ok(()) => kept.push(id),
                Err(e) => log::error!("pay as you go: {e}"),
            }
        }
        // Copies of runs that ended, or whose chat is gone.
        for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !kept.contains(&name) {
                self.forget_files(&name);
            }
        }
    }

    /// Whether the card of a waiting run can still be answered. One whose yes was used up by a
    /// start that never came is ended: nothing of it was sent.
    fn still_waiting(&self, run: &Run) -> bool {
        match self.card_state(run) {
            Ok(Some(s)) if s == "pending" || s == "allowed" => true,
            Ok(Some(s)) if s == "used" => {
                self.end_unsent(
                    run,
                    "Helm stopped before this was sent. Nothing was charged.",
                );
                false
            }
            Ok(None) if run.request_id.is_none() => {
                // Helm stopped between writing the run and showing its card.
                let _ = self.db.write(|tx| store::forget_run(tx, &run.id));
                false
            }
            Ok(_) => {
                let _ = self.db.write(|tx| {
                    store::move_run(
                        tx,
                        &run.id,
                        PaidRunState::Waiting,
                        PaidRunState::Declined,
                        now_ms(),
                    )
                });
                false
            }
            Err(e) => {
                log::error!("pay as you go: {e}");
                true
            }
        }
    }

    fn take_up(self: &Arc<Self>, run: Run) -> Result<(), String> {
        let now = now_ms();
        let mut work = Vec::new();
        for i in run.items.iter().filter(|i| !i.state.ended()) {
            if i.ticket.is_some() {
                work.push((i.clone(), self.budget.hold(i.price)));
                continue;
            }
            let sending = i.state == PaidItemState::Submitting;
            let why = if sending {
                "Helm stopped while this was being sent, so it may have been charged. It was not sent again."
            } else {
                "Helm stopped before this was sent. Nothing was charged."
            };
            if sending {
                self.budget.hold(i.price).settle(&spend(&run, i));
            }
            self.db
                .write(|tx| {
                    store::set_state(tx, &run.id, i.index, PaidItemState::Failed, Some(why), now)
                })
                .map_err(state_error)?;
        }
        self.clone().spawn(run, work)
    }

    /// Where the files of this kind go now.
    pub(crate) fn folder(&self, kind: MediaKind) -> Result<PathBuf, String> {
        let chosen = self.settings().output_folder;
        let dir = if !chosen.is_empty() {
            PathBuf::from(chosen)
        } else if kind == MediaKind::Video {
            crate::service::default_video_folder()
        } else {
            helm_imagegen::settings::default_output_folder()
        };
        helm_imagegen::settings::folder_has_no_links(&dir)?;
        Ok(dir)
    }
}

fn spend(run: &Run, i: &Item) -> Spend {
    Spend {
        id: format!("{}:{}", run.id, i.index),
        service: Service::Fal,
        chat_id: Some(run.chat_id.clone()),
        what: facts(i),
        usd: i.price,
        // The list price for what was asked: fal does not say what a request did cost.
        estimated: true,
    }
}

/// One item of a run under way.
struct Job<'a> {
    paid: &'a Paid,
    run: &'a Run,
    item: &'a Item,
    stop: &'a AtomicBool,
}

impl Job<'_> {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Write where the item has got to. `false` when that could not be written, or when the chat was
    /// deleted and the run with it: what was not sent by then is not sent.
    fn state(&self, s: PaidItemState, error: Option<&str>) -> bool {
        let wrote = self
            .paid
            .db
            .write(|tx| store::set_state(tx, &self.run.id, self.item.index, s, error, now_ms()));
        if let Err(e) = &wrote {
            let e: &rusqlite::Error = e;
            log::error!("pay as you go: a clip's state could not be saved: {e}");
        }
        self.paid.changed(Some(&self.run.chat_id));
        matches!(wrote, Ok(true))
    }

    /// The item ended without a file. `paid`: it is counted as spent all the same.
    fn over(&self, held: Reservation, s: PaidItemState, error: Option<&str>, paid: bool) {
        if paid {
            held.settle(&spend(self.run, self.item));
        } else {
            drop(held);
        }
        self.state(s, error);
    }

    fn fail(&self, held: Reservation, error: &str, paid: bool) {
        self.over(held, PaidItemState::Failed, Some(error), paid);
    }

    fn go(&self, held: Reservation) {
        if let Some(t) = &self.item.ticket {
            return self.follow(t, held);
        }
        if self.stopping() {
            return self.over(held, PaidItemState::Stopped, None, false);
        }
        let Some(key) = keys::read(&self.paid.creds, Service::Fal) else {
            return self.fail(
                held,
                "The fal.ai key was removed. Nothing was charged.",
                false,
            );
        };
        if !self.state(PaidItemState::Uploading, None) {
            return self.fail(held, UNWRITTEN, false);
        }
        let body = match self.body(&key) {
            Ok(b) => b,
            Err(e) => return self.fail(held, &format!("{e} Nothing was charged."), false),
        };
        if self.stopping() {
            return self.over(held, PaidItemState::Stopped, None, false);
        }
        // Without this line on the disk a restart could not tell that it was sent.
        if !self.state(PaidItemState::Submitting, None) {
            return self.fail(held, UNWRITTEN, false);
        }
        match fal::submit(&self.paid.bases, &key, &self.item.endpoint, &body) {
            Ok(t) => {
                let kept = self
                    .paid
                    .db
                    .write(|tx| store::set_ticket(tx, &self.run.id, self.item.index, &t));
                if let Err(e) = kept {
                    let e: rusqlite::Error = e;
                    log::error!("pay as you go: where to follow a clip could not be saved: {e}");
                }
                self.paid.changed(Some(&self.run.chat_id));
                self.follow(&t, held);
            }
            Err(e) => self.fail(held, &e.message, e.maybe_charged),
        }
    }

    /// The request with the addresses of its files in it.
    fn body(&self, key: &str) -> Result<Value, String> {
        let mut body = self.item.body.clone();
        for f in &self.item.inputs {
            let path = self.paid.dir.join(&self.run.id).join(&f.file);
            let mut tries = 0;
            let url = loop {
                match fal::upload(&self.paid.bases, key, &path, &f.file, &f.mime) {
                    Ok(u) => break u,
                    Err(_) if tries < 2 && !self.stopping() => {
                        tries += 1;
                        pause(Duration::from_secs(3 * tries), self.stop);
                    }
                    Err(e) => return Err(e),
                }
            };
            if f.list {
                match body[&f.field].as_array_mut() {
                    Some(l) => l.push(json!(url)),
                    None => body[&f.field] = json!([url]),
                }
            } else {
                body[&f.field] = json!(url);
            }
        }
        Ok(body)
    }

    fn follow(&self, t: &Ticket, held: Reservation) {
        let since = self.item.started_at.unwrap_or_else(now_ms);
        let mut last = self.item.state;
        let (mut refusals, mut cancels) = (0, 0);
        let mut wait = Duration::from_secs(3);
        loop {
            let asked = match keys::read(&self.paid.creds, Service::Fal) {
                Some(key) => fal::status(&key, t).map(|s| (s, key)),
                None => Err(Trouble::Passing("The fal.ai key was removed.".into())),
            };
            match asked {
                Ok((Status::Failed(why), _)) => return self.fail(held, &why, false),
                Ok((Status::Completed, _)) => return self.collect(t, held),
                Ok((s, key)) => {
                    refusals = 0;
                    let now = if s == Status::Making {
                        PaidItemState::Making
                    } else {
                        PaidItemState::Queued
                    };
                    if now != last {
                        last = now;
                        self.state(now, None);
                    }
                    if self.stopping() {
                        let begun = now == PaidItemState::Making;
                        match fal::cancel(&key, t) {
                            Cancelled::Yes => {
                                let why = begun.then_some(
                                    "It was being made already, so it is counted as spent.",
                                );
                                return self.over(held, PaidItemState::Stopped, why, begun);
                            }
                            // Finished in between: the file is fetched at the next round.
                            Cancelled::TooLate => {}
                            Cancelled::Unknown => {
                                cancels += 1;
                                if cancels >= MAX_CANCELS {
                                    return self.over(
                                        held,
                                        PaidItemState::Stopped,
                                        Some("fal.ai did not confirm the stop, so it is counted as spent."),
                                        true,
                                    );
                                }
                            }
                        }
                    }
                }
                Err(Trouble::Passing(_)) => {}
                Err(Trouble::Refused(_, why)) => {
                    refusals += 1;
                    if refusals >= MAX_REFUSALS {
                        return self.fail(held, &format!("{why} It may have been charged."), true);
                    }
                }
            }
            if now_ms() - since > FOLLOW_FOR {
                return self.fail(
                    held,
                    "fal.ai did not finish it in six hours. It may have been charged.",
                    true,
                );
            }
            if self.stopping() {
                std::thread::sleep(Duration::from_secs(1));
            } else {
                pause(wait, self.stop);
                wait = (wait + Duration::from_secs(1)).min(Duration::from_secs(10));
            }
        }
    }

    /// fal is done: fetch the file. A stop no longer matters, because it is paid for.
    fn collect(&self, t: &Ticket, held: Reservation) {
        let mut held = Some(held);
        let mut waits = FETCH_WAITS.iter();
        loop {
            let got = match keys::read(&self.paid.creds, Service::Fal) {
                Some(key) => fal::result(&self.paid.bases, &key, t),
                None => Err(Trouble::Passing("The fal.ai key was removed.".into())),
            };
            let why = match got {
                // fal's own no to the request itself, which it does not charge for.
                Err(Trouble::Refused(400 | 422, why)) if held.is_some() => {
                    return self.fail(held.take().expect("held"), &why, false)
                }
                Err(Trouble::Refused(_, why) | Trouble::Passing(why)) => why,
                Ok(url) => {
                    // Made, so paid for, whatever happens to the file.
                    if let Some(h) = held.take() {
                        h.settle(&spend(self.run, self.item));
                    }
                    match self.fetch(&url) {
                        Ok(path) => return self.ready(&path),
                        Err(why) => why,
                    }
                }
            };
            let Some(w) = waits.next() else {
                let why = format!("It was made and charged, but not saved here. {why}");
                match held.take() {
                    Some(h) => self.fail(h, &why, true),
                    None => {
                        self.state(PaidItemState::Failed, Some(&why));
                    }
                }
                return;
            };
            std::thread::sleep(Duration::from_secs(*w));
        }
    }

    fn ready(&self, path: &Path) {
        let path = path.to_string_lossy();
        let saved = self
            .paid
            .db
            .write(|tx| store::set_path(tx, &self.run.id, self.item.index, &path, now_ms()));
        if let Err(e) = saved {
            let e: rusqlite::Error = e;
            log::error!("pay as you go: where a finished file is could not be saved: {e}");
        }
        self.paid.changed(Some(&self.run.chat_id));
    }

    /// Download to a name of its own, then give it the name it keeps.
    fn fetch(&self, url: &str) -> Result<PathBuf, String> {
        let dir = self.paid.folder(self.item.kind)?;
        let unsaved = |e: std::io::Error| format!("The file could not be saved: {e}");
        std::fs::create_dir_all(&dir).map_err(unsaved)?;
        let part = dir.join(format!("{}-{}.part", self.run.id, self.item.index));
        // Left by a try that was cut off.
        let _ = std::fs::remove_file(&part);
        let kind = fal::download(&self.paid.bases, url, &part).inspect_err(|_| {
            let _ = std::fs::remove_file(&part);
        })?;
        let ext = extension(self.item.kind, &kind);
        let stem = format!("{} {}", file_stem(&self.run.title), self.item.index + 1);
        for n in 1..1_000 {
            let name = if n == 1 {
                format!("{stem}.{ext}")
            } else {
                format!("{stem} ({n}).{ext}")
            };
            let to = dir.join(name);
            // Taking the name first means a file of the person's is never written over.
            match std::fs::File::options()
                .write(true)
                .create_new(true)
                .open(&to)
            {
                Ok(_) => {
                    return std::fs::rename(&part, &to)
                        .map(|()| to.clone())
                        .map_err(|e| {
                            let _ = std::fs::remove_file(&to);
                            unsaved(e)
                        })
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(unsaved(e)),
            }
        }
        Err("The folder has too many files of that name.".to_owned())
    }
}

fn extension(kind: MediaKind, mime: &str) -> &'static str {
    match (mime, kind) {
        ("video/webm", _) => "webm",
        ("video/quicktime", _) => "mov",
        ("image/jpeg", _) => "jpg",
        ("image/webp", _) => "webp",
        ("image/png", _) | (_, MediaKind::Image) => "png",
        (_, MediaKind::Video) => "mp4",
    }
}

/// A title as the first part of a file name: letters, digits, spaces and dashes, 60 at most.
fn file_stem(title: &str) -> String {
    let clean: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "-_'".contains(c) {
                c
            } else {
                ' '
            }
        })
        .collect();
    let short: String = clean
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(60)
        .collect();
    let short = short.trim();
    // A device name of Windows ("con 1" is not one, because of the number that follows).
    if short.is_empty() {
        "Made".to_owned()
    } else {
        short.to_owned()
    }
}

// ---- the card -----------------------------------------------------------------------------------

/// The card, from the run as it was written down: never from the chat's words about it.
fn canonical(tx: &Transaction<'_>, chat: &str, t: &Value) -> Result<Canonical, String> {
    let id = t["runId"].as_str().unwrap_or("");
    let run = store::run(tx, id)
        .map_err(state_error)?
        .filter(|r| r.chat_id == chat && r.state == PaidRunState::Waiting)
        .ok_or("There is no such run waiting for an answer.")?;
    let limit = store::load(tx).monthly_limit_usd;
    let spent = store::spent_since(tx, store::month_start(now_ms())).map_err(state_error)?;
    let mut details: Vec<String> = run.items.iter().map(card_line).collect();
    details.push(format!(
        "{} of your {} monthly limit is spent.",
        usd(spent),
        usd(limit)
    ));
    if t["otherPrice"].is_object() {
        details.push(format!(
            "fal.ai lists another price for {} than Helm knows, so the real cost may differ.",
            names(&t["otherPrice"])
        ));
    } else if !run.live_price {
        details.push(
            "These are fal.ai's list prices of January 2027; it did not confirm them just now."
                .to_owned(),
        );
    }
    Ok(Canonical {
        target: t.clone(),
        summary: format!(
            "Spend about {} on {}: {}",
            usd(run.price),
            count_words(&run.items),
            run.title
        ),
        fixed_form: String::new(),
        details,
    })
}

/// "1. Kling 4, 5 s, 1080p, from harbour.png: $1.18. A slow pan over the harbour…"
fn card_line(i: &Item) -> String {
    let names: Vec<&str> = i.inputs.iter().map(|f| f.name.as_str()).collect();
    let from = if names.is_empty() {
        String::new()
    } else {
        format!(", from {}", names.join(" and "))
    };
    let mut line = format!("{}. {}{from}: {}.", i.index + 1, facts(i), usd(i.price));
    if !i.prompt.is_empty() {
        let words = i.prompt.split_whitespace().collect::<Vec<_>>().join(" ");
        let short: String = words.chars().take(90).collect();
        line.push(' ');
        line.push_str(&short);
        if short.len() < words.len() {
            line.push('\u{2026}');
        }
    }
    line
}

struct Make;

impl Applier for Make {
    fn staged_with(&self) -> &'static str {
        "app_make_media with action make"
    }

    fn holds_maintenance_lock(&self) -> bool {
        false
    }

    fn apply(&self, job: &ApplyJob<'_>) -> String {
        match job.services.get::<Paid>() {
            Some(paid) => paid.approved(
                job.chat_id,
                job.target["runId"].as_str().unwrap_or(""),
                &job.target["otherPrice"],
            ),
            None => "Not sent: pay as you go is not available.".to_owned(),
        }
    }
}

pub fn register_allow_kinds(k: &mut AllowKinds) {
    k.register_applying(
        AllowKind {
            id: KIND,
            label: "Make clips and pictures that cost money",
            accepts_words: false,
            canonical,
        },
        Arc::new(Make),
    );
}
