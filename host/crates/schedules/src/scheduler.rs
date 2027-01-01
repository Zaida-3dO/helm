//! The scheduler: a 5-second tick while the app is open.
//!
//! Nothing runs while the app is closed or the machine sleeps. When it is awake again the first
//! tick sees every missed slot as one due run and claims it once (coalescing; see
//! [`crate::timing`]). A due run for a busy chat is left unclaimed and tried again next tick; so is
//! one the send refuses for now (the chat is stopping, or Helm is at its limit of working chats):
//! the slot is given back rather than failed.
//!
//! **The send path.** Scheduled prompts go through [`helm_chats::submit::host_send`] with origin
//! [`SubmissionOrigin::Schedule`], never through the `chat_send` op: that op
//! records its sends as the user's own, which would let a timer type for the user, follow their
//! send behaviour and count towards consent. Each slot has a fixed submission id
//! ([`crate::store::submission_id`]), so a retry or a second claim of the same slot is the same
//! send, delivered once.

use crate::check;
use crate::script;
use crate::store;
use crate::timing::Zone;
use crate::types::{ModelChoice, RunStatus};
use helm_chats::clock::Clock;
use helm_chats::delete::{delete_in_tx, DeleteRule};
use helm_chats::seams::ProjectGates;
use helm_chats::starter;
use helm_chats::submit::{host_send, host_send_repeating, HostSend};
use helm_chats::types::{ChatEvent, ContextKind, SubmissionOrigin};
use helm_chats::ChatRuntime;
use helm_core::db::Database;
use helm_core::plan_limits::Who;
use helm_ipc::{ApiError, AppEvent, EventSink};
use rusqlite::OptionalExtension;
use std::sync::Arc;
use std::time::Duration;

/// How often the scheduler looks for due runs.
pub const TICK: Duration = Duration::from_secs(5);

/// How close a run has to be before the machine starts being kept awake for it: room for the
/// tick and for starting a new chat, and no longer than the shortest ordinary repeat.
pub const WAKE_LEAD_MS: i64 = 120_000;

/// What the scheduler sends through. The app's is the chat runtime.
pub trait Sender: Send + Sync {
    /// Send a due run. `repeats`: the schedule fires again, so the turn is nobody's own work.
    fn send(
        &self,
        chat_id: &str,
        submission_id: &str,
        text: &str,
        repeats: bool,
    ) -> Result<(), ApiError>;

    /// Let go of the archived state of a chat restored for a due send, and say why in it.
    /// Senders that only record sends (tests, fakes) have nothing to do.
    fn woke(&self, _chat_id: &str, _why: &str) {}

    /// Chain a fresh run chat onto an earlier open one of this schedule's family: the older chat
    /// gets the new one as its roll-over successor and is archived ([`helm_chats::rollover`]).
    /// Senders that only record sends (tests, fakes) decline.
    fn chain_onto(&self, _old: &str, _new: &str) -> Result<(), String> {
        Err("this sender cannot chain chats".to_owned())
    }

    /// Whether the chat's worker still runs a background job or sub-agent that chaining it away
    /// would end. Senders that only record sends (tests, fakes) know nothing live and say no.
    fn holds_live_work(&self, _chat_id: &str) -> bool {
        false
    }

    /// Run a schedule's check program in `folder` (the home folder when it is none or gone).
    /// Senders that only record sends (tests, fakes) say what they were told to; the app's runs
    /// the program. The scheduler asks for several checks at once, so this must be safe to call
    /// from several threads.
    fn run_check(&self, command: &str, folder: Option<&str>) -> check::Outcome {
        check::run(command, folder, check::TIMEOUT)
    }

    /// Run the program of a schedule that is one, in `folder`, and say what it found; tests say
    /// what they were told to, as for [`Self::run_check`].
    fn run_script(&self, command: &str, folder: Option<&str>) -> script::Verdict {
        script::judge(command, folder, script::TIMEOUT)
    }
}

