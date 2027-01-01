//! The per-chat worker actor.
//!
//! One task per chat. It owns the worker link, the in-flight command table, the live streaming
//! rows, the live tools, the pending interactions and the timers, and it is the only writer of
//! its chat's session log. It selects over host commands, worker output, the 80 ms flush tick and
//! the next timer.
//!
//! This file holds the actor's state, its loop, its commands and its timers. What it does is
//! beside it, one file each: `worker` (the process), `starting` and `sending` (a message on its
//! way), `output` and `transcript` (what comes back), `switching`, `stopping`, `ending`,
//! `holds`, `activity` and `subagents`.
//!
//! Rules it enforces:
//! - `get_state` is answered before anything else is written to the worker; commands wait.
//! - A message Claude never read is never lost: when its worker goes away, never starts or does not
//!   answer, it is `saved` again and goes with the next try ([`crate::recovery`]). Only a message
//!   the person stopped before it was read, or one in an archived chat, reads "not sent" instead.
//! - Stop sends `abort`; a clean settle is `stopped`, anything else `interrupted`. Messages
//!   Claude had not read when the Stop landed are handed over again at once, as the next turn;
//!   they are never held and never dropped. No settle within the stop limit closes the worker.
//! - Streaming rows are flushed every 80 ms while dirty with one `message` event per flush; tool
//!   start and end are written as they happen.
//! - A model or effort change not acknowledged within 10 s fails the run.
//! - The wait limit arms for the user's accepted steers only and retries while the worker answers
//!   `waiting`.

use crate::outcome::{Ended, TurnOutcome};
use crate::runtime::{ActorHandle, Live, Shared, SpawnRequest, WorkerLink};
use crate::selfarchive::Leaving;
use crate::session_log::{
    self, ClaudeBinding, ContextEntry, Entry, Header, MessageEntry, RowWrite, SessionLog, ToolEntry,
};
use crate::store;
use crate::types::*;
use helm_workers::WorkerOutput;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

mod activity;
mod ending;
mod holds;
mod output;
mod sending;
mod starting;
mod stopping;
mod subagents;
mod switching;
mod transcript;
mod worker;

pub(crate) enum Cmd {
    /// Send this saved submission to the worker now.
    Dispatch(String),
    Stop {
        reply: oneshot::Sender<ChatStatus>,
    },
    /// Stop, and do not send again what Claude had not read: it reads "not sent" instead. For a
    /// stop that is not the user's own (a roll over), which must not start
    /// the next turn by itself.
    StopNoResend {
        reply: oneshot::Sender<ChatStatus>,
    },
    /// An `extension_ui_response` (fields without `type`).
    Answer(Map<String, Value>),
    ApplyModel {
        model: Option<String>,
        effort: Option<String>,
    },
    ToolStop {
        tool_call_id: String,
        reply: oneshot::Sender<Result<bool, String>>,
    },
    Compact {
        reply: oneshot::Sender<Result<(), String>>,
    },
    Withdraw {
        submission_id: String,
        reply: oneshot::Sender<Result<bool, String>>,
    },
    /// Quit: shut the worker down and answer once it has exited.
    Shutdown {
        reply: oneshot::Sender<()>,
    },
    /// Quit timed out: end the worker tree now.
    Terminate,
    /// Idle over the cap: shut the worker down.
    Retire,
    /// The chat was archived (its row is already marked): stop a running turn in the background,
    /// kill the worker if the stop is slow, then close it. Nothing waits on the answer.
    Archived,
    /// The chat was restored while a worker was still winding down from its archive.
    Restored,
    /// The queue moved this chat's held start to a new place in line (the row is already
    /// written; this keeps the actor's own place in step with it).
    QueueSeq(u64),
    /// The queue cancelled this chat's held start: the waiting sends go back to their owners,
    /// the hold and its record go (a hand park stays when `keep_park` says so).
    QueueCancel {
        /// The chat stands parked by hand: what waits goes back, the park stays.
        keep_park: bool,
    },
    /// The queue's Start anyway: this chat's waiting send goes ahead even while the Claude plan
    /// windows read full. A per-chat one-shot — the start it opens consumes it, so the next
    /// send is held again like anyone else's.
    QueueStartAnyway,
    /// Hand over again whatever this chat holds that nothing is moving: a send parked at the
    /// start that no turn is waiting on, and saved sends that never went to Claude. The user's
    /// Send again asks for it (`auto` false); the maintenance tick asks when it finds saved
    /// sends on a chat that is doing nothing (`auto` true), and says so in the log.
    Unstick {
        auto: bool,
    },
    /// The maintenance tick for a local chat: whether its helpers' server still answers.
    HelpersCheck,
    /// Hand over everything saved and unsent, in order, if the chat is doing nothing: the next
    /// try after a failure ([`crate::recovery`]).
    HandOver,
    /// The maintenance tick: refresh the chat's live state, and mark it stalled if it has had
    /// no output for `after` (longer for a chat on a local model server, which answers one
    /// request at a time and gaps between outputs in between).
    StallCheck {
        after: std::time::Duration,
        local_after: std::time::Duration,
    },
    /// Apply the staged edit once the worker has closed, then send its submission.
    ApplyEdit,
    /// The send behaviour changed.
    SendBehavior(SendBehavior),
    /// Re-read the model catalogue from the live worker's `get_state`; answers whether it did.
    RefreshCatalogue {
        reply: oneshot::Sender<bool>,
    },
    /// Ask the live worker what the plan has left. No answer comes when it cannot say.
    PlanUsage {
        reply: oneshot::Sender<Value>,
    },
    /// A line for the worker from another crate (`WorkerBroadcast`); held until it is ready.
    WorkerLine(Value),
    /// A line for the transcript (a context row), written in order with the chat's own rows.
    ContextRow {
        kind: ContextKind,
        text: String,
        /// The roll-over numbers a notice row carries for its hover detail; absent otherwise.
        roll: Option<crate::types::RollInfo>,
        /// The message a Telegram row records, so it shows as the message it was; absent
        /// otherwise. Boxed as `GateVerdict` boxes its outcome: the enum travels back out of a
        /// full channel, and a variant this size would make that trip heavy.
        telegram: Option<Box<crate::types::TelegramSent>>,
    },
    /// Start the worker ahead of the first send ([`crate::runtime::ChatRuntime::prewarm`]):
    /// `get_state` only, so Claude Code's start-up runs while the user types.
    Prewarm,
    /// Prepare this local chat's model for its next turn while the user types
    /// ([`crate::runtime::ChatRuntime::warm`]): the same preparation a send makes, but no turn
    /// opens and no worker starts. A send that comes while it runs joins it.
    Warm,
    /// AFK just turned on: run the interactions already waiting past the AFK policy.
    AfkSweep,
    /// The question gate answered a card it was holding. The actor is that card's only owner,
    /// so every race (the user answered first, the card went away) settles here; `reply` gets
    /// whether the verdict was applied.
    GateVerdict {
        interaction_id: String,
        outcome: Box<crate::seams::GateOutcome>,
        reply: std::sync::mpsc::Sender<bool>,
    },
    /// The stop judge answered for the held end of the turn `run_id` names. The actor owns the
    /// hold, so every race (a message was sent, the deadline passed, a later turn began) settles
    /// here; `reply` gets whether the verdict was applied.
    StopVerdict {
        run_id: String,
        outcome: crate::seams::StopOutcome,
        reply: std::sync::mpsc::Sender<bool>,
    },
    /// A local chat's model is being made ready for the turn `token` names: a line to show.
    LocalNote {
        token: u64,
        text: String,
    },
    /// What this chat's turn waits for on the graphics card, or `None` once its model is there.
    CardWait(Option<String>),
    /// That preparation finished: the name the worker should ask the server for, or why no turn
    /// starts.
    LocalPrepared {
        token: u64,
        result: Result<String, String>,
    },
}

pub(crate) const STOP_TIMEOUT_ERROR: &str =
    "The task did not stop within 60 seconds, so Helm closed it.";
/// Why a turn was stopped when its chat was archived.
pub(crate) const ARCHIVE_STOP_NOTE: &str = "Stopped because the chat was archived.";
pub(crate) const ACK_TIMEOUT_ERROR: &str =
    "Claude Code did not confirm the message in time, so Helm closed it.";