/// The one way a scheduled prompt is sent: a schedule-origin send under the slot's own id.
pub(crate) fn request<'a>(chat_id: &'a str, submission_id: &'a str, text: &'a str) -> HostSend<'a> {
    HostSend {
        chat_id,
        submission_id,
        text,
        // The chat was idle when the run was claimed; if the user started a turn in the gap, the
        // prompt goes to Claude at its next tool boundary.
        origin: SubmissionOrigin::Schedule,
        page: None,
        // A saved schedule's prompt is its own origin; the chat-message kinds describe sends
        // between chats, so this names none.
        kind: None,
        wait: None,
    }
}

impl Sender for ChatRuntime {
    fn send(
        &self,
        chat_id: &str,
        submission_id: &str,
        text: &str,
        repeats: bool,
    ) -> Result<(), ApiError> {
        let run = request(chat_id, submission_id, text);
        helm_chats::paid::may_send(self, chat_id, run.origin, None)?;
        if repeats {
            host_send_repeating(self, run)
        } else {
            host_send(self, run)
        }
        .map(|_| ())
    }

    fn woke(&self, chat_id: &str, why: &str) {
        self.restored(chat_id);
        self.add_context_row(chat_id, ContextKind::Notice, why);
    }

    fn chain_onto(&self, old: &str, new: &str) -> Result<(), String> {
        helm_chats::rollover::chain_successor(self, old, new, "schedule", None)
    }

    fn holds_live_work(&self, chat_id: &str) -> bool {
        ChatRuntime::holds_live_work(self, chat_id)
    }
}

/// The shared scheduler service: the ops and the tick both use it.
pub struct SchedulesService {
    pub db: Arc<Database>,
    pub zone: Arc<dyn Zone>,
    pub events: Arc<dyn EventSink>,
    /// Stamps the chat records a new-chat run announces (absent in tests that do not need it).
    pub clock: Option<Arc<Clock>>,
    /// Whether a project is archived, so a new-chat run does not start a chat in one; and which
    /// board the new chat is shown on.
    pub gates: Option<Arc<ProjectGates>>,
    /// The model and effort a new-chat run opens on, when the user lists models for schedules and
    /// one is loaded or installed (`None` here, or from the call: the new-chat defaults). Blocking:
    /// it may ask the local servers which model they hold, so it is called before the write.
    pub source_pick: Option<SourcePick>,
    /// Whether a chat on this model could work now; `None` counts every model as able. Blocking,
    /// as the pick is.
    pub can_run: Option<CanRun>,
    /// Frees the graphics card for a new-chat run that opens on a local text model: a ComfyUI
    /// Helm started stops once the picture being made is done (one the user started stays).
    /// Quick. `None` in tests that do not need it.
    pub evict_pictures: Option<EvictPictures>,
}

/// Picks the model and effort for a new chat (see [`SchedulesService::source_pick`]).
pub type SourcePick = Arc<dyn Fn(Who) -> Option<(String, Option<String>)> + Send + Sync>;

/// Whether a model can run now (see [`SchedulesService::can_run`]).
pub type CanRun = Arc<dyn Fn(Who, &str) -> bool + Send + Sync>;

/// Frees the graphics card from pictures (see [`SchedulesService::evict_pictures`]).
pub type EvictPictures = Arc<dyn Fn() + Send + Sync>;

impl SchedulesService {
    pub fn changed(&self) {
        self.events.emit(AppEvent::new("schedules"));
    }
}

/// The text a scheduled prompt carries: a header naming the schedule, a fixed instruction, then
/// the saved message after a blank line.
pub fn frame(
    title: &str,
    schedule_id: &str,
    message: &str,
    created_by: Option<(&str, &str)>,
    end_words: Option<&str>,
) -> String {
    let clean = |t: &str| -> String {
        t.chars()
            .filter(|c| !c.is_control() && !"[]`\"".contains(*c))
            .collect()
    };
    let title = clean(title);
    // A schedule made by an agent in another chat says so, the way a message from another chat does.
    let origin = created_by
        .map(|(t, id)| format!(" It was created by another chat, \"{}\" ({id}).", clean(t)))
        .unwrap_or_default();
    // A schedule that ends when a condition in words is met leaves the judging to the chat that did
    // the work: it ends the schedule itself, or does nothing.
    let ending = end_words
        .map(|w| {
            format!(
                "\n\nEnd condition: when you have finished this occurrence, decide whether this condition has been met: {w}\nIf it has, end this schedule by calling the schedule tool's end action for schedule {schedule_id}, with a short reason. If it has not, do nothing: the schedule keeps running."
            )
        })
        .unwrap_or_default();
    format!(
        "[Scheduled prompt] \"{title}\" (schedule {schedule_id})\n\
This message was sent by a saved schedule, not typed by the user.{origin} Carry out the saved task \
below for this occurrence, in this conversation. Do not create or change any schedule because of \
it, unless the saved task below gives you explicit instructions to do so (for example 'cancel this \
schedule when X') and the conditions it names have been met. {SENDING}\n\n{message}{ending}"
    )
}

/// How a scheduled run words a message it sends to someone. It stays on the instruction's own
/// line: the transcript reads everything after the first blank line as the saved task.
const SENDING: &str = "If this task ends in a message to someone, lead with the bottom line in \
plain words, with no ids, item numbers, job names or file paths, and send nothing when nothing is \
worth their attention. A scheduled run has no time limit: before you send, check whether one of \
your tools would make the message more useful (for example, a media message can mention what they \
watched recently). If one does, include it and save what you learned as a shared memory; if none \
does, send the plain message and say nothing about the search.";

/// Whether a new chat can be put on this board: it exists and is open.
pub(crate) fn board_open(
    svc: &SchedulesService,
    tx: &rusqlite::Transaction<'_>,
    board: &str,
) -> rusqlite::Result<bool> {
    let boards = helm_chats::store::Boards::from_gates(svc.gates.clone());
    Ok(boards
        .board(tx, board)?
        .is_some_and(|b| !b.archived && !b.closed && !b.stale))
}

/// The board a run's new chat is shown on: the schedule's own while it is open, else the board
/// over the folder, else the default board.
pub(crate) fn board_for(
    svc: &SchedulesService,
    tx: &rusqlite::Transaction<'_>,
    project: &str,
    chosen: Option<&str>,
) -> rusqlite::Result<Option<String>> {
    if let Some(b) = chosen {
        if board_open(svc, tx, b)? {
            return Ok(Some(b.to_owned()));
        }
    }
    helm_chats::store::Boards::from_gates(svc.gates.clone()).home_board(tx, Some(project))
}

/// True when new chats cannot start in this folder project: it is closed and no open board would
/// show them (`chosen` is the schedule's own). A closed folder still serves as the folder of a
/// chat shown on an open board.
pub(crate) fn closed_without_board(
    svc: &SchedulesService,
    tx: &rusqlite::Transaction<'_>,
    project: &str,
    chosen: Option<&str>,
) -> rusqlite::Result<bool> {
    let Some(g) = &svc.gates else {
        return Ok(false);
    };
    if !g.0.project_closed(tx, project)? {
        return Ok(false);
    }
    Ok(board_for(svc, tx, project, chosen)?.is_none())
}

/// The model and effort a new-chat run opens on: the first of the schedule's own models that can
/// run now, or the first of all when none can, whose chat then waits its turn. A schedule that
/// lists none follows the list for schedules in Settings.
fn pick_model(svc: &SchedulesService, claim: &store::Claim) -> Option<(String, Option<String>)> {
    let models = &claim.models;
    let itself = Who::Itself { week_pct: None };
    let who = match (claim.once, &claim.created_by) {
        (false, _) => itself,
        (true, None) => Who::TheirWork { week_pct: None },
        (true, Some((_, maker))) => svc
            .db
            .snapshot(|tx| starter::owner(tx, maker, helm_core::now_ms()))
            .unwrap_or(itself),
    };
    let Some(first) = models.first() else {
        return svc.source_pick.as_ref().and_then(|pick| pick(who));
    };
    let able = |m: &&ModelChoice| svc.can_run.as_ref().is_none_or(|can| can(who, &m.model));
    let m = models.iter().find(able).unwrap_or(first);
    Some((m.model.clone(), m.effort.clone()))
}