pub(crate) const MODEL_ACK_ERROR: &str =
    "Claude Code did not confirm the model or effort change within 10 seconds.";
/// Why a stop that could not close its worker was ended anyway.
pub(crate) const STOP_KILL_FAILED_ERROR: &str =
    "The worker did not close when Helm stopped it. The chat was released; the next message starts a new worker.";

/// Why a chat's start was ended: Claude Code never showed any sign of reading the message.
pub(crate) fn start_timeout_error(limit: std::time::Duration) -> String {
    format!(
        "Claude Code did not start within {} seconds, so Helm closed it.",
        limit.as_secs()
    )
}

/// How long a turn keeps asking a local model server that is gone or broken, before the turn is
/// ended and the chat goes on as after any other failure. Claude Code itself would ask for hours.
const SERVER_DOWN: std::time::Duration = std::time::Duration::from_secs(3 * 60);

enum Pending {
    Ready,
    Prompt {
        submission_id: String,
    },
    Abort,
    Model,
    Withdraw {
        submission_id: String,
        reply: oneshot::Sender<Result<bool, String>>,
    },
    DeliverNow {
        submission_id: String,
    },
    ToolStop {
        reply: oneshot::Sender<Result<bool, String>>,
    },
    Compact {
        reply: oneshot::Sender<Result<(), String>>,
    },
    Catalogue {
        reply: oneshot::Sender<bool>,
    },
    PlanUsage {
        reply: oneshot::Sender<Value>,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum Timer {
    Ack(String),
    ModelAck(String),
    /// A turn's opening message went to the worker, and nothing yet shows Claude Code read it.
    StartReady,
    StopDeadline,
    /// Claude Code keeps asking a local model server that answers with nothing but errors.
    ServerDown,
    WaitLimit(String),
    /// A held question-card's hold ends: the card becomes a normal card. One per held card.
    GateDeadline(String),
    /// A held turn end's check ends: the chat finishes as it would have with no judge.
    StopCheck,
}

/// Whether the server a chat's helpers run on answers.
#[derive(Default)]
struct HelpersServer {
    asking: bool,
    /// When it was first asked without an answer, and not answered since.
    down_since: Option<Instant>,
}

/// A turn end the stop judge is holding: the turn's finish is not announced until the judge
/// answers, a message is sent, or the hold runs out.
struct StopHold {
    run_id: String,
}

struct LiveMsg {
    role: MessageRole,
    text: String,
    thinking: String,
    timestamp: i64,
    /// The row as last written to the database, and when (streaming writes are throttled).
    row: Option<MessageRow>,
    written: Option<Instant>,
}

struct LiveToolRec {
    name: String,
    args: String,
    summary: String,
    started_at: i64,
    stoppable: bool,
}

struct StopState {
    replies: Vec<oneshot::Sender<ChatStatus>>,
    /// Unread messages go to Claude again once the stop settles. Any stop that asks for no resend
    /// turns it off for all the stops waiting on this one.
    resend: bool,
    /// The turn never began, so the worker is closed rather than asked to abort: a worker that
    /// never got going cannot be trusted to say it has stopped.
    close_worker: bool,
    /// A model or effort switch made this stop to carry the turn on at its step, and nothing else
    /// asked for it since. A Stop, an archive or a quit joining it turns this off: the turn then
    /// ends there, and the switch waits for the next send.
    switch: bool,
}

/// A change a running turn takes at its next step by being stopped there and carried on, because
/// the worker cannot take it in mid-turn: a new provider (or local model), which needs a fresh
/// worker, or a local chat's new effort, whose thinking budget Claude Code keeps for a turn's
/// whole length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepSwitch {
    Provider,
    Effort,
}

impl StepSwitch {
    /// The note the turn that carries on opens with. It is Helm's, not the user's: the bracketed
    /// start keeps it out of the transcript, where the notice row says what happened instead.
    fn carry_on_text(self) -> &'static str {
        match self {
            Self::Provider => "[Model changed] This chat was moved to another model while you were working, so that turn was stopped after its last step. Carry on with the task from where it left off: everything up to that point, tool results included, is above.",
            Self::Effort => "[Effort changed] This chat's effort was changed while you were working, so that turn was stopped after its last step. Carry on with the task from where it left off: everything up to that point, tool results included, is above.",
        }
    }
}