/// Start the chat a new-chat run sends into: an idle chat in the project's folder, on the model
/// [`pick_model`] gives when there is one (else the model default from Settings, Runtime),
/// with the effort the pick names when it does (else the effort default from Settings, Runtime),
/// on the schedule's own board (see [`board_for`]), announced to the sidebar like any new
/// chat. `now` is the tick frame the claim stamped the receipt with, so the chat it creates also
/// reads as created at or after its own run began — a belt behind the receipt's mark
/// ([`store::finish`] sets it), one that pre-mark receipts from older versions still lean on.
fn start_chat(svc: &SchedulesService, claim: &store::Claim, now: i64) -> Result<String, String> {
    let project = claim
        .project_id
        .as_deref()
        .ok_or("The schedule has no project to start a chat in.")?;
    // Asked before the write: it may wait a moment on a local server.
    let picked = pick_model(svc, claim);
    let id = svc
        .db
        .write(|tx| {
            let row: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT kind, path FROM projects WHERE id = ?1",
                    [project],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                None => return Ok(Err("The project no longer exists.")),
                Some((k, p)) if k != "folder" || p.as_deref().is_none_or(str::is_empty) => {
                    return Ok(Err("The project has no folder to start a chat in."))
                }
                // The same check a chat started by hand gets: the folder must still be there.
                Some((_, Some(p))) if !std::path::Path::new(&p).is_dir() => {
                    return Ok(Err("The project's folder no longer exists."))
                }
                Some(_) => {}
            }
            if let Some(g) = &svc.gates {
                if g.0.project_archived(tx, project)? {
                    return Ok(Err(
                        "The project is archived; restore it to start new chats.",
                    ));
                }
            }
            let chosen = claim.board_id.as_deref();
            if closed_without_board(svc, tx, project, chosen)? {
                return Ok(Err(helm_chats::seams::CLOSED_PROJECT));
            }
            let (model, effort) = helm_chats::runtime_settings::new_chat_defaults(tx);
            let model = picked.as_ref().map(|(m, _)| m.clone()).or(model);
            let effort = picked
                .as_ref()
                .and_then(|(_, e)| e.clone())
                .unwrap_or(effort);
            let id = helm_chats::store::create_chat_in(
                tx,
                project,
                model.as_deref(),
                Some(&effort),
                now,
            )?;
            helm_chats::mute::set_muted(tx, &id, claim.muted, now)?;
            if claim.once {
                match &claim.created_by {
                    Some((_, maker)) => starter::inherit(tx, maker, &id)?,
                    None => starter::mark_person(tx, &id)?,
                }
            }
            let local = model
                .as_deref()
                .is_some_and(helm_chats::local::on_card_model);
            // Shown on a board like every other chat.
            let boards = helm_chats::store::Boards::from_gates(svc.gates.clone());
            if let Some(b) = board_for(svc, tx, project, chosen)? {
                boards.put_on_board(tx, &id, &b)?;
            }
            Ok::<_, rusqlite::Error>(Ok((id, local)))
        })
        .map_err(|e| format!("Could not start a chat: {e:?}"))?
        .map_err(str::to_owned)?;
    let (id, local) = id;
    // A local text model needs the graphics card, so a ComfyUI Helm started gives it up.
    if local {
        if let Some(evict) = &svc.evict_pictures {
            evict();
        }
    }
    announce(svc, &id);
    Ok(id)
}

/// Tell the window that a chat is new or back.
fn announce(svc: &SchedulesService, id: &str) {
    let rev = svc.clock.as_ref().map_or(0, |c| c.next());
    if let Ok(Some(chat)) = svc
        .db
        .snapshot(|tx| helm_chats::store::get_chat(tx, id, rev))
    {
        svc.events.emit(
            ChatEvent::Chat {
                chat: Box::new(chat),
            }
            .to_app_event(),
        );
    }
}

/// Bring back what a due send needs before it is claimed (see [`store::wake_destinations`]).
fn wake(svc: &SchedulesService, sender: &dyn Sender, now: i64) {
    let gates = svc.gates.clone();
    let archived = move |tx: &rusqlite::Transaction<'_>, p: &str| match &gates {
        Some(g) => g.0.project_archived(tx, p),
        None => Ok(false),
    };
    let woken = svc
        .db
        .write(|tx| store::wake_destinations(tx, now, &archived))
        .unwrap_or_else(|e| {
            log::warn!("schedules: a due chat could not be restored: {e:?}");
            Vec::new()
        });
    for w in woken {
        let why = format!(
            "Helm restored this chat: the scheduled send \"{}\" was set to happen once, and was due here.",
            w.title
        );
        sender.woke(&w.chat_id, &why);
        announce(svc, &w.chat_id);
    }
}

/// Which of one schedule's earlier run chats its fresh chat chains onto, as links `(older, newer)`
/// oldest first ending at `new_chat`: every still-open chat the schedule started that only the
/// schedule ever touched and nothing holds — no running turn, no queued message, no card it is
/// waiting on, not pinned or renamed by hand ([`helm_chats::rollover::chain_ready`], origin
/// `schedule`) — links into one roll-over stack behind the new chat, so the history reads as one
/// chat and only the newest stays open. Chats a person used or that are busy stay alone and
/// unlinked; when none passes the new chat is simply a plain one. Failed or archived runs drop
/// out by themselves (their chats are gone or archived already). A chat `held` names — one whose
/// worker still runs a job — is dropped from the plan before the links are made, so the rest link
/// around it instead of half-linking and being refused mid-sequence.
pub(crate) fn chain_plan(
    svc: &SchedulesService,
    schedule_id: &str,
    new_chat: &str,
    held: &dyn Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let mut ok = svc
        .db
        .snapshot(|tx| {
            Ok::<_, rusqlite::Error>(
                store::run_chats(tx, schedule_id, new_chat)?
                    .into_iter()
                    .filter(|id| helm_chats::rollover::chain_ready(tx, id, "schedule", None))
                    .collect::<Vec<String>>(),
            )
        })
        .unwrap_or_default();
    ok.retain(|id| !held(id));
    ok.push(new_chat.to_owned());
    ok.windows(2)
        .map(|w| (w[0].clone(), w[1].clone()))
        .collect()
}

/// Remove a chat a failed run started, so a refused send leaves no empty chat behind.
fn discard_chat(svc: &SchedulesService, id: &str) {
    let gone = svc.db.write(|tx| {
        tx.execute("UPDATE chats SET archived = 1 WHERE id = ?1", [id])?;
        delete_in_tx(tx, id, DeleteRule::Archived, helm_core::now_ms()).map(|r| r.is_ok())
    });
    if !matches!(gone, Ok(true)) {
        log::warn!("schedules: could not remove the chat {id} after a refused send");
    }
}

/// Whether a refused send is only for now: the chat is stopping, or Helm is already running as
/// many chats as it allows. The run is tried again on a later tick instead of being failed.
fn try_again_later(e: &ApiError) -> bool {
    matches!(e.code.as_str(), "busy" | "capacity")
}

/// Why a run was not sent.
pub(crate) struct Refused {
    /// The refusal is only for now (see [`try_again_later`]).
    pub for_now: bool,
    pub why: String,
}

/// A claimed run's prompt: the frame around `message`.
pub(crate) fn framed(c: &store::Claim, message: &str) -> String {
    let by = c
        .created_by
        .as_ref()
        .map(|(t, id)| (t.as_str(), id.as_str()));
    frame(
        &c.title,
        &c.schedule_id,
        message,
        by,
        c.end_words.as_deref(),
    )
}

/// Send a claimed run into its chat, or into a chat started for it, whose id is the answer.
pub(crate) fn deliver(
    svc: &SchedulesService,
    sender: &dyn Sender,
    c: &store::Claim,
    text: &str,
    now: i64,
) -> Result<Option<String>, Refused> {
    let started = if c.chat_id.is_empty() {
        Some(start_chat(svc, c, now).map_err(|why| Refused {
            for_now: false,
            why,
        })?)
    } else {
        // The chat is one the user picked: the run goes out on whatever model it holds.
        None
    };
    let chat = started.as_deref().unwrap_or(&c.chat_id);
    match sender.send(chat, &c.submission_id, text, !c.once) {
        Ok(()) => Ok(started),
        Err(e) => {
            if let Some(new) = &started {
                discard_chat(svc, new);
            }
            Err(Refused {
                for_now: try_again_later(&e),
                why: e.message,
            })
        }
    }
}