struct Actor {
    sh: Arc<Shared>,
    chat_id: String,
    live: Arc<Mutex<Live>>,
    link: Option<Arc<dyn WorkerLink>>,
    /// The running worker has been told to shut down (a relaunch, an edit, a retirement or a
    /// quit) and has not exited yet: it is closing and must not be handed new work. A send that
    /// finds it starts a fresh worker instead.
    link_closing: bool,
    out: Option<mpsc::Receiver<WorkerOutput>>,
    ready: bool,
    deferred: Vec<Value>,
    next_id: u64,
    pending: HashMap<String, Pending>,
    timers: Vec<(Instant, Timer)>,
    run_id: Option<String>,
    /// The submission that opened the current turn. Until Claude has read it, a worker that dies
    /// is not a crash to carry on from: Claude never saw what it would be continuing.
    turn_opener: Option<String>,
    /// The submission that opened the current turn, for the turn's whole life ([`Self::turn_opener`]
    /// is only its life before Claude has read it). A provider switch that stops a quiet turn to
    /// restart it on the new model sends this one again.
    turn_opened_by: Option<String>,
    /// When a note about this chat going silent last reached its parent: one per hour at most.
    silent_noted_at: Option<Instant>,
    /// This child's last turn end was already reported to its parent as unfinished; set again
    /// only after the chat works once more ([`crate::childnote`]).
    unreported_noted: bool,
    /// When those notes reached the parent in the last hour: a child that never reports costs
    /// its parent at most [`UNREPORTED_NOTES_PER_HOUR`] turns an hour, however often it is nudged.
    unreported_at: Vec<Instant>,
    /// A local model's turn ended with a tool call written as text and the chat was sent the
    /// nudge ([`Self::markup_nudge`] is that message): a second such turn in a row raises the
    /// flag instead. Cleared by a turn that ends well, by the flag, and by any other message
    /// opening a turn.
    markup_nudged: bool,
    /// The submission id of the nudge sent for [`Self::markup_nudged`].
    markup_nudge: Option<String>,
    /// The open turn has produced something: an assistant message began or a tool call started.
    /// A turn that has acted is never opened again by a provider switch (its side effects would
    /// repeat); the change waits for the next idle point instead.
    turn_acted: bool,
    /// How many assistant messages and tool calls the open turn has begun. A turn refused for its
    /// model has begun one, the refusal ([`crate::model_refusal`]).
    turn_outputs: u32,
    /// The message sent again after its model was refused: once per message, so a second refusal
    /// is shown as the error it is.
    refused_once: Option<String>,
    /// The model Claude refused, after which the chat moved to another. A message that was already
    /// on its way may still open its turn on the old one, and be refused for it late.
    left_model: Option<String>,
    /// Messages sent again after such a late refusal: once each.
    late_again: HashSet<String>,
    /// How many processes the worker's kill-group held when the worker was ready and when the
    /// turn opened, whichever is larger: what a chat's own helpers (native tool servers, a
    /// language server) keep running all the time. Only a tree grown past it means something the
    /// chat started is still working.
    tree_base: u32,
    /// A provider switch stopped this turn to restart it: the submission to open the next turn
    /// once the stop has settled, on a fresh worker for the new model.
    switch_restart: Option<String>,
    /// A change the running turn takes at its next step ([`StepSwitch`]): waiting for a moment
    /// when no tool call, subagent, card or compaction is running ([`Self::switch_if_safe`]).
    switch_at_step: Option<StepSwitch>,
    /// That moment came and the turn is being stopped: once the stop settles, a note from Helm
    /// carries the turn on, on a fresh worker for a new provider.
    switch_continue: Option<StepSwitch>,
    /// Messages sent while a switch was pending or under way: kept from the old worker and the
    /// old settings, they follow the note that carries the turn on (or open the next turn).
    held_for_switch: Vec<String>,
    stopping: Option<StopState>,
    /// A Stop ended this run, so an exit before the next run is one Helm asked for, even once
    /// `stopping` has been settled (a worker that ends itself after an interrupt).
    stop_ended: bool,
    /// The worker has been told to close for the stop under way and the stop limit has since
    /// run out at least once, so the next expiry gives up on the worker rather than waiting on.
    stop_close_sent: bool,
    stream: HashMap<String, LiveMsg>,
    dirty: BTreeSet<String>,
    /// Streaming rows whose database copy is behind what the UI was sent.
    db_behind: BTreeSet<String>,
    tools: HashMap<String, LiveToolRec>,
    /// The newest call the last turn's end cut off, and when.
    tool_cut: Option<(Instant, (String, String))>,
    log: Option<SessionLog>,
    worker_error: Option<String>,
    last_error_row: Option<String>,
    /// Claude Code is trying a request again by itself: which attempt.
    retrying: Option<u32>,
    native_session: Option<String>,
    /// Claude Code's running usage totals after the last turn this worker reported (at launch:
    /// what the resumed session last reached), which the next turn's share is measured from.
    cost_base: Usage,
    shutdown_replies: Vec<oneshot::Sender<()>>,
    /// Host-tool calls still running, by request id (`chat_cancel` aborts them).
    host_calls: HashMap<String, tokio::task::AbortHandle>,
    retiring: bool,
    /// The chat is archived: a late event from the dying worker changes nothing the user sees
    /// (no completion, no unread mark) and nothing is sent.
    archived: bool,
    /// The held end of the last turn, while the stop judge decides about it.
    stop_hold: Option<StopHold>,
    finished: bool,
    /// The last worker output (or turn start).
    last_output: Instant,
    /// When this actor was made: what [`Self::place`] counts its times from.
    made: Instant,
    /// Its place in its local server's line.
    place: Option<crate::queue::Place>,
    /// The loading line says what the turn waits for on the graphics card.
    card_wait: bool,
    /// The number of running agents last written beside the chat (`chat_activity.helpers`).
    helpers_noted: std::sync::atomic::AtomicU32,
    /// When `chat_activity.last_activity_at` was last written (writes are at most every 15 s).
    activity_written: Option<Instant>,
    /// An edit waits for the worker to close.
    edit_waiting: bool,
    /// Sends that arrived while a quit or an edit was waiting for the worker to close: they are
    /// handed over once it has exited (an edit's new turn takes them), or left saved for the
    /// next start when the app is quitting.
    held_for_exit: Vec<String>,
    /// The message a closing worker did not take, which went to a new one.
    refused_closing: Option<String>,
    /// Whether Helm's web search was offered to the running worker's launch: the tool list is
    /// fixed when a worker starts, so when the user enters or forgets the search key or flips
    /// "Offer in Claude chats", this no longer matches and the worker is restarted (a changed
    /// MCP server set reaches a running worker over its own live config line instead).
    launched_web_tools: Option<bool>,
    /// The context window a local chat's running worker was launched with, as the server's
    /// last-seen answer gave it at the start. Claude Code compacts within the window it was
    /// started with, so a server that has since been restarted with another window gets a new
    /// worker before the next turn opens (see `local_window_moved`).
    launched_window: Option<u64>,
    /// That setting changed while a turn ran: relaunch at the next idle point.
    relaunch_on_idle: bool,
    /// The relaunch held for the idle point is a change of provider (Claude to a local model or
    /// back): a message that would open a turn must not go to the old worker meanwhile.
    provider_switch_pending: bool,
    /// Running subagents pushed off the live list by a 31st: kept so their end still reaches
    /// their tool row.
    evicted: Vec<Subagent>,
    /// The turn-opening send being timed, until its first output ([`crate::timeline`]).
    timeline: Option<crate::timeline::SendTimeline>,
    /// Steers the worker answered `waiting` for, logged to the same file until each is read.
    steer_waits: crate::timeline::SteerWaits,
    /// The last worker start that failed: pre-warm waits [`PREWARM_RETRY`] before trying again.
    spawn_failed_at: Option<Instant>,
    /// When the running worker was started, for the exit log.
    worker_started: Option<Instant>,
    /// This actor's own channel, held weakly, for work it hands to another thread.
    me: mpsc::WeakSender<Cmd>,
    /// A local chat's turn waiting for its model to be made ready.
    prepare: Option<Prepare>,
    /// A local chat's turn held at its very start because the server already carries the cap
    /// of working chats: the opening submission and those held behind it. The maintenance tick
    /// reopens it when a place frees.
    start_wait: Option<(String, Vec<String>)>,
    /// The queue's Start anyway, waiting to be spent: the next gate look for this chat answers
    /// the Claude plan windows as open, and the start that goes consumes it. Only this chat,
    /// only that one send.
    start_anyway: bool,
    prepare_count: u64,
    /// The submission that is opening its turn now that its preparation is done.
    opening: Option<String>,
    /// The model name the last preparation answered, for the worker started next.
    prepared: Option<String>,
    /// The server and model name the running worker was launched for; `None` for a Claude chat.
    launched_local: Option<(String, String)>,
    /// What the local server last said while helpers needed it.
    helpers_server: Arc<Mutex<HelpersServer>>,
    /// The chat's own model id (`local/<server>/<model>`) the running worker was launched for,
    /// before preparation renamed it; `None` for a Claude chat.
    launched_as: Option<String>,
    /// This worker's chat was told that pictures earlier in its conversation may make its model
    /// fail (see [`Self::warn_pictures_in_history`]); once per launch is enough.
    pictures_warned: bool,
    /// The prompt carrying a message fork's saved history, until the worker answers it.
    carry_in_flight: Option<String>,
    /// The live state the maintenance tick last published (the `chat_activity.state` mirror);
    /// only this actor writes it, so the cache needs no lock.
    state: Option<crate::types::ChatState>,
    /// A model warm-up ran (or was attempted) since this chat's last turn started; typing does
    /// not start another until one does.
    warmed: bool,
    /// When the last warm-up was attempted, for the gap between attempts.
    last_warm: Option<Instant>,
}

/// A local chat's turn that is waiting for its model: the submission that opens the turn and any
/// later sends held behind it. `sid` is `None` while a warm-up runs with no send yet: the first
/// send to arrive takes it over.
struct Prepare {
    token: u64,
    sid: Option<String>,
    /// The preparation has shown its loading line, so its end should clear it.
    line: bool,
    held: Vec<String>,
    /// The server and model this preparation is making ready. A warm-up whose chat has since been
    /// pointed at another model is out of date and must not answer for the send.
    target: (String, String),
}

/// The server and model name of a chat on a local model, if it is one.
fn local_of(chat: &ChatRecord) -> Option<(String, String)> {
    chat.model
        .as_deref()
        .and_then(crate::local::split)
        .map(|(s, m)| (s.to_owned(), m.to_owned()))
}

/// After a failed worker start, typing does not start another for this long (sends still do).
const PREWARM_RETRY: std::time::Duration = std::time::Duration::from_secs(30);
/// A local server's queue answer is read at most this often while a turn is open against it.
const QUEUE_STALE: std::time::Duration = std::time::Duration::from_secs(10);
/// How long the last good reading of a server's queue still counts after reads start failing: two
/// failed reads' worth. Past that the answer is unknown, not "still busy".
const QUEUE_KEEP: std::time::Duration = std::time::Duration::from_secs(30);

/// A remembered reading of a server's queue, only while it is recent enough to trust.
fn recent_reading(
    info: Option<crate::local::QueueInfo>,
    good_at: Option<Instant>,
) -> Option<crate::local::QueueInfo> {
    good_at.filter(|t| t.elapsed() < QUEUE_KEEP).and(info)
}
/// The most notes an unreported child's turn ends may send its parent in an hour.
const UNREPORTED_NOTES_PER_HOUR: usize = 3;
/// Typing does not start a second model warm-up within this long of the last one.
const WARM_MIN_GAP: std::time::Duration = std::time::Duration::from_secs(300);
/// The soft cap of this PC's chats a local model server carries before new local turns queue at
/// their start rather than piling onto the server (the stored `localChatCap` overrides; 0 is off).
/// A local server answers one request at a time, so this is how many chats can be "working"
/// there at once; the rest wait, visibly, with their place in line.
const DEFAULT_LOCAL_CAP: u64 = 3;
/// The least time between two notes from one child to its parent about the child being silent.
const SILENT_NOTE_GAP: std::time::Duration = std::time::Duration::from_secs(3600);