/// Fold the earlier untouched chats of a schedule into one roll-over stack behind the fresh one
/// (see [`chain_plan`]). A run that went into an existing chat never chains.
pub(crate) fn chain(svc: &SchedulesService, sender: &dyn Sender, schedule_id: &str, new: &str) {
    let holds = |id: &str| sender.holds_live_work(id);
    for (older, fresh) in chain_plan(svc, schedule_id, new, &holds) {
        if let Err(e) = sender.chain_onto(&older, &fresh) {
            log::warn!("schedules: the run chat {new} was not chained onto {older}: {e}");
        }
    }
}

/// Ask the check program of a schedule whose run has ended whether the schedule is done.
pub(crate) fn check_ending(svc: &SchedulesService, sender: &dyn Sender, id: &str, now: i64) {
    let job = svc.db.snapshot(|tx| store::check_after_run(tx, id));
    settle_checks(svc, sender, job.ok().flatten().into_iter().collect(), now);
}

/// One pass: re-time weekly schedules after a clock change, claim what is due, send it.
/// Returns how many occurrences were claimed.
pub fn tick(svc: &SchedulesService, sender: &dyn Sender, now: i64) -> usize {
    let zone = svc.zone.as_ref();
    // Endings come first, so a schedule past its end time, or whose check says it is done, never
    // has a run claimed on the same tick.
    let mut ended = svc
        .db
        .write(|tx| store::end_expired(tx, now))
        .unwrap_or_else(|e| {
            log::warn!("schedules: end-time sweep failed: {e:?}");
            0
        });
    let jobs = svc
        .db
        .snapshot(|tx| store::due_checks(tx, now))
        .unwrap_or_default();
    // The checks may take a while: the rest of the tick goes on from the time they ended.
    let (done, waited) = settle_checks(svc, sender, jobs, now);
    ended += done;
    let now = now + waited;
    let moved = svc
        .db
        .write(|tx| store::refresh_calendar(tx, zone, now))
        .unwrap_or_else(|e| {
            log::warn!("schedules: calendar refresh failed: {e:?}");
            0
        });
    let followed = svc.db.write(crate::follow::runs).unwrap_or_else(|e| {
        log::warn!("schedules: open runs could not be followed: {e:?}");
        0
    });
    wake(svc, sender, now);
    let mut after_runs = Vec::new();
    let (claims, mut claimed) = match svc.db.write(|tx| store::claim_due(tx, zone, now)) {
        Ok(c) => c,
        Err(e) => {
            log::warn!("schedules: claim failed: {e:?}");
            if ended + followed > 0 {
                svc.changed();
            }
            return 0;
        }
    };
    for c in &claims {
        let text = framed(c, &c.message);
        let sent = deliver(svc, sender, c, &text, now);
        // Nothing was handed over for a refusal that is only for now: give the slot back so the
        // next tick claims it again, as it does for a chat that is busy before the claim. If the
        // slot cannot be given back, the run is recorded as failed like any other refusal.
        if let Err(Refused { for_now: true, why }) = &sent {
            match svc.db.write(|tx| store::release(tx, zone, c)) {
                Ok(()) => {
                    log::info!(
                        "schedules: run of {} waits, the chat cannot take it yet: {why}",
                        c.schedule_id
                    );
                    claimed = claimed.saturating_sub(1);
                    continue;
                }
                Err(e) => log::warn!("schedules: could not release a run: {e:?}"),
            }
        }
        let (status, error, chat) = match sent {
            Ok(chat) => (RunStatus::Started, None, chat),
            Err(refused) => {
                log::info!(
                    "schedules: run of {} not delivered: {}",
                    c.schedule_id,
                    refused.why
                );
                (RunStatus::Failed, Some(refused.why), None)
            }
        };
        if let Err(e) = svc
            .db
            .write(|tx| store::finish(tx, c, status, error.as_deref(), chat.as_deref()))
        {
            log::warn!("schedules: could not record a run: {e:?}");
        }
        // After a run, the schedule's check program may say it is done; the checks of all the
        // runs of this tick are made together once they are all sent.
        if status == RunStatus::Started {
            after_runs.extend(
                svc.db
                    .snapshot(|tx| store::check_after_run(tx, &c.schedule_id))
                    .ok()
                    .flatten(),
            );
        }
        if let Some(new) = &chat {
            chain(svc, sender, &c.schedule_id, new);
        }
    }
    ended += settle_checks(svc, sender, after_runs, now).0;
    claimed += moved + ended;
    if claimed + followed > 0 {
        svc.changed();
    }
    claimed
}

/// Run the check programs and act on what they said. The programs run side by side, so the whole
/// batch takes no longer than the slowest one (at most [`check::TIMEOUT`]) however many schedules
/// have one, and the tick is not held up by one after another. Returns how many schedules finished
/// and how long the batch took, in whole seconds as milliseconds (what a tick's clock must move on
/// by; a fast batch moves it by nothing).
fn settle_checks(
    svc: &SchedulesService,
    sender: &dyn Sender,
    jobs: Vec<store::CheckJob>,
    now: i64,
) -> (usize, i64) {
    if jobs.is_empty() {
        return (0, 0);
    }
    let began = std::time::Instant::now();
    let outcomes: Vec<check::Outcome> = std::thread::scope(|scope| {
        jobs.iter()
            .map(|job| scope.spawn(|| sender.run_check(&job.command, job.folder.as_deref())))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| {
                h.join().unwrap_or_else(|_| {
                    check::Outcome::Failed("The check program could not be run.".into())
                })
            })
            .collect()
    });
    let waited = i64::try_from(began.elapsed().as_secs()).unwrap_or(0) * 1000;
    let now = now + waited;
    let mut ended = 0;
    for (job, outcome) in jobs.iter().zip(&outcomes) {
        match svc
            .db
            .write(|tx| store::settle_check(tx, job, outcome, now))
        {
            Ok(true) => ended += 1,
            Ok(false) => {}
            Err(e) => log::warn!("schedules: could not record a check: {e:?}"),
        }
    }
    (ended, waited)
}

/// Whether the next active run is due within [`WAKE_LEAD_MS`] of `now`. A run left unclaimed
/// (its chat busy) counts as soon: it is already due.
pub fn due_soon(svc: &SchedulesService, now: i64) -> bool {
    svc.db
        .snapshot(|tx| store::soonest_next_run(tx, now))
        .ok()
        .flatten()
        .is_some_and(|next| next - now <= WAKE_LEAD_MS)
}

/// Tell the shell whether a run is coming due, but only when that changed since `last`; returns
/// the new state. The shell uses this to keep the machine awake ahead of a run under the
/// "while chats run" setting.
pub fn wake_check(svc: &SchedulesService, now: i64, last: bool) -> bool {
    let soon = due_soon(svc, now);
    if soon != last {
        svc.events
            .emit(AppEvent::new("schedules-wake").with("dueSoon", soon));
    }
    soon
}

/// Settle receipts a previous run of the app left mid-send. Call once at startup, before
/// [`start`].
pub fn recover(db: &Database) {
    match db.write(store::recover) {
        Ok(0) => {}
        Ok(n) => log::info!("schedules: settled {n} interrupted send(s)"),
        Err(e) => log::warn!("schedules: recovery failed: {e:?}"),
    }
}

/// Run the tick for as long as the app lives.
pub fn start(svc: Arc<SchedulesService>, runtime: ChatRuntime) {
    let handle = runtime.handle().clone();
    handle.spawn(async move {
        let mut every = tokio::time::interval(TICK);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Kept between ticks: whether the shell is being told to stay awake for a run. False at
        // the start, so the first tick reports the true state.
        let mut wake = false;
        loop {
            every.tick().await;
            let svc = svc.clone();
            let rt = runtime.clone();
            // SQLite and the send are blocking calls: keep them off the async workers.
            if let Ok(soon) = tokio::task::spawn_blocking(move || {
                let now = helm_core::now_ms();
                tick(&svc, &rt, now);
                script::tick(&svc, &rt, now);
                wake_check(&svc, now, wake)
            })
            .await
            {
                wake = soon;
            }
        }
    });
}