pub(crate) fn start(sh: Arc<Shared>, chat_id: String) -> ActorHandle {
    let (tx, rx) = mpsc::channel(64);
    let status = sh
        .db
        .snapshot(|t| store::get_chat(t, &chat_id, 0))
        .ok()
        .flatten()
        .map(|c| c.status)
        .unwrap_or(ChatStatus::Idle);
    let thread = sh
        .db
        .snapshot(|t| match store::get_chat(t, &chat_id, 0)? {
            Some(c) => crate::ops::stored_thread(t, &c, 0).map(Some),
            None => Ok(None),
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| ThreadState {
            chat_id: chat_id.clone(),
            status,
            permission_mode: None,
            interactions: vec![],
            live_tools: vec![],
            background_tasks: vec![],
            subagents: vec![],
            subagents_running: 0,
            compacting: None,
            loading: None,
            stop_check: None,
            capabilities: Capabilities::default(),
            send_behavior: crate::send_behavior::HOME_DEFAULTS,
            revision: 0,
        });
    let live = Arc::new(Mutex::new(Live {
        thread,
        has_worker: false,
        last_used: Instant::now(),
        stalled: false,
        skills: Vec::new(),
        context_gen: 0,
        local_model: None,
        server_id: None,
        turn_opened_ms: None,
        local_ahead: None,
        held_at_start: None,
        hold_class: None,
        hold_reason: None,
        hold_wait: None,
        hold_top: false,
    }));
    let actor = Actor {
        sh: sh.clone(),
        chat_id,
        live: live.clone(),
        link: None,
        link_closing: false,
        out: None,
        ready: false,
        deferred: Vec::new(),
        next_id: 0,
        pending: HashMap::new(),
        timers: Vec::new(),
        run_id: None,
        turn_opener: None,
        turn_opened_by: None,
        turn_acted: false,
        turn_outputs: 0,
        refused_once: None,
        left_model: None,
        late_again: HashSet::new(),
        tree_base: 2,
        silent_noted_at: None,
        unreported_noted: false,
        unreported_at: Vec::new(),
        markup_nudged: false,
        markup_nudge: None,
        switch_restart: None,
        switch_at_step: None,
        switch_continue: None,
        held_for_switch: Vec::new(),
        stopping: None,
        stop_ended: false,
        stop_close_sent: false,
        stream: HashMap::new(),
        dirty: BTreeSet::new(),
        db_behind: BTreeSet::new(),
        tools: HashMap::new(),
        tool_cut: None,
        log: None,
        worker_error: None,
        last_error_row: None,
        retrying: None,
        native_session: None,
        cost_base: Usage::default(),
        shutdown_replies: Vec::new(),
        host_calls: HashMap::new(),
        retiring: false,
        archived: false,
        stop_hold: None,
        finished: false,
        last_output: Instant::now(),
        made: Instant::now(),
        place: None,
        card_wait: false,
        helpers_noted: std::sync::atomic::AtomicU32::new(0),
        activity_written: None,
        edit_waiting: false,
        held_for_exit: Vec::new(),
        refused_closing: None,
        launched_web_tools: None,
        launched_window: None,
        relaunch_on_idle: false,
        provider_switch_pending: false,
        evicted: Vec::new(),
        timeline: None,
        steer_waits: Default::default(),
        spawn_failed_at: None,
        worker_started: None,
        me: tx.downgrade(),
        prepare: None,
        start_wait: None,
        start_anyway: false,
        prepare_count: 0,
        opening: None,
        prepared: None,
        launched_local: None,
        helpers_server: Default::default(),
        launched_as: None,
        pictures_warned: false,
        carry_in_flight: None,
        state: None,
        warmed: false,
        last_warm: None,
    };
    sh.handle.spawn(actor.run(rx));
    ActorHandle { tx, live }
}

async fn recv_out(out: &mut Option<mpsc::Receiver<WorkerOutput>>) -> Option<WorkerOutput> {
    match out {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Subagents kept on the live thread (the roster shows at most 30).
const MAX_SUBAGENTS: usize = 30;

/// The most pictures kept from one tool result.
const RESULT_IMAGES_MAX: usize = 6;

/// The most tool pictures one chat keeps; past this the oldest go, so a chat that screenshots
/// every step does not grow the attachments folder without bound.
const TOOL_PICTURES_PER_CHAT: i64 = 200;

/// A settled subagent's report on the live thread: a preview, since the whole thread is sent on
/// every change.
const LIVE_REPORT_BYTES: usize = 2 * 1024;
/// A settled subagent's report on its tool row.
const ROW_REPORT_BYTES: usize = 16 * 1024;

/// `subagents_running` follows every status change in the same lock, so no reader sees the two
/// disagree.
fn recount(t: &mut ThreadState) {
    t.subagents_running = t
        .subagents
        .iter()
        .filter(|s| s.status == SubagentStatus::Running)
        .count() as u32;
}

fn set_report(s: &mut Subagent, report: Option<&str>, max: usize) {
    s.report = report.map(|r| session_log::cut(r, max).to_owned());
    s.report_truncated = report.is_some_and(|r| r.len() > max);
}

/// The scope a reported skill carries: `helm-skill` when it is one of Helm's own (the CLI may
/// show it under the plugin's own prefix, e.g. `helm:run-tests`), `personal` or `project` for a
/// name under those prefixes, empty for every other source.
fn helm_skill_scope(own: &[String], name: &str) -> &'static str {
    let lower = name.to_lowercase();
    let bare = lower.strip_prefix("helm:").unwrap_or(&lower);
    if own.iter().any(|o| o == bare || o == &lower) {
        "helm-skill"
    } else if lower.starts_with("personal:") {
        "personal"
    } else if lower.starts_with("project:") {
        "project"
    } else {
        ""
    }
}

fn str_of(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_owned)
}

fn now() -> i64 {
    helm_core::now_ms()
}

impl Actor {
    async fn run(mut self, mut rx: mpsc::Receiver<Cmd>) {
        let mut flush = tokio::time::interval(self.sh.cfg.limits.flush);
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let next = self.timers.iter().map(|(t, _)| *t).min();
            tokio::select! {
                cmd = rx.recv() => match cmd {
                    Some(c) => self.on_cmd(c),
                    None => break,
                },
                out = recv_out(&mut self.out) => self.on_output(out),
                _ = async { match next { Some(t) => tokio::time::sleep_until(t).await, None => std::future::pending().await } } => self.on_timers(),
                _ = flush.tick(), if !self.dirty.is_empty() || !self.db_behind.is_empty() => self.flush(),
            }
            if self.finished {
                break;
            }
        }
        // However the actor ended, a turn end it was holding still finishes (once).
        self.release_stop_hold(true);
        self.sh.actors.lock().unwrap().remove(&self.chat_id);
        // Its blocking requests (if any) leave the waiting tracker with it.
        crate::attention::publish(&self.sh);
    }

    // ------------------------------------------------------------------ plumbing

    fn write<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Option<T> {
        #[cfg(test)]
        write_counts::bump(&self.chat_id);
        match self.sh.db.write(f) {
            Ok(v) => Some(v),
            Err(e) => {
                log::error!("chat {}: database write failed: {e}", self.chat_id);
                None
            }
        }
    }

    fn emit(&self, e: ChatEvent) {
        self.sh.events.emit(e.to_app_event());
    }

    fn emit_chat(&self) {
        let rev = self.sh.clock.next();
        if let Ok(Some(chat)) = self
            .sh
            .db
            .snapshot(|t| store::get_chat(t, &self.chat_id, rev))
        {
            self.live.lock().unwrap().thread.status = chat.status;
            self.emit(ChatEvent::Chat {
                chat: Box::new(chat),
            });
        }
    }

    /// Tell the UI what is in flight for this chat: sent but not yet read by Claude, or left
    /// over and recoverable.
    fn emit_pending(&self) {
        let rev = self.sh.clock.next();
        if let Ok(pending) = self.sh.db.snapshot(|t| store::pending(t, &self.chat_id)) {
            self.emit(ChatEvent::Pending {
                chat_id: self.chat_id.clone(),
                revision: rev,
                pending,
            });
        }
    }

    fn emit_thread(&self) {
        self.emit_thread_with(true);
    }

    /// `publish` recomputes the attention summary too; subagent steps skip it, as they change
    /// nothing it reads and arrive up to twice a second per agent.
    fn emit_thread_with(&self, publish: bool) {
        let rev = self.sh.clock.next();
        let thread = {
            let mut live = self.live.lock().unwrap();
            live.thread.revision = rev;
            recount(&mut live.thread);
            live.thread.live_tools = {
                let mut v: Vec<LiveTool> = self
                    .tools
                    .iter()
                    .map(|(id, t)| LiveTool {
                        tool_call_id: id.clone(),
                        name: t.name.clone(),
                        summary: (!t.summary.is_empty()).then(|| t.summary.clone()),
                        started_at: t.started_at,
                        stoppable: t.stoppable,
                    })
                    .collect();
                v.sort_by_key(|t| t.started_at);
                v
            };
            live.thread.clone()
        };
        self.emit(ChatEvent::Thread {
            chat_id: self.chat_id.clone(),
            thread,
        });
        self.note_helpers();
        // Interactions feed the waiting tracker.
        if publish {
            crate::attention::publish(&self.sh);
        }
    }

    fn emit_rows(&self, keys: &[String]) {
        let rows: Vec<MessageRow> = self
            .sh
            .db
            .snapshot(|t| {
                let mut v = Vec::new();
                for k in keys {
                    if let Some(r) = store::message_by_key(t, &self.chat_id, k)? {
                        v.push(r);
                    }
                }
                Ok::<_, rusqlite::Error>(v)
            })
            .unwrap_or_default();
        if rows.is_empty() {
            return;
        }
        let rev = self.sh.clock.next();
        self.emit(ChatEvent::Message {
            chat_id: self.chat_id.clone(),
            revision: rev,
            rows,
        });
    }

    fn set_status(&self, status: ChatStatus, error: Option<&str>) {
        let id = self.chat_id.clone();
        self.write(|t| Self::set_status_in(t, &id, status, error));
        self.after_status(status);
    }

    /// The database half of a status change, so a caller can fold it into a bigger transaction.
    fn set_status_in(
        t: &rusqlite::Transaction<'_>,
        id: &str,
        status: ChatStatus,
        error: Option<&str>,
    ) -> rusqlite::Result<()> {
        store::set_status(t, id, status, error, now())?;
        // Entering an active or stopped state drops the completion.
        if status.is_busy() || status == ChatStatus::Stopped {
            crate::manage::drop_completion(t, id)?;
        }
        Ok(())
    }

    /// The in-memory and event half of a status change, run after the write has committed.
    fn after_status(&self, status: ChatStatus) {
        let busy = status.is_busy();
        let server = if busy {
            self.chat().and_then(|c| local_of(&c)).map(|(s, _)| s)
        } else {
            None
        };
        let waited = {
            let mut live = self.live.lock().unwrap();
            live.thread.status = status;
            if busy {
                if live.turn_opened_ms.is_none() {
                    // The turn opened: when, and which server its request is bound for, so other
                    // chats on the same server can count how many of us would be answered first.
                    live.turn_opened_ms = Some(now());
                    live.server_id = server;
                }
                None
            } else {
                live.turn_opened_ms = None;
                // `server_id` stays: a helper left running still works on that server.
                live.held_at_start = None;
                live.hold_class = None;
                // The waiting flag belongs to the turn; it is gone with it.
                live.local_ahead.take()
            }
        };
        if waited.is_some() {
            let id = self.chat_id.clone();
            self.write(|t| {
                t.execute(
                    "UPDATE chat_activity SET local_ahead = NULL, queue_reason = NULL WHERE chat_id = ?1",
                    [&id],
                )
            });
        }
        if !busy {
            // A turn start that was held is over the moment a turn ends or settles: the hold
            // row goes with it (a hand-parked chat keeps its row, for the next start to obey).
            if self.live.lock().unwrap().hold_reason.take().is_some() {
                let id = self.chat_id.clone();
                self.write(|t| {
                    t.execute(
                        "UPDATE chat_activity SET queue_reason = NULL WHERE chat_id = ?1",
                        [&id],
                    )
                });
            }
            crate::queue::clear_auto_hold(&self.sh.db, &self.chat_id);
        }
        if !status.is_busy() && self.live.lock().unwrap().stalled {
            // A turn that ends is no longer stalled.
            self.set_stalled(false);
        }
        self.emit_chat();
        crate::attention::publish(&self.sh);
        // A status change is exactly what the build queue wants to hear about: a finished
        // tree should settle its entry at once, not on the next minute.
        self.sh.build_queue_poke.notify_one();
    }

    fn status(&self) -> ChatStatus {
        self.live.lock().unwrap().thread.status
    }

    fn touch(&self) {
        self.live.lock().unwrap().last_used = Instant::now();
    }

    fn add_timer(&mut self, after: std::time::Duration, t: Timer) {
        self.timers.push((Instant::now() + after, t));
    }

    fn clear_timer(&mut self, pred: impl Fn(&Timer) -> bool) {
        self.timers.retain(|(_, t)| !pred(t));
    }

    fn new_id(&mut self) -> String {
        self.next_id += 1;
        format!("h{}", self.next_id)
    }

    /// Write a command now if the worker is ready, else after `get_state` answers.
    fn send(&mut self, cmd: Value) {
        if self.ready {
            if let Some(l) = &self.link {
                if !l.send(&cmd) {
                    log::warn!("chat {}: worker stdin closed", self.chat_id);
                }
            }
        } else {
            self.deferred.push(cmd);
        }
    }

    fn request(&mut self, mut cmd: Value, p: Pending) -> String {
        let id = self.new_id();
        cmd["id"] = json!(id);
        self.pending.insert(id.clone(), p);
        self.send(cmd);
        id
    }

    fn chat(&self) -> Option<ChatRecord> {
        self.sh
            .db
            .snapshot(|t| store::get_chat(t, &self.chat_id, 0))
            .ok()
            .flatten()
    }

    fn session_log(&mut self) -> Option<&mut SessionLog> {
        if self.log.is_none() {
            let chat = self.chat()?;
            let header = Header {
                version: session_log::FORMAT_VERSION.into(),
                chat_id: self.chat_id.clone(),
                harness: "claude".into(),
                cwd: chat.cwd.clone(),
                created_at: chat.created_at,
            };
            match SessionLog::open(&self.sh.cfg.sessions(), &header) {
                Ok((log, _)) => self.log = Some(log),
                Err(e) => {
                    log::error!("chat {}: session log unavailable: {e}", self.chat_id);
                    return None;
                }
            }
        }
        self.log.as_mut()
    }

    /// Append to the session log, then project into the database, then emit the row.
    fn record(&mut self, mut entry: Entry) {
        let key = entry.id().to_owned();
        if let Some(log) = self.session_log() {
            if let Err(e) = log.append(&mut entry) {
                log::error!("chat {}: session log append failed: {e}", self.chat_id);
            }
        }
        let raw = serde_json::to_value(&entry).unwrap_or(Value::Null);
        let rev = self.sh.clock.next();
        let artifacts = self.sh.cfg.artifacts();
        let id = self.chat_id.clone();
        if let Some(obj) = raw.as_object() {
            self.write(|t| session_log::project(t, &artifacts, &id, obj, rev));
        }
        if !matches!(entry, Entry::Usage(_)) {
            self.emit_rows(&[key]);
        }
    }

    fn context_row(&mut self, kind: ContextKind, text: &str) {
        self.context_row_with_roll(kind, text, None, None);
    }

    /// A context row carrying the roll-over numbers its hover detail reads, and, for a Telegram
    /// row, the message it records.
    fn context_row_with_roll(
        &mut self,
        kind: ContextKind,
        text: &str,
        roll: Option<crate::types::RollInfo>,
        telegram: Option<Box<crate::types::TelegramSent>>,
    ) {
        self.context_row_keyed("", kind, text, roll, telegram);
    }

    /// A context row with a chosen id: `key` when it is not empty, else a fresh uuid. A row
    /// recording an answer the gatekeeper gave for the user carries the record's id as its
    /// key, so the window can find the record from the row.
    fn context_row_keyed(
        &mut self,
        key: &str,
        kind: ContextKind,
        text: &str,
        roll: Option<crate::types::RollInfo>,
        telegram: Option<Box<crate::types::TelegramSent>>,
    ) {
        let id = if key.trim().is_empty() {
            format!("c:{}", uuid::Uuid::new_v4())
        } else {
            format!("c:{key}")
        };
        self.record(Entry::Context(ContextEntry {
            id,
            parent_id: None,
            timestamp: now(),
            kind,
            text: text.to_owned(),
            roll,
            asked: None,
            telegram: telegram.map(|t| *t),
        }));
    }

    /// The row a set of popup questions leaves behind once it is answered or dismissed.
    fn question_row(&mut self, asked: AskedRecord) {
        self.record(Entry::Context(ContextEntry {
            id: format!("c:{}", uuid::Uuid::new_v4()),
            parent_id: None,
            timestamp: now(),
            kind: ContextKind::Question,
            text: asked.sentence(),
            roll: None,
            asked: Some(Box::new(asked)),
            telegram: None,
        }));
    }

    fn upsert_row(&self, row: &RowWrite) {
        let rev = self.sh.clock.next();
        let artifacts = self.sh.cfg.artifacts();
        let id = self.chat_id.clone();
        self.write(|t| session_log::upsert_row(t, &artifacts, &id, row, rev));
    }

    fn set_submission(&self, sid: &str, state: SubmissionState) {
        let st = store::state_str(state);
        let chat = &self.chat_id;
        // Only its own: a roll over moves waiting messages to the successor, and an order to send
        // one can still be on its way here.
        self.write(|t| {
            t.execute(
                "UPDATE submissions SET state = ?1 WHERE id = ?2 AND chat_id = ?3",
                (st, sid, chat),
            )
        });
    }

    fn submission(&self, sid: &str) -> Option<Submission> {
        self.sh
            .db
            .snapshot(|t| store::get_submission(t, sid))
            .ok()
            .flatten()
    }

    // ------------------------------------------------------------------ runs

    fn save_binding(&mut self) {
        let Some(chat) = self.chat() else { return };
        let leaf = self
            .log
            .as_ref()
            .and_then(|l| l.last_id().map(str::to_owned));
        let b = ClaudeBinding {
            native_session_id: self.native_session.clone(),
            cwd: chat.cwd,
            last_leaf_id: leaf,
            harness_switch_id: None,
            updated_at: now(),
            fork_of: None,
        };
        if b.native_session_id.is_some() {
            if let Err(e) = b.save(&self.sh.cfg.sessions(), &self.chat_id) {
                log::error!("chat {}: binding not saved: {e}", self.chat_id);
            }
        }
    }

    // ------------------------------------------------------------------ commands

    fn on_cmd(&mut self, c: Cmd) {
        // The runtime's own housekeeping is not use: a tick, the send behaviour every tick hands
        // to every chat, an AFK sweep or a retirement must not make this worker look newer than
        // another's, or the idle cap retires the wrong one.
        if !matches!(
            c,
            Cmd::Retire
                | Cmd::StallCheck { .. }
                | Cmd::HelpersCheck
                | Cmd::SendBehavior(_)
                | Cmd::AfkSweep
                | Cmd::PlanUsage { .. }
                | Cmd::Unstick { auto: true }
                | Cmd::HandOver
        ) {
            self.touch();
        }
        if self.archived {
            match &c {
                // Nothing starts or sends for an archived chat.
                Cmd::Dispatch(sid) => {
                    self.set_submission(sid, SubmissionState::Rejected);
                    self.emit_pending();
                    return;
                }
                Cmd::Prewarm | Cmd::Warm | Cmd::HandOver => return,
                _ => {}
            }
        }
        match c {
            // What was sent earlier and still waits goes first, in its order.
            Cmd::Dispatch(sid) if self.others_wait(&sid) => self.hand_over(),
            Cmd::Dispatch(sid) => self.dispatch(&sid),
            Cmd::HandOver => self.hand_over(),
            Cmd::ContextRow {
                kind,
                text,
                roll,
                telegram,
            } => self.context_row_with_roll(kind, &text, roll, telegram),
            Cmd::AfkSweep => {
                let waiting: Vec<Interaction> =
                    self.live.lock().unwrap().thread.interactions.clone();
                for i in waiting {
                    // A card the question gate is still holding is not AFK's yet: the gate's
                    // verdict, or the hold ending, decides what happens to it. A card the gate
                    // handed to the user was judged to need them, so AFK's automatic answer
                    // must not take it either: it waits for the user.
                    if i.gate.as_ref().is_some_and(|g| {
                        matches!(g.state, GateStatus::Checking | GateStatus::Escalated)
                    }) {
                        continue;
                    }
                    if self.afk_handle(&i, true) {
                        self.live
                            .lock()
                            .unwrap()
                            .thread
                            .interactions
                            .retain(|x| x.id != i.id);
                    }
                }
                self.emit_thread();
            }
            Cmd::Stop { reply } => self.stop(reply, true),
            Cmd::StopNoResend { reply } => self.stop(reply, false),
            Cmd::Answer(mut fields) => {
                let rid = fields
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                // A card the person answered themselves goes to the worker and leaves nothing in
                // the database: it is no message, and (unless a grant) no consent row. Leave one
                // durable mark per chat, so anything that decides whether a chat is still Helm's
                // own — a service-repair chat, say — can see the person has spoken inside it. The
                // newest answer overwrites the older mark; one row is enough to know there was one.
                self.write(|t| {
                    t.execute(
                        "INSERT INTO chat_card_answers(chat_id, answered_at) VALUES (?1, ?2)
                         ON CONFLICT(chat_id) DO UPDATE SET answered_at = excluded.answered_at",
                        (self.chat_id.clone(), now()),
                    )
                });
                // The user answering ends any hold on that card; the gate's later verdict,
                // if one is on its way, will find nothing and answer false.
                self.clear_timer(|t| *t == Timer::GateDeadline(rid.clone()));
                fields.insert("type".into(), json!("extension_ui_response"));
                self.send(Value::Object(fields));
                self.live
                    .lock()
                    .unwrap()
                    .thread
                    .interactions
                    .retain(|i| i.id != rid);
                self.emit_thread();
            }
            Cmd::GateVerdict {
                interaction_id,
                outcome,
                reply,
            } => {
                let applied = self.gate_verdict(&interaction_id, *outcome);
                let _ = reply.send(applied);
            }
            Cmd::StopVerdict {
                run_id,
                outcome,
                reply,
            } => {
                let applied = self.stop_verdict(&run_id, outcome);
                let _ = reply.send(applied);
            }
            Cmd::ApplyModel { model, effort } => {
                // A send that is waiting on the old model's preparation must not go out on it:
                // take that preparation down first and put the send back through the model the
                // chat has now, once the change below has settled the worker. A start held for
                // the old model asks the gate again at once: the new one may not have to wait.
                let waiting = if model.is_some() {
                    self.drop_stale_prepare().or_else(|| self.start_wait.take())
                } else {
                    None
                };
                self.apply_model(model, effort);
                if let Some((sid, held)) = waiting {
                    self.restart_prepare(sid, held);
                }
            }
            Cmd::ToolStop {
                tool_call_id,
                reply,
            } => {
                let subagent =
                    self.live.lock().unwrap().thread.subagents.iter().any(|s| {
                        s.tool_call_id == tool_call_id && s.status == SubagentStatus::Running
                    });
                if self.link.is_none() || !(self.tools.contains_key(&tool_call_id) || subagent) {
                    let _ = reply.send(Err("That tool call is not running.".into()));
                    return;
                }
                self.request(
                    json!({"type": "stop_tool", "toolCallId": tool_call_id, "sentAtMs": now()}),
                    Pending::ToolStop { reply },
                );
            }
            Cmd::Compact { reply } => {
                if self.status().is_busy() {
                    let _ = reply.send(Err("Compaction waits until the turn has finished.".into()));
                    return;
                }
                if self.link.is_none() && self.is_card_chat() {
                    // Compacting asks the model, which is only made ready when a turn opens.
                    let _ = reply.send(Err(
                        "Send a message first: Helm gets the local model ready when a turn starts, and compaction needs it."
                            .into(),
                    ));
                    return;
                }
                if !self.ensure_worker() {
                    let _ = reply.send(Err("The worker could not start.".into()));
                    return;
                }
                self.request(json!({"type": "compact"}), Pending::Compact { reply });
            }
            Cmd::Withdraw {
                submission_id,
                reply,
            } => {
                if self.link.is_none() {
                    let _ = reply.send(Ok(false));
                    return;
                }
                self.request(
                    json!({"type": "withdraw", "submissionId": submission_id}),
                    Pending::Withdraw {
                        submission_id,
                        reply,
                    },
                );
            }
            Cmd::Shutdown { reply } => {
                if self.link.is_none() {
                    let _ = reply.send(());
                    self.finished = true;
                    return;
                }
                self.shutdown_replies.push(reply);
                self.flush_rows(true);
                if let Some(l) = &self.link {
                    self.link_closing = true;
                    l.send(&json!({"type": "shutdown"}));
                }
            }
            Cmd::Terminate => {
                if let Some(l) = &self.link {
                    l.terminate();
                }
            }
            Cmd::SendBehavior(sb) => {
                let changed = {
                    let mut live = self.live.lock().unwrap();
                    let changed = live.thread.send_behavior != sb;
                    live.thread.send_behavior = sb;
                    changed
                };
                if changed {
                    self.emit_thread();
                }
            }
            Cmd::WorkerLine(line) => {
                // No worker: nothing to tell (the next one gets the start lines afresh).
                if let Some(l) = &self.link {
                    if self.ready {
                        l.send(&line);
                    } else {
                        self.deferred.push(line);
                    }
                }
            }
            Cmd::RefreshCatalogue { reply } => {
                if self.link.is_some() && self.ready {
                    self.request(json!({"type": "get_state"}), Pending::Catalogue { reply });
                } else {
                    let _ = reply.send(false);
                }
            }
            Cmd::PlanUsage { reply } => {
                // Dropping the reply is the answer of a chat that cannot say.
                if self.link.is_some() && self.ready && self.launched_local.is_none() {
                    self.request(json!({"type": "read_usage"}), Pending::PlanUsage { reply });
                }
            }
            Cmd::ApplyEdit => {
                if self.link.is_some() {
                    // Phase two needs the worker closed: shut it down and apply on exit.
                    self.edit_waiting = true;
                    if let Some(l) = &self.link {
                        self.link_closing = true;
                        l.send(&json!({"type": "shutdown"}));
                    }
                } else {
                    self.apply_edit();
                }
            }
            Cmd::Prewarm => {
                let quitting = self
                    .sh
                    .shutting_down
                    .load(std::sync::atomic::Ordering::SeqCst);
                let backing_off = self
                    .spawn_failed_at
                    .is_some_and(|t| t.elapsed() < PREWARM_RETRY);
                // A local chat's worker waits for its first send: the model is made ready then. A
                // pay-as-you-go chat's start asks the service nothing, so it costs nothing.
                let ready = self.chat().and_then(|c| local_of(&c)).is_none_or(|(s, _)| {
                    !crate::local::on_card(&s) && self.sh.local.get().is_some_and(|l| l.knows(&s))
                });
                if self.link.is_none()
                    && !self.status().is_busy()
                    && !quitting
                    && !backing_off
                    && ready
                {
                    self.ensure_worker();
                }
            }
            Cmd::Warm => self.warm_now(),
            Cmd::StallCheck { after, local_after } => {
                self.check_local_wait();
                // Waiting for the graphics card is not silence: the chat says what it waits for.
                if self.card_wait {
                    self.last_output = Instant::now();
                }
                // A turn held at the start — by the server's cap, by the plan windows or by
                // hand — gets first look at a freed place. This runs after the queue-position
                // check: a chat held before its turn ever opened has no launched model, so
                // nothing else would keep its place on show. Reopening goes through the same
                // gate that held it: the gate answers again, keeps the place if the wait still
                // stands, and lifts the hold row the moment the reason has gone.
                if let Some((sid, held)) = self.start_wait.take() {
                    self.restart_prepare(sid, held);
                }
                // What the chat is doing right now, then the silent question: a turn that is
                // queued, generating, running a tool or waiting on the person is doing
                // something; only the state with none of those, past its limit, is silent.
                let base = if self.is_card_chat() {
                    local_after
                } else {
                    after
                };
                // Something this chat started (a build) is still in the worker's process tree:
                // its silence is that process working, so the limit stretches.
                let busy_tree = self.link.as_ref().and_then(|l| l.tree_size()).unwrap_or(0);
                let limit = if busy_tree > self.tree_base {
                    base * 3
                } else {
                    base
                };
                let state = self.compute_state(limit);
                let silent_now = matches!(state, Some(crate::types::ChatState::Silent { .. }));
                // A turn held at its start for longer than the silent limit is flagged too, so a
                // line that never moves does not read as "Queued" for ever. It stays Queued: it
                // is waiting, not silent, and a parent is not told it is lost.
                let held_long = self.start_wait.is_some() && self.last_output.elapsed() >= limit;
                let stalled = self.live.lock().unwrap().stalled;
                self.publish_state(state.clone());
                if silent_now && !stalled {
                    self.set_stalled(true);
                    if let Some(crate::types::ChatState::Silent { since }) = state {
                        self.notify_parent_silent(since);
                    }
                } else if held_long && !stalled {
                    self.set_stalled(true);
                } else if !silent_now && !held_long && stalled {
                    self.set_stalled(false);
                }
            }
            Cmd::LocalNote { token, text } => {
                if self.prepare.as_ref().is_some_and(|p| p.token == token) {
                    // Remember that a line is up: its preparation's end is what clears it.
                    if let Some(p) = self.prepare.as_mut() {
                        p.line = true;
                    }
                    self.set_loading(text);
                }
            }
            Cmd::CardWait(why) => self.on_card_wait(why),
            Cmd::LocalPrepared { token, result } => self.on_prepared(token, result),
            Cmd::Archived => self.on_archived(),
            Cmd::Restored => {
                self.archived = false;
                if self.stopping.is_some() {
                    // The short archive deadline no longer applies: the stop already under way
                    // gets the ordinary stop time instead.
                    self.clear_timer(|t| matches!(t, Timer::StopDeadline));
                    let lim = self.sh.cfg.limits.stop;
                    self.add_timer(lim, Timer::StopDeadline);
                }
                // A worker still closing stays closed; the next send starts a new one.
                if !self
                    .sh
                    .shutting_down
                    .load(std::sync::atomic::Ordering::SeqCst)
                {
                    self.retiring = false;
                }
            }
            Cmd::QueueSeq(seq) => {
                // The queue re-ordered this chat's held start; the row is written, this keeps
                // the actor's own place in step. It stays where the queue put it until its
                // next gate.
                self.live.lock().unwrap().held_at_start = Some(seq);
            }
            Cmd::QueueCancel { keep_park } => {
                // The queue ended this chat's held start: what waited goes back to its owners
                // (typed text to the draft, as ever), and the hold and its record go.
                let waiting = self.start_wait.take();
                let was_waiting = waiting.is_some();
                if let Some((sid, held)) = waiting {
                    self.give_back(std::iter::once(sid).chain(held).collect());
                }
                self.set_local_ahead(None);
                self.set_held_at_start(false);
                self.set_queue_reason(None);
                // With the wait gone there is nothing for a Start anyway to force.
                self.start_anyway = false;
                self.live.lock().unwrap().hold_class = None;
                if !keep_park {
                    crate::queue::clear_hold(&self.sh.db, &self.chat_id);
                }
                // A held start sat at Starting; with nothing waiting the chat is simply idle.
                // A chat that only carries a hand park while its turn runs has no wait to end:
                // its turn goes on, and only the park goes.
                if was_waiting {
                    self.end_run(Ended::not_started(TurnOutcome::Cancelled));
                }
                self.emit_pending();
            }
            Cmd::QueueStartAnyway => {
                // The user overrode the Claude hold for this chat's waiting send: ask the gate
                // again at once, with the windows answered open. The Go path consumes the
                // one-shot; a start that still waits for another reason keeps it for its start.
                // The flag arms only while the chat really is held by the Claude windows with a
                // send waiting at its start: a hold row left by a worker crash has no send to
                // open, and an armed flag with nothing to spend it would drift onto the chat's
                // next send.
                if self.live.lock().unwrap().hold_reason == Some(crate::queue::CLAUDE_CAPACITY) {
                    if let Some((sid, held)) = self.start_wait.take() {
                        self.start_anyway = true;
                        self.restart_prepare(sid, held);
                    }
                }
            }
            Cmd::Unstick { auto } => self.unstick(auto),
            Cmd::HelpersCheck => self.check_helpers_server(),
            Cmd::Retire => {
                if self.link.is_none() {
                    // No worker to shut down: the actor itself goes (archive, delete).
                    self.finished = true;
                } else if !self.status().is_busy() && self.stop_hold.is_none() {
                    // A chat whose turn end is being checked is not closed under the check.
                    self.retiring = true;
                    if let Some(l) = &self.link {
                        self.link_closing = true;
                        l.send(&json!({"type": "shutdown"}));
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------ timers

    /// A line already waiting on the worker's output channel, taken without waiting; `None`
    /// when the channel is empty or gone.
    fn next_queued_worker_line(&mut self) -> Option<WorkerOutput> {
        let rx = self.out.as_mut()?;
        match rx.try_recv() {
            Ok(out) => Some(out),
            Err(mpsc::error::TryRecvError::Empty)
            | Err(mpsc::error::TryRecvError::Disconnected) => None,
        }
    }

    fn on_timers(&mut self) {
        let now_i = Instant::now();
        let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.timers)
            .into_iter()
            .partition(|(t, _)| *t <= now_i);
        self.timers = rest;
        for (_, t) in due {
            // A worker that is only starting has read nothing yet, and while Claude Code is being
            // updated no worker starts. That wait is not the start's own: its limits count from
            // the end of the update.
            let starting = match &t {
                Timer::Ack(id) if self.pending.contains_key(id) => Some(self.sh.cfg.limits.ack),
                Timer::ModelAck(id) if self.pending.contains_key(id) => {
                    Some(self.sh.cfg.limits.model_ack)
                }
                Timer::StartReady => Some(self.sh.cfg.limits.start_ready),
                _ => None,
            };
            let left = starting.and_then(|limit| {
                crate::model_refusal::left_after_update(self.sh.spawner.last_held(), limit)
            });
            if let Some(left) = left {
                self.add_timer(left, t);
                continue;
            }
            match t {
                Timer::Ack(id) => {
                    if let Some(Pending::Prompt { submission_id }) = self.pending.remove(&id) {
                        self.finish_carry(&submission_id, false);
                        self.keep_unread(&submission_id);
                        if self.status() == ChatStatus::Starting {
                            // The turn never began: end it rather than wait on a Stop, and close
                            // the worker, which could still read the message after all.
                            log::error!("chat {}: {ACK_TIMEOUT_ERROR}", self.chat_id);
                            self.keep_all_unread();
                            self.end_run(Ended::failed(ACK_TIMEOUT_ERROR));
                            self.close_worker_now();
                        }
                        self.emit_pending();
                    }
                }
                Timer::ModelAck(id) => {
                    if self.pending.remove(&id).is_some() {
                        log::error!("chat {}: model/effort ack timed out", self.chat_id);
                        self.worker_error = Some(MODEL_ACK_ERROR.into());
                        if self.status().is_busy() {
                            self.keep_all_unread();
                            self.end_run(
                                Ended::failed(MODEL_ACK_ERROR).if_asked(self.stopping.is_some()),
                            );
                            self.emit_pending();
                        }
                        self.close_worker_now();
                    }
                }
                Timer::StartReady => {
                    // Still at "starting": Claude Code never showed it read the message. End the
                    // start with a plain error and close the worker, so the chat's place goes to
                    // the ones queued behind it. A stop under way has its own deadline.
                    if self.status() == ChatStatus::Starting && self.stopping.is_none() {
                        let error = start_timeout_error(self.sh.cfg.limits.start_ready);
                        log::error!("chat {}: {error}", self.chat_id);
                        self.worker_error = Some(error.clone());
                        self.keep_all_unread();
                        self.end_run(Ended::failed(error));
                        self.emit_pending();
                        self.close_worker_now();
                    }
                }
                Timer::ServerDown => {
                    if self.status() == ChatStatus::Running {
                        self.server_failed();
                    }
                }
                Timer::StopDeadline => {
                    if self.stopping.is_some() {
                        // A line the worker already sent outranks the deadline: the kill cures a
                        // silent worker, not one that is on its way out. On an oversubscribed
                        // machine the deadline's expiry and the worker's own settle line can land
                        // in the same scheduling slice, where killing is a coin flip; take the
                        // line and re-arm the deadline instead, so a worker that keeps talking
                        // without settling is still killed.
                        if let Some(out) = self.next_queued_worker_line() {
                            self.on_output(Some(out));
                            if self.stopping.is_some() && !self.finished {
                                let lim = if self.archived {
                                    self.sh.cfg.limits.archive_stop
                                } else {
                                    self.sh.cfg.limits.stop
                                };
                                self.add_timer(lim, Timer::StopDeadline);
                            }
                            continue;
                        }
                        let why = if self.archived {
                            ARCHIVE_STOP_NOTE
                        } else {
                            STOP_TIMEOUT_ERROR
                        };
                        self.worker_error = Some(why.into());
                        if let Some(l) = &self.link {
                            l.terminate();
                            if self.stop_close_sent {
                                // Closed a whole stop limit ago and still there: say so, and
                                // let the chat go. The next send starts a new worker.
                                self.link_closing = true;
                                self.worker_error = Some(STOP_KILL_FAILED_ERROR.into());
                                self.settle(
                                    TurnOutcome::Interrupted,
                                    Some(STOP_KILL_FAILED_ERROR.into()),
                                );
                            } else {
                                // Wait once more for the exit to arrive before giving up.
                                self.stop_close_sent = true;
                                let lim = if self.archived {
                                    self.sh.cfg.limits.archive_stop
                                } else {
                                    self.sh.cfg.limits.stop
                                };
                                self.add_timer(lim, Timer::StopDeadline);
                            }
                        } else {
                            self.settle(TurnOutcome::Interrupted, Some(why.into()));
                        }
                    }
                }
                Timer::WaitLimit(sid) => {
                    let still = self
                        .submission(&sid)
                        .is_some_and(|s| s.state == SubmissionState::Accepted);
                    if still && self.status().is_busy() {
                        self.deliver_now(&sid, "wait_limit");
                    }
                }
                Timer::StopCheck => {
                    // A verdict that never arrived: the chat finishes as it would with no judge.
                    self.release_stop_hold(true);
                }
                Timer::GateDeadline(id) => {
                    // A verdict that never arrived. Nothing is ever dropped: the card becomes
                    // a normal card again, shown and counted, and AFK gets its usual say.
                    self.gate_fail_card(&id, "Helm couldn't check this one.");
                }
            }
        }
    }
}

/// Test-only count of the actor's write transactions per chat (the opening-writes test).
#[cfg(test)]
pub(crate) mod write_counts {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    static COUNTS: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

    pub(crate) fn bump(chat: &str) {
        *COUNTS.lock().unwrap().entry(chat.to_owned()).or_default() += 1;
    }

    pub(crate) fn get(chat: &str) -> usize {
        COUNTS.lock().unwrap().get(chat).copied().unwrap_or(0)
    }

    static LAST_DISPATCH: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

    pub(crate) fn set_last_dispatch(chat: &str, n: usize) {
        LAST_DISPATCH.lock().unwrap().insert(chat.to_owned(), n);
    }

    /// Write transactions the chat's most recent `dispatch` made.
    pub(crate) fn last_dispatch(chat: &str) -> usize {
        LAST_DISPATCH
            .lock()
            .unwrap()
            .get(chat)
            .copied()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod queue_reading_tests {
    use super::*;

    /// A failed read keeps the last good answer only briefly: a hung server must read as unknown,
    /// not as busy for ever (which would hold the "may be stuck" flag off).
    #[test]
    fn an_old_server_reading_is_forgotten() {
        let busy = Some(crate::local::QueueInfo {
            busy: true,
            queued: None,
        });
        let at = |ago: u64| Instant::now().checked_sub(std::time::Duration::from_secs(ago));
        for (info, good_at, want) in [
            (busy, at(1), busy),
            (busy, at(QUEUE_KEEP.as_secs() + 5), None),
            (busy, None, None),
            (None, at(1), None),
        ] {
            assert_eq!(recent_reading(info, good_at), want);
        }
    }
}
