//! Roll over: move a long chat's work into a fresh one.
//!
//! `chat_roll_over {chatId}` asks the chat's own agent for a hand-off (what is done, what is left,
//! the files and branches that matter, open problems), waits for that turn to end, starts a
//! successor chat in the same folder, on the same board, with the same model and effort — or the model and
//! effort asked for, which is how the app offers a roll over when a conversation has outgrown a
//! model the chat wants to move to — sends the successor the hand-off as its first message (with
//! the old chat's title and id so the two can be matched), and archives the old chat, stopping it
//! first if it is somehow working again.
//!
//! The roll over is meant to be seamless, so the old chat's composer goes with the work: its
//! unsent draft, the pictures and references staged beside it, and its open-item state move to
//! the successor ([`carry_composer`]).
//!
//! The op answers at once with `{started: true}`; the rest runs in the background. When the
//! successor exists the app sends `shell_open_chat`, naming the old chat under `ifViewing`: the
//! window follows to the successor only while the user is still looking at the old chat;
//! otherwise the user gets a notice with an Open button. A failure before the successor is
//! started changes nothing: the old chat stays as it was and a `chat_roll_over_failed` event
//! carries a plain message for the UI to show.
//!
//! Refused up front: an archived chat, a chat that is working or has messages waiting, and a chat
//! that has never had an assistant reply. The cascade therefore starts only from an idle parent:
//! an idle chat with working children still rolls over, because the children are what the
//! cascade is for.
//!
//! A roll over of a chat with children cascades one level first: every child that is working or
//! has messages waiting is asked to stop at the next reasonable point and write its **own**
//! roll-over document — a Markdown file at `<profile>/handoffs/<stack>/<child id>.md` that the
//! child writes itself with its file tools (its task, state, branch and worktree, what it was
//! doing, next steps). The parent's own agent is told at the same moment, so it can answer a child
//! that asks whether the notice is real. The parent waits for the children to go quiet, bounded by
//! [`CASCADE_WAIT`]; then it is asked for its own hand-off, with a "Running subagents" section
//! taught in. Whatever the children did, the HOST appends a machine-written roster after the
//! hand-off — each cascaded child, its state at roll-over, and whether its document is really
//! there — so the successor is told, in the successor's own first message, to start one new
//! subagent per document. After the cap the roll over carries on regardless: a straggler that
//! ignored the notice is named honestly in the roster, never a reason to lose the roll over.
//!
//! What is sent to the chat while it rolls over waits, and moves to the successor as it is, to be
//! read there ([`holds`], [`carry_unread`]). While the roll over still waits for children or
//! helpers, what they and other chats say goes through, and so does the answer to a card; once the
//! hand-off is asked for nothing else runs on the old chat. What the agent was handed before that
//! is quoted to the successor ([`later_messages`]).
//!
//! A hand-off that does not come is asked for again, with a file to build it in that a further try
//! picks up; only time the agent spends working counts against [`HANDOFF_WAIT`]. A roll over that
//! still ends without a successor hands the work back: the chat is told ([`tell_failed`]), the
//! stopped children are told to carry on, and what waited is delivered.
//!
//! Archiving the chat cancels its roll over up to the moment the successor's first message goes
//! out: no successor is left behind, and the archived chat says why. Once that message is out the
//! work has moved, and archiving the old chat changes nothing more.
//!
//! The same flow runs itself when a chat's turn ends and its context has grown past the
//! roll-over setting ([`on_turn_end`]): the chat is idle at that moment, so every check the op
//! makes holds, and the only difference is who asks. A turn that runs on well past the setting
//! without ending is asked in its middle ([`on_reply`]).

use crate::actor::Cmd;
use crate::clock::Clock;
use crate::runtime::{ChatRuntime, Shared};
use crate::submit::HostSend;
use crate::types::*;
use helm_ipc::{ApiError, AppEvent, OpCtx, OpRegistry};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// How long the agent may work on one hand-off request. Time the request spends waiting its turn
/// (the queue, the graphics card, a plan limit) does not count.
pub const HANDOFF_WAIT: Duration = Duration::from_secs(900);
/// The longest one request is waited for, waiting its turn included.
pub const HANDOFF_CAP: Duration = Duration::from_secs(2700);
/// How often the agent is asked before the roll over gives up.
const HANDOFF_ASKS: u32 = 2;
/// How many tool calls may follow a written hand-off before the turn is taken to be going round
/// in circles. Writing a packet file is not counted, nor is a call too long to see what it wrote.
/// A message that reaches the chat starts the count over.
const HANDOFF_STRAYS: u32 = 3;
/// How long a cascading roll over waits for its children to go quiet before it carries on
/// without them. Ten minutes covers a child finishing a step and writing its document; past
/// that the roster marks the straggler and the roll over proceeds.
pub const CASCADE_WAIT: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_millis(250);
/// How often the last save of a roll over is tried before the successor is taken back.
const END_TRIES: u32 = 3;
/// The hand-off is cut here, on a character boundary, before it is sent on.
const MAX_HANDOFF_BYTES: usize = 60 * 1024;
/// One message the user sent while the hand-off was being written is cut here on its way to the
/// successor, which can read the whole of it in the old chat.
const MAX_LATER_BYTES: usize = 8 * 1024;
/// A child's roll-over document counts as written when it is at least this many bytes: long
/// enough that a stray word or an empty file does not count.
const MIN_DOC_BYTES: u64 = 80;

pub fn register(reg: &mut OpRegistry) {
    reg.async_op("chat_roll_over", chat_roll_over);
}

/// The core of what the old chat's agent is asked. Plain text, because it appears in that
/// chat's transcript.
const REQUEST_CORE: &str = "This chat is being rolled over into a fresh one because its context has grown large. Reply with a hand-off for the agent that takes over, and nothing else: no tool calls except writing packet files in the folder named below. Use these headings: Goal, Done, Left to do, Key files and branches, Open problems and decisions. Be specific (paths, branch names, commands, ids) and keep it under 600 words. The new agent starts with no memory of this chat.";

/// The hand-off request as sent. The packet teaching is in every ask: detail that does not fit
/// 600 words goes into a packet file beside the hand-off documents, linked by path — critical
/// context only, because the successor can search the old sessions itself. `with_subagents`
/// adds the "Running subagents" section a cascading roll over needs.
fn handoff_request(dir: &Path, with_subagents: bool) -> String {
    let mut s = format!(
        "{REQUEST_CORE} Anything too detailed for 600 words goes into a packet file inside {} (any clear name; make the folder first if it is missing), linked by its full path from the hand-off. A packet holds only critical context — the successor can search this chat's older sessions, so no transcripts.",
        plain_path(dir)
    );
    if with_subagents {
        s.push_str(" This chat has subagents being rolled over with it: end with a heading \"Running subagents\", one line per child — what it was doing, the path of its roll-over document if you know it, and that the successor's first job is to start one new subagent per document, each picking up where that child stopped.");
    }
    s
}

/// What a working or waiting child is asked first: stop soon and write its own roll-over
/// document where the successor will look for it.
fn cascade_request(parent_title: &str, doc: &Path) -> String {
    format!(
        "Your parent chat, \"{parent_title}\", is about to be rolled over into a fresh one, and the roll over cascades to you. Helm is doing this, and the parent chat knows about it. Stop at the next reasonable point: finish what is already in flight, start no new work. Then write your own roll-over document to this exact path (make the folders if needed — your file tools can):\n{}\nCover: your task, its current state, the branch and worktree you work in, what you were doing when this arrived, and your next steps. Write the file, then answer with one short line saying you wrote it (or why you could not), and end your turn.",
        plain_path(doc)
    )
}

/// What the parent's own agent is told when its children are asked to stop: it is asked for its
/// hand-off only once they are quiet, and until then a child may well ask it whether this is real.
fn cascade_heads_up(children: &[CascadeChild], helpers: &[String]) -> String {
    if children.is_empty() {
        return format!(
            "This chat is about to be rolled over into a fresh one. {}",
            crate::windup::request(
                helpers,
                &format!("When they have, or after {} minutes at most, Helm asks you here for this chat's hand-off: do not write it yet.", CASCADE_WAIT.as_secs() / 60),
            )
        );
    }
    let mut s = format!(
        "This chat is about to be rolled over into a fresh one. Helm has just told its working subagents ({}) to stop and write their own roll-over documents. That is real: say so if one of them asks. When they are quiet, or after {} minutes at most, Helm asks you here for this chat's own hand-off. Do not write it yet and start no new work: answer with one short line and end your turn.",
        titles(children),
        CASCADE_WAIT.as_secs() / 60
    );
    if !helpers.is_empty() {
        s.push(' ');
        s.push_str(&crate::windup::request(helpers, "Do this first."));
    }
    s
}

/// The children's titles, for a sentence.
fn titles(children: &[CascadeChild]) -> String {
    children
        .iter()
        .map(|c| c.title.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The folder one stack's hand-off documents and packets live in: `<profile>/handoffs/<stack>`.
fn handoff_dir(rt: &ChatRuntime, stack: &str) -> PathBuf {
    rt.sh.cfg.profile_dir.join("handoffs").join(stack)
}

/// A path as an agent should read it: Windows' verbatim (`\\?\`) prefix would only confuse it.
fn plain_path(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    match s.strip_prefix(r"\\?\") {
        Some(s) => s.to_owned(),
        None => s,
    }
}

/// A child chat the roll over cascades to, and where its roll-over document must go.
struct CascadeChild {
    id: String,
    title: String,
    doc: PathBuf,
}

/// The direct children of `chat` that are working or have messages waiting: each gets the
/// cascade notice and writes its own roll-over document. Archived chats, side chats and
/// children with a roll over of their own running are left alone; idle children need no
/// document — they carry on under the successor untouched.
fn cascade_targets(rt: &ChatRuntime, chat: &ChatRecord) -> Vec<CascadeChild> {
    let stack = chat.stack_id.clone().unwrap_or_else(|| chat.id.clone());
    let children = rt
        .db()
        .snapshot(|tx| {
            let mut st = tx.prepare(
                "SELECT id, title FROM chats
                 WHERE parent_chat_id = ?1 AND archived = 0 AND side_source_id IS NULL
                 ORDER BY created_at, id",
            )?;
            let rows = st.query_map([&chat.id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<(String, String)>>>()
        })
        .unwrap_or_default();
    children
        .into_iter()
        .filter(|(id, _)| !settled(rt, id) && !in_flight(id))
        .map(|(id, title)| CascadeChild {
            doc: handoff_dir(rt, &stack).join(format!("{id}.md")),
            id,
            title,
        })
        .collect()
}

/// Tell each cascaded child to stop and write its document. A child whose notice cannot be
/// queued still lands in the roster, marked as having written nothing.
fn send_cascades(rt: &ChatRuntime, parent: &ChatRecord, children: &[CascadeChild]) {
    for c in children {
        CASCADED
            .lock()
            .unwrap()
            .insert(c.id.clone(), parent.id.clone());
        if let Err(e) = crate::submit::host_send(
            rt,
            HostSend {
                chat_id: &c.id,
                submission_id: &uuid::Uuid::new_v4().to_string(),
                text: &cascade_request(&parent.title, &c.doc),
                origin: SubmissionOrigin::App,
                page: None,
                // Roll-over's own words: the transcript folds them under one collapsed line.
                kind: Some(MessageKind::RollOver),
                wait: None,
            },
        ) {
            log::warn!(
                "roll over of {}: child {} got no cascade notice: {}",
                parent.id,
                c.id,
                e.message
            );
        }
    }
}

/// Tell the parent's agent that its children are being stopped. The roll over does not depend on
/// it, so a message that cannot be sent is only logged.
fn send_heads_up(rt: &ChatRuntime, parent: &str, children: &[CascadeChild], helpers: &[String]) {
    if let Err(e) = crate::submit::host_send(
        rt,
        HostSend {
            chat_id: parent,
            submission_id: &uuid::Uuid::new_v4().to_string(),
            text: &cascade_heads_up(children, helpers),
            origin: SubmissionOrigin::App,
            page: None,
            kind: Some(MessageKind::RollOver),
            wait: None,
        },
    ) {
        log::warn!(
            "roll over of {parent}: the chat was not told what is stopping: {}",
            e.message
        );
    }
}

/// Wait for every cascaded child to go quiet and the chat's own helpers to end, up to `cap`. The cascade notice itself keeps a
/// child unsettled until it has answered, so "settled" here means the child stopped, wrote
/// its document (or said why it could not) and ended its turn. Past the cap the roll over
/// carries on whatever the children are doing: losing the roll over is worse than leaving a
/// straggler, and the roster marks it. Archiving the parent `chat` ends the wait at once.
async fn wait_for_children(
    rt: &ChatRuntime,
    chat: &str,
    children: &[CascadeChild],
    cap: Duration,
) -> Result<(), Halt> {
    let deadline = tokio::time::Instant::now() + cap;
    while tokio::time::Instant::now() < deadline {
        halt_if_archived(rt, chat)?;
        if children.iter().all(|c| settled(rt, &c.id))
            && crate::windup::helpers(rt, chat).is_empty()
        {
            return Ok(());
        }
        tokio::time::sleep(POLL).await;
    }
    Ok(())
}

/// The roster the host appends after the parent's hand-off: what became of each cascaded
/// child, honestly — state at roll-over, and whether the document is really there (the file
/// exists and is not a stub) — with the successor's first job spelled out.
fn roster_for(rt: &ChatRuntime, children: &[CascadeChild]) -> String {
    let mut out = String::from(
        "## Running subagents (written by Helm)\n\
         The rolled-over chat had these subagents running. Their roll-over documents:\n",
    );
    for c in children {
        let state = if settled(rt, &c.id) {
            "idle"
        } else {
            "still working"
        };
        let doc = match std::fs::metadata(&c.doc) {
            Ok(m) if m.len() >= MIN_DOC_BYTES => {
                format!("wrote a roll-over document at {}", plain_path(&c.doc))
            }
            _ => "no roll-over document was written".to_owned(),
        };
        out.push_str(&format!(
            "- {} (chat id {}): {state}, {doc}.\n",
            c.title, c.id
        ));
    }
    out.push_str(
        "First job of the successor: start one new subagent per document above, each picking up \
         where that child stopped. For any child with no document, check what that chat is \
         doing now before starting anything new.",
    );
    out
}

/// Context size at which a quiet chat is asked to roll over, when the setting is unset
/// (`0` in the setting switches the asking off).
pub const DEFAULT_ROLLOVER_TOKENS: i64 = 300_000;

/// Chats the automatic trigger has already fired for. Once per process run, unless that roll over
/// failed ([`try_again_later`]): after a restart a chat still over the threshold is asked again,
/// which is bounded (a successor starts well under it) and harmless.
static AUTO_DONE: LazyLock<Mutex<HashMap<String, Auto>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Chats with a roll over running, whichever way it started.
static IN_FLIGHT: LazyLock<Mutex<HashMap<String, Flight>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// What the automatic trigger remembers of a chat.
#[derive(Default)]
struct Auto {
    failures: u32,
    /// When it may fire again; `None` for never.
    again: Option<Instant>,
}

/// How long after a failed roll over the automatic one is tried again, and how many failures it
/// takes before it stops trying.
const RETRY_AFTER: Duration = Duration::from_secs(1800);
const MAX_FAILURES: u32 = 3;

/// Whether the automatic trigger may fire for the chat now; firing is noted.
fn may_fire(chat: &str) -> bool {
    let mut done = AUTO_DONE.lock().unwrap();
    match done.get_mut(chat) {
        None => {
            done.insert(chat.to_owned(), Auto::default());
            true
        }
        Some(a) if a.again.is_some_and(|at| Instant::now() >= at) => {
            a.again = None;
            true
        }
        Some(_) => false,
    }
}

/// A roll over of the chat failed: an automatic one is tried again at a later turn end.
fn try_again_later(chat: &str) {
    if let Some(a) = AUTO_DONE.lock().unwrap().get_mut(chat) {
        a.failures += 1;
        a.again = (a.failures < MAX_FAILURES).then(|| Instant::now() + RETRY_AFTER);
    }
}

/// Where a running roll over stands.
#[derive(Clone, Copy, Default)]
struct Flight {
    /// The hand-off is asked for, or written: nothing else runs on the old chat from here on.
    asked: bool,
    /// The successor is being briefed: the work has moved, so all that arrives goes there.
    moving: bool,
    /// The chat's turn was stopped by someone else than the roll over itself.
    stopped: bool,
    /// Until when a stop of the chat's turn is the roll over's own.
    own_stop: Option<Instant>,
}

fn flight(chat: &str) -> Flight {
    IN_FLIGHT
        .lock()
        .unwrap()
        .get(chat)
        .copied()
        .unwrap_or_default()
}

fn with_flight(chat: &str, f: impl FnOnce(&mut Flight)) {
    if let Some(flight) = IN_FLIGHT.lock().unwrap().get_mut(chat) {
        f(flight);
    }
}

/// Whether a saved message of `chat` waits for its roll over. It moves to the successor when that
/// has started, or is handed to this chat after all when the roll over ends without one. The roll
/// over's own words and the answer to a card always go through. So does what was sent from a phone
/// or said aloud: its answer goes back from the chat it was given to.
pub(crate) fn holds(db: &helm_core::db::Database, chat: &str, sid: &str) -> bool {
    let Some(f) = IN_FLIGHT.lock().unwrap().get(chat).copied() else {
        return false;
    };
    db.snapshot(|tx| {
        tx.query_row(
            "SELECT COALESCE(m.origin, 'typed'), COALESCE(m.kind, '') FROM submissions s
             LEFT JOIN submission_meta m ON m.submission_id = s.id
             WHERE s.id = ?1 AND s.chat_id = ?2",
            [sid, chat],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
    })
    .ok()
    .flatten()
    .is_some_and(|(origin, kind)| waits(f, SubmissionOrigin::parse(&origin), &kind))
}

/// Whether a message of this origin and kind waits while the roll over stands at `f`.
fn waits(f: Flight, origin: SubmissionOrigin, kind: &str) -> bool {
    use SubmissionOrigin as O;
    if kind == MessageKind::RollOver.as_str() {
        return false;
    }
    if f.moving {
        return true;
    }
    if matches!(origin, O::Answer | O::Telegram | O::Voice | O::Speaker) {
        return false;
    }
    f.asked || from_the_user(origin.as_str()) || matches!(origin, O::Schedule | O::Page)
}
/// Children a running roll over has told to stop, each with the chat being rolled over. They are
/// let go with that chat's IN_FLIGHT slot ([`release`]).
static CASCADED: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The roll over of `chat` is over, whichever way: free it and the children it had told to stop.
fn release(chat: &str) {
    IN_FLIGHT.lock().unwrap().remove(chat);
    CASCADED.lock().unwrap().retain(|_, parent| parent != chat);
}

/// The IN_FLIGHT slot a roll over holds through the synchronous part of [`start`]. Dropping
/// the guard releases the chat again — an error on the way to the background flow (a failed
/// hand-off send, for one) must not leave the chat reading "already running" to every later
/// roll over until the app restarts. [`InFlight::disarm`] hands the slot to the spawned flow,
/// which removes it when the roll over ends.
struct InFlight {
    chat_id: String,
    handed_off: bool,
}

impl InFlight {
    /// Claim the chat's slot; `None` when a roll over already holds it.
    fn take(chat_id: &str) -> Option<Self> {
        match IN_FLIGHT.lock().unwrap().entry(chat_id.to_owned()) {
            Entry::Occupied(_) => None,
            Entry::Vacant(free) => {
                free.insert(Flight::default());
                Some(Self {
                    chat_id: chat_id.to_owned(),
                    handed_off: false,
                })
            }
        }
    }

    /// The background flow owns the slot from here; it clears it itself when the flow ends.
    fn disarm(&mut self) {
        self.handed_off = true;
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if !self.handed_off {
            release(&self.chat_id);
        }
    }
}

/// Whether a roll over decides what this chat does next: its own, or its parent's, which has told
/// it to stop. Its turn ends are not judged for work left undone then.
pub(crate) fn settles_next(chat_id: &str) -> bool {
    in_flight(chat_id) || CASCADED.lock().unwrap().contains_key(chat_id)
}

/// Whether this chat is rolling over: it asked to in the turn that is open, or the roll over is
/// under way. The roll over archives it at its end.
pub(crate) fn rolling_over(chat_id: &str) -> bool {
    in_flight(chat_id) || PENDING.lock().unwrap().contains_key(chat_id)
}

/// Whether a roll over of this chat is under way.
fn in_flight(chat_id: &str) -> bool {
    IN_FLIGHT.lock().unwrap().contains_key(chat_id)
}

/// Why a roll over ended without handing the work on.
#[derive(Debug, PartialEq, Eq)]
enum Halt {
    /// The chat was archived meanwhile. That is what the person wanted, so it is no failure.
    Archived,
    /// The chat's turn was stopped while it wrote the hand-off.
    Stopped,
    /// Anything else, in plain words for the person.
    Failed(String),
}

impl From<String> for Halt {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

/// `Err` once the chat is archived (or gone).
fn halt_if_archived(rt: &ChatRuntime, chat: &str) -> Result<(), Halt> {
    let archived = rt
        .db()
        .snapshot(|tx| {
            tx.query_row("SELECT archived FROM chats WHERE id = ?1", [chat], |r| {
                r.get::<_, bool>(0)
            })
            .optional()
        })
        .map(|a| a.unwrap_or(true))
        .unwrap_or(false);
    if archived {
        return Err(Halt::Archived);
    }
    Ok(())
}

/// The background flow is over, whichever way: say what has to be said and free the chat. Without
/// a successor the work goes back: what waited is delivered and the stopped children carry on.
fn ended(ctx: &OpCtx, rt: &ChatRuntime, chat: &str, result: Result<(), Halt>) {
    let children: Vec<String> = CASCADED
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, parent)| *parent == chat)
        .map(|(child, _)| child.clone())
        .collect();
    // Freed first, so what is sent from here on is not held.
    release(chat);
    match result {
        Ok(()) => {}
        Err(Halt::Archived) => {
            log::info!("roll over of {chat}: cancelled, the chat was archived");
            // Restored later, it may roll itself over again.
            AUTO_DONE.lock().unwrap().remove(chat);
            rt.add_context_row(
                chat,
                ContextKind::Notice,
                "This chat was archived while it was being rolled over, so the roll over was cancelled and no new chat was started.",
            );
        }
        Err(Halt::Stopped) => {
            AUTO_DONE.lock().unwrap().remove(chat);
            carry_on_children(rt, chat, &children);
            rt.add_context_row(
                chat,
                ContextKind::Notice,
                "The roll over was stopped and no new chat was started.",
            );
            if let Err(e) = rt.command(chat, Cmd::HandOver) {
                log::warn!(
                    "roll over of {chat}: what waited was not handed over: {}",
                    e.message
                );
            }
        }
        Err(Halt::Failed(why)) => {
            log::warn!("roll over of {chat}: {why}");
            try_again_later(chat);
            carry_on_children(rt, chat, &children);
            tell_failed(rt, chat, &why);
            ctx.events.emit(
                AppEvent::new("chat_roll_over_failed")
                    .with("chatId", chat.to_owned())
                    .with("message", why),
            );
        }
    }
}

/// Tell the children a roll over had stopped that it is off.
fn carry_on_children(rt: &ChatRuntime, parent: &str, children: &[String]) {
    for child in children {
        say(
            rt,
            child,
            "Your parent chat was not rolled over after all. Carry on with your task from where you stopped.",
        );
    }
    if !children.is_empty() {
        log::info!(
            "roll over of {parent}: told {} children to carry on",
            children.len()
        );
    }
}

/// Tell the chat its roll over failed, as it was told when it started, so it does not wait for a
/// successor that is not coming. The message opens a turn, after anything that waited.
fn tell_failed(rt: &ChatRuntime, chat: &str, why: &str) {
    say(
        rt,
        chat,
        &format!(
            "The roll over of this chat did not happen. {why} No new chat was started and none is coming, so the work is still yours: carry on with it. If a fresh chat is still wanted, call app_roll_over; it takes effect when your turn ends."
        ),
    );
}

/// One message of the roll over's own to a chat.
fn say(rt: &ChatRuntime, chat: &str, text: &str) {
    if let Err(e) = crate::submit::host_send(
        rt,
        HostSend {
            chat_id: chat,
            submission_id: &uuid::Uuid::new_v4().to_string(),
            text,
            origin: SubmissionOrigin::App,
            page: None,
            kind: Some(MessageKind::RollOver),
            wait: None,
        },
    ) {
        log::warn!("roll over: chat {chat} was not told: {}", e.message);
    }
}

/// The successor's model and effort a roll-over request asked for.
type Target = (Option<String>, Option<String>);

/// What the old chat hands on.
struct Handoff {
    /// The agent's hand-off, as it wrote it.
    text: String,
    /// When it was asked for, Unix ms: what the user wrote from here on goes with it.
    since: i64,
}

/// A roll over the chat asked for itself, waiting for the end of the turn that asked.
struct Asked {
    target: Target,
    /// The newest message the chat had when it asked: the hand-off is a reply after it.
    mark: i64,
    /// When it asked, Unix ms.
    at: i64,
}

/// Roll overs the chat itself asked for with `app_roll_over`, by chat id. A chat that calls a tool
/// is in mid-turn, and a roll over refuses a working chat, so the tool can only leave a note;
/// [`on_turn_end`] runs it.
static PENDING: LazyLock<Mutex<HashMap<String, Asked>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Note that this chat asked to roll itself over when its turn ends; the model and effort must
/// already be validated.
pub(crate) fn tool_request(
    rt: &ChatRuntime,
    chat_id: &str,
    model: Option<String>,
    effort: Option<String>,
) {
    let mark = last_message_id(rt, chat_id).unwrap_or(0);
    PENDING.lock().unwrap().insert(
        chat_id.to_owned(),
        Asked {
            target: (model, effort),
            mark,
            at: helm_core::now_ms(),
        },
    );
}

/// The chat's turn was stopped on purpose: a roll over it asked for with `app_roll_over` is
/// dropped, and nothing is started at this turn end.
pub(crate) fn turn_stopped(chat_id: &str) {
    PENDING.lock().unwrap().remove(chat_id);
    with_flight(chat_id, |f| {
        if !f.own_stop.is_some_and(|until| Instant::now() < until) {
            f.stopped = true;
        }
    });
}

/// The first message of the successor chat. The old chat's title is a `helm://chats/<id>` link
/// so the successor's first message reaches back to the chat it came from; the id is kept in the
/// text as well for agents that read rather than click.
pub fn successor_message(old_title: &str, old_id: &str, handoff: &str) -> String {
    format!(
        "This chat continues [{}](helm://chats/{old_id}) (chat id {old_id}), which was rolled over because its context had grown large. Below is the hand-off its agent wrote. Check the actual state of the repository and any running work yourself, then carry on from \"Left to do\".\n\n---\n\n{handoff}",
        escape_link_text(old_title)
    )
}

/// Make a title safe inside Markdown link text: backslashes, square brackets and backticks get a
/// backslash so a title cannot break the link or open a code span, and newlines collapse to
/// spaces (the message stays one line where the link sits).
fn escape_link_text(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    for c in title.chars() {
        match c {
            '\\' | '[' | ']' | '`' => {
                out.push('\\');
                out.push(c);
            }
            '\n' | '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// `s`, at most `max` bytes of it on a character boundary, with `note` where it was cut.
fn cut(s: &str, max: usize, note: &str) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n\n[{note}]", &s[..end])
}

fn refuse(m: &str) -> ApiError {
    ApiError::new("refused", m)
}

/// The newest message id of the chat (0 when none).
fn last_message_id(rt: &ChatRuntime, chat: &str) -> rusqlite::Result<i64> {
    rt.db().snapshot(|tx| {
        tx.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM messages WHERE chat_id = ?1",
            [chat],
            |r| r.get(0),
        )
    })
}

/// No turn in flight: a settled status and no submission on its way. What a roll over holds back
/// is not on its way.
pub(crate) fn settled(rt: &ChatRuntime, chat: &str) -> bool {
    let quiet = rt
        .db()
        .snapshot(|tx| {
            tx.query_row(
                "SELECT status NOT IN ('starting', 'running', 'stopping')
                        AND NOT EXISTS(SELECT 1 FROM submissions s WHERE s.chat_id = c.id
                            AND s.state IN ('dispatching', 'accepted', 'delivered'))
                 FROM chats c WHERE c.id = ?1",
                [chat],
                |r| r.get::<_, bool>(0),
            )
            .optional()
        })
        .ok()
        .flatten()
        .unwrap_or(true);
    let saved = || {
        rt.db().snapshot(|tx| {
            tx.prepare("SELECT id FROM submissions WHERE chat_id = ?1 AND state = 'saved'")?
                .query_map([chat], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
    };
    quiet && saved().is_ok_and(|ids| ids.iter().all(|sid| holds(rt.db(), chat, sid)))
}

/// Whether the chat has ever answered: without a reply there is nothing to hand over.
fn has_reply(rt: &ChatRuntime, chat: &str) -> rusqlite::Result<bool> {
    rt.db().snapshot(|tx| {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE chat_id = ?1 AND role = 'assistant'
             AND active = 1 AND trim(text) != '')",
            [chat],
            |r| r.get(0),
        )
    })
}

/// The hand-off among what the chat said after `after` ([`choose_handoff`]).
fn handoff_after(rt: &ChatRuntime, chat: &str, after: i64) -> rusqlite::Result<Option<String>> {
    let said = rt.db().snapshot(|tx| {
        let mut st = tx.prepare(
            "SELECT role = 'assistant', text FROM messages
             WHERE chat_id = ?1 AND role IN ('user', 'assistant') AND active = 1 AND id > ?2
             ORDER BY id",
        )?;
        let rows = st.query_map(rusqlite::params![chat, after], |r| {
            Ok((r.get::<_, bool>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(choose_handoff(&said).map(str::to_owned))
}

/// Which reply is the hand-off, from the rows after the request (`true` for one of the agent's),
/// oldest first. A message can reach the chat while it writes the hand-off, and the agent then
/// answers that too, so the newest reply is not always the one. The newest reply laid out under
/// the headings the request asks for wins; a hand-off without them is the last reply from before
/// any other message came in, or else the first reply there is.
fn choose_handoff(said: &[(bool, String)]) -> Option<&str> {
    let reply = |(agent, text): &&(bool, String)| *agent && !text.trim().is_empty();
    let laid_out = said
        .iter()
        .rev()
        .filter(reply)
        .find(|(_, text)| headings_in(text) >= 3);
    let undisturbed = || {
        let quiet = said.iter().take_while(|(agent, _)| *agent);
        quiet.filter(reply).last()
    };
    laid_out
        .or_else(undisturbed)
        .or_else(|| said.iter().find(reply))
        .map(|(_, text)| text.as_str())
}

/// How many of the hand-off's own headings start a line of `text`.
fn headings_in(text: &str) -> usize {
    let starts: Vec<String> = text
        .lines()
        .map(|l| {
            l.trim_start_matches(|c: char| !c.is_alphabetic())
                .to_lowercase()
        })
        .collect();
    ["goal", "done", "left to do", "key files", "open problems"]
        .iter()
        .filter(|h| {
            starts.iter().any(|l| {
                l.strip_prefix(**h)
                    .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
            })
        })
        .count()
}

fn from_the_user(origin: &str) -> bool {
    use SubmissionOrigin as O;
    match O::parse(origin) {
        O::Typed | O::Action | O::Notification | O::Answer | O::Remote => true,
        O::Telegram | O::Voice | O::Speaker => true,
        O::App | O::OtherChat | O::Schedule | O::Page => false,
    }
}

/// The successor has no message of the person's that names the PC they are on, so the brief does
/// when it was another one. The devices crate keeps that, under the stack's id.
fn on_another_pc(rt: &ChatRuntime, chat: &ChatRecord) -> Option<String> {
    let stack = chat.stack_id.as_deref().unwrap_or(&chat.id);
    let pc: String = rt
        .db()
        .snapshot(|tx| {
            tx.query_row(
                "SELECT name FROM device_typed_on WHERE chat_key = ?1",
                [stack],
                |r| r.get(0),
            )
        })
        .ok()?;
    Some(format!(
        "The person is at {pc}, not this PC: their last message here was typed there. A localhost \
         address is no use to them until you offer it with app_forward_port."
    ))
}

/// What the old chat was handed from `since` on, quoted for the successor: the hand-off was
/// written before the agent had dealt with it, or without it. The user's messages stand apart from
/// what other chats, schedules, pages and Helm's own notes sent. `None` when there was nothing.
/// What was still waiting moves over as it is ([`carry_unread`]).
fn later_messages(rt: &ChatRuntime, chat: &str, since: i64) -> Option<String> {
    let rows = rt.db().snapshot(|tx| {
        let mut st = tx.prepare(
            "SELECT s.text, COALESCE(m.origin, 'typed'), m.kind,
                    EXISTS(SELECT 1 FROM chat_attachments a WHERE a.submission_id = s.id)
                    OR EXISTS(SELECT 1 FROM chat_attachment_refs r WHERE r.submission_id = s.id)
             FROM submissions s LEFT JOIN submission_meta m ON m.submission_id = s.id
             WHERE s.chat_id = ?1 AND s.created_at >= ?2
               AND s.state NOT IN ('saved', 'withdrawn', 'superseded', 'rejected')
             ORDER BY s.created_at, s.rowid",
        )?;
        let rows = st.query_map(rusqlite::params![chat, since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, bool>(3)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    });
    let rows = rows.unwrap_or_else(|e| {
        log::warn!("roll over of {chat}: the later messages were not read: {e}");
        Vec::new()
    });
    let (mut user, mut others) = (String::new(), String::new());
    for (text, origin, kind, attached) in rows {
        if about_the_old_session(&origin, kind.as_deref()) {
            continue;
        }
        let out = if from_the_user(&origin) {
            &mut user
        } else {
            &mut others
        };
        out.push('\n');
        let text = cut(
            text.trim(),
            MAX_LATER_BYTES,
            "cut here: the rest is in the old chat",
        );
        for line in text.lines() {
            out.push_str("\n> ");
            out.push_str(line);
        }
        if attached {
            out.push_str("\n(It came with pictures or files, which are in the old chat.)");
        }
    }
    let sections = [
        ("Sent by the user", "Oldest first.", user),
        (
            "Also arrived",
            "Not from the user: other chats, schedules and Helm. Oldest first.",
            others,
        ),
    ];
    let out: Vec<String> = sections
        .into_iter()
        .filter(|(_, _, quoted)| !quoted.is_empty())
        .map(|(title, from, quoted)| {
            format!(
                "## {title} while the hand-off was being written (added by Helm)\n\
                 {from} The hand-off may not cover these, and the old chat may already have \
                 answered some: read its last messages with app_read_chat, then do what is left.{quoted}"
            )
        })
        .collect();
    (!out.is_empty()).then(|| out.join("\n\n"))
}

/// Helm's messages without a kind, and the roll over's own, were about the old session.
fn about_the_old_session(origin: &str, kind: Option<&str>) -> bool {
    (SubmissionOrigin::parse(origin) == SubmissionOrigin::App && kind.is_none())
        || kind == Some(MessageKind::RollOver.as_str())
}

/// `chat_roll_over {chatId, model?, effort?}:` the successor runs on the chat's own model and
/// effort unless the caller names a model (a Claude model id or a `local/<server>/<model>` id),
/// which is how a chat moves to a model its conversation would not otherwise fit.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RollOverArgs {
    chat_id: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
}

/// Validate the successor's model and effort: a named model must at least name a server that
/// is set up (the successor's own creation checks the rest), and effort must be one of the
/// five words. Shared by the op and the agent tool.
pub(crate) fn check_target(
    rt: &ChatRuntime,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<(Option<String>, Option<String>), ApiError> {
    let target_model = match model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => {
            let (server, _) = crate::local::columns(Some(m)).map_err(ApiError::bad_args)?;
            if let Some(server) = &server {
                if rt.local_models().is_some_and(|l| !l.knows(server)) {
                    return Err(ApiError::bad_args(
                        "That local model server is not set up. Add it in Settings > Local models.",
                    ));
                }
            }
            Some(m.to_owned())
        }
        None => None,
    };
    let target_effort = match effort.map(str::trim).filter(|e| !e.is_empty()) {
        Some(e) if crate::catalogue::is_effort(e) => Some(e.to_owned()),
        Some(_) => {
            return Err(ApiError::bad_args(
                "Effort must be low, medium, high, xhigh or max.",
            ))
        }
        None => None,
    };
    Ok((target_model, target_effort))
}

async fn chat_roll_over(ctx: OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: RollOverArgs = crate::ops::parse_args(args)?;
    let rt = ctx.services.need::<ChatRuntime>()?;
    let (target_model, target_effort) = check_target(&rt, a.model.as_deref(), a.effort.as_deref())?;
    let chat = rt
        .db()
        .snapshot(|tx| crate::store::get_chat(tx, &a.chat_id, 0))
        .map_err(crate::ops::sql)?
        .ok_or_else(crate::ops::not_found)?;
    if chat.archived {
        return Err(refuse("That chat is archived."));
    }
    if chat.side_source_id.is_some() {
        return Err(refuse("Promote this side chat before rolling it over."));
    }
    if !settled(&rt, &chat.id) {
        return Err(refuse(
            "This chat is working or has messages waiting. Roll it over when it is idle.",
        ));
    }
    if !has_reply(&rt, &chat.id).map_err(crate::ops::sql)? {
        return Err(refuse(
            "There is nothing to hand over yet: this chat has no replies.",
        ));
    }
    start(&rt, &ctx, &chat, target_model, target_effort, None)?;
    Ok(json!({"started": true}))
}

/// Run the roll-over flow for `chat`: cascade to any working children, then ask for a hand-off,
/// then finish in the background. Shared by the op, the automatic trigger and the agent tool.
/// A chat with a roll over already running is refused; `model` and `effort` must already be
/// validated. What the old chat or its children are told happens here, before the background
/// part starts, so `started: true` means the notices are in. With no working children or helpers
/// that includes the hand-off ask itself; with them it waits, and a failed ask travels
/// as a `chat_roll_over_failed` event. `auto_tokens` is set when Helm starts it by itself: the
/// context the chat reached, for the notice.
fn start(
    rt: &Arc<ChatRuntime>,
    ctx: &OpCtx,
    chat: &ChatRecord,
    model: Option<String>,
    effort: Option<String>,
    auto_tokens: Option<u64>,
) -> Result<(), ApiError> {
    let Some(mut in_flight) = InFlight::take(&chat.id) else {
        return Err(refuse("A roll over for this chat is already running."));
    };
    // Before anything is asked, so the notice stands above the request it explains.
    if let Some(n) = auto_tokens {
        leave_notice(rt, &chat.id, n);
    }
    let children = cascade_targets(rt, chat);
    let helpers = crate::windup::helpers(rt, &chat.id);
    let nothing_runs = children.is_empty() && helpers.is_empty();
    if !nothing_runs {
        // The parent first: a child may ask it about the notice the moment it lands.
        send_heads_up(rt, &chat.id, &children, &helpers);
        send_cascades(rt, chat, &children);
    }
    // With nothing to wait for the ask goes out right here, so `started: true` means the chat
    // has been asked, and a failed send answers as an op error. With children or helpers the ask
    // waits in [`roll_forward`] until they have gone quiet.
    let ask = if nothing_runs {
        let stack = chat.stack_id.clone().unwrap_or_else(|| chat.id.clone());
        let request_id = uuid::Uuid::new_v4().to_string();
        let mark = last_message_id(rt, &chat.id).map_err(crate::ops::sql)?;
        let since = helm_core::now_ms();
        let mid_turn = !settled(rt, &chat.id);
        with_flight(&chat.id, |f| f.asked = true);
        crate::submit::host_send(
            rt,
            HostSend {
                chat_id: &chat.id,
                submission_id: &request_id,
                text: &request_text(rt, &stack, &chat.id, false, false),
                origin: SubmissionOrigin::App,
                page: None,
                kind: Some(MessageKind::RollOver),
                wait: None,
            },
        )
        .inspect_err(|_| {
            // The notice above said it was happening.
            if auto_tokens.is_some() {
                rt.add_context_row(
                    &chat.id,
                    ContextKind::Notice,
                    "The roll-over did not start: this chat could not be asked for its hand-off. Helm tries again when the next turn ends.",
                );
            }
        })?;
        Some(Request {
            id: request_id,
            mark,
            since,
            mid_turn,
        })
    } else {
        None
    };
    let handle = rt.handle().clone();
    let rt = Arc::clone(rt);
    let ctx = ctx.clone();
    let chat = chat.clone();
    handle.spawn(async move {
        let target = (model, effort);
        let result = roll_forward(&ctx, &rt, &chat, children, target, CASCADE_WAIT, ask).await;
        ended(&ctx, &rt, &chat.id, result);
    });
    in_flight.disarm();
    Ok(())
}

/// The line an automatic roll over leaves in the old chat. It is one sentence; the numbers behind it
/// ride in the row: the context reached, the size the chat rolls over at and the window its model
/// holds, each left out when it is not known.
fn leave_notice(rt: &ChatRuntime, chat_id: &str, tokens: u64) {
    let text = crate::autoroll::note();
    match crate::autoroll::size_of(&rt.sh, chat_id) {
        Some(s) => rt.add_rollover_row(
            chat_id,
            &text,
            crate::types::RollInfo {
                tokens,
                at: s.at,
                window: crate::autoroll::model_window(&rt.sh, chat_id),
            },
        ),
        None => rt.add_context_row(chat_id, ContextKind::Notice, &text),
    }
}

/// The hand-off request as it went out.
struct Request {
    /// Its submission.
    id: String,
    /// The newest message the chat had just before.
    mark: i64,
    /// When it went out, Unix ms.
    since: i64,
    /// It went into a turn that was running.
    mid_turn: bool,
}

/// The roll-over flow past the guards: wait (bounded) for the cascaded children, ask the parent
/// for its hand-off, then carry on with the roster appended. `cap` is how long the children get
/// to go quiet; every real roll over passes [`CASCADE_WAIT`]. `ask` is the request [`start`]
/// already sent for a chat with nothing running; otherwise the ask goes out here, after the wait.
async fn roll_forward(
    ctx: &OpCtx,
    rt: &ChatRuntime,
    chat: &ChatRecord,
    children: Vec<CascadeChild>,
    target: Target,
    cap: Duration,
    ask: Option<Request>,
) -> Result<(), Halt> {
    if ask.is_none() {
        wait_for_children(rt, &chat.id, &children, cap).await?;
    }
    let outcome = carry_past_handoff(rt, ctx, chat, &children, target, ask).await;
    // Everything past the wait happens once the children have already been told to stop and
    // write their documents: any failure there — the ask itself, the hand-off, the carry-on
    // — only says "Nothing was changed" of this chat, so it names the ones left holding.
    match outcome {
        Err(Halt::Failed(why)) if !children.is_empty() => {
            Err(Halt::Failed(failed_after_cascade(&why, &children)))
        }
        other => other,
    }
}

/// The roll-over flow after the children settled: send the hand-off ask (unless [`start`]
/// already sent it for a childless chat), wait for the answer, asking again when none comes, then
/// carry on with the roster appended.
async fn carry_past_handoff(
    rt: &ChatRuntime,
    ctx: &OpCtx,
    chat: &ChatRecord,
    children: &[CascadeChild],
    target: Target,
    ask: Option<Request>,
) -> Result<(), Halt> {
    let (model, effort) = target;
    let stack = chat.stack_id.clone().unwrap_or_else(|| chat.id.clone());
    let began = std::time::SystemTime::now();
    let mut ask = ask;
    let mut first_asked = None;
    let mut asks = 0;
    let handoff = loop {
        let request = match ask.take() {
            Some(r) => r,
            None => send_request(rt, chat, &stack, !children.is_empty(), asks > 0)?,
        };
        asks += 1;
        let since = *first_asked.get_or_insert(request.since);
        let why = match wait_for_handoff(rt, chat, &request).await {
            Ok(handoff) => break Handoff { since, ..handoff },
            Err(Halt::Failed(why)) => why,
            Err(halt) => return Err(halt),
        };
        // A stop shows as a quiet chat a moment before it is noted as one.
        tokio::time::sleep(POLL).await;
        if flight(&chat.id).stopped {
            return Err(Halt::Stopped);
        }
        stop_hung_turn(rt, &chat.id).await;
        if asks < HANDOFF_ASKS {
            log::info!("roll over of {}: asking again. {why}", chat.id);
            continue;
        }
        match filed_handoff(&handoff_file(rt, &stack, &chat.id), began) {
            Some(text) => break Handoff { text, since },
            None => return Err(Halt::Failed(why)),
        }
    };
    // The roster is read after the hand-off wait, not before it: a child that writes its
    // document while the parent is still answering counts as written.
    let roster = (!children.is_empty()).then(|| roster_for(rt, children));
    carry_on(ctx, rt, chat, &handoff, roster.as_deref(), model, effort).await
}

/// The file a chat builds its hand-off in when its reply did not arrive.
fn handoff_file(rt: &ChatRuntime, stack: &str, chat: &str) -> PathBuf {
    handoff_dir(rt, stack).join(format!("handoff-{chat}.md"))
}

/// The hand-off request, with what an earlier try left behind: `again` for a second ask.
fn request_text(
    rt: &ChatRuntime,
    stack: &str,
    chat: &str,
    with_subagents: bool,
    again: bool,
) -> String {
    let mut s = handoff_request(&handoff_dir(rt, stack), with_subagents);
    let file = handoff_file(rt, stack, chat);
    if again {
        s.push_str(&format!(
            " Your first try did not arrive. This time write the hand-off into {} section by section as you go, then reply with it.",
            plain_path(&file)
        ));
    }
    if file.is_file() {
        s.push_str(&format!(
            " An earlier try left {}: read it and continue from there.",
            plain_path(&file)
        ));
    }
    s
}

/// Ask the chat for its hand-off.
fn send_request(
    rt: &ChatRuntime,
    chat: &ChatRecord,
    stack: &str,
    with_subagents: bool,
    again: bool,
) -> Result<Request, Halt> {
    let id = uuid::Uuid::new_v4().to_string();
    // The mark is taken when the request goes out, not when the roll over started: a
    // child's note can reach this chat while the children settle, and its reply must
    // not be read as the hand-off.
    let mark = last_message_id(rt, &chat.id).map_err(|e| e.to_string())?;
    let since = helm_core::now_ms();
    let mid_turn = !settled(rt, &chat.id);
    with_flight(&chat.id, |f| f.asked = true);
    crate::submit::host_send(
        rt,
        HostSend {
            chat_id: &chat.id,
            submission_id: &id,
            text: &request_text(rt, stack, &chat.id, with_subagents, again),
            origin: SubmissionOrigin::App,
            page: None,
            kind: Some(MessageKind::RollOver),
            wait: None,
        },
    )
    // An archive that lands just here refuses the send: that is a cancel too.
    .map_err(|e| match halt_if_archived(rt, &chat.id) {
        Err(halt) => halt,
        Ok(()) => Halt::Failed(e.message),
    })?;
    Ok(Request {
        id,
        mark,
        since,
        mid_turn,
    })
}

/// End a turn that ran past the wait, so the next request is not read into it.
async fn stop_hung_turn(rt: &ChatRuntime, chat: &str) {
    if settled(rt, chat) {
        return;
    }
    with_flight(chat, |f| {
        f.own_stop = Some(Instant::now() + Duration::from_secs(60));
    });
    let grace = rt.limits().stop + Duration::from_secs(5);
    let _ = rt.ask(chat, |reply| Cmd::Stop { reply }, grace).await;
    let deadline = Instant::now() + grace;
    while !settled(rt, chat) && Instant::now() < deadline {
        tokio::time::sleep(POLL).await;
    }
}

/// The hand-off the chat built in its file during this roll over, when it is laid out as one.
fn filed_handoff(file: &Path, began: std::time::SystemTime) -> Option<String> {
    let written = std::fs::metadata(file).and_then(|m| m.modified()).ok()?;
    let text = std::fs::read_to_string(file).ok()?;
    // A file's time is coarser than the clock's.
    (written + Duration::from_secs(2) >= began && headings_in(&text) >= 3).then_some(text)
}

/// What ends with the old chat's worker, for the successor to start again if it needs it.
fn ended_with(rt: &ChatRuntime, chat: &str) -> Option<String> {
    let live = rt.live_thread(chat)?;
    let mut out = String::new();
    for t in &live.background_tasks {
        let what = t.command.as_deref().unwrap_or(&t.title);
        out.push_str(&format!("\n- command: {}", cut(what, 300, "cut here")));
    }
    for name in crate::windup::helpers(rt, chat) {
        out.push_str(&format!(
            "\n- helper {name}: it did not stop in time, so check what it left half done"
        ));
    }
    (!out.is_empty()).then(|| {
        format!("## Ended with the old chat (added by Helm)\nThese were still running. Start again what is still needed.{out}")
    })
}

/// Whether the user has written to the chat since `since`.
pub(crate) fn user_wrote_since(rt: &ChatRuntime, chat: &str, since: i64) -> bool {
    rt.db()
        .snapshot(|tx| {
            let mut st = tx.prepare(
                "SELECT COALESCE(m.origin, 'typed') FROM submissions s
                 LEFT JOIN submission_meta m ON m.submission_id = s.id
                 WHERE s.chat_id = ?1 AND s.created_at >= ?2",
            )?;
            let origins =
                st.query_map(rusqlite::params![chat, since], |r| r.get::<_, String>(0))?;
            origins.collect::<rusqlite::Result<Vec<_>>>()
        })
        .is_ok_and(|origins| origins.iter().any(|o| from_the_user(o)))
}

/// The failure of a cascading roll over whose hand-off never arrived: this chat kept its
/// state, but the children had already been stopped for it — the message names them.
fn failed_after_cascade(why: &str, children: &[CascadeChild]) -> String {
    let base = why.strip_suffix(" Nothing was changed.").unwrap_or(why);
    let names = titles(children);
    format!(
        "{base} Nothing was changed to this chat, and the subagents stopped for it were told to \
         carry on: {names}."
    )
}

/// A turn has just ended and the chat is quiet. Two things may be waiting here: a roll over
/// the chat itself asked for with `app_roll_over` (its last reply's text is the hand-off, so
/// the flow runs without the request turn), or — when the chat's context has grown past the
/// roll-over setting — the automatic ask, the same flow the button runs. The chat is idle at
/// this moment, so every guard the op makes holds. Every check is a cheap read; side chats,
/// archived chats, chats without a context reading, and chats already asked once are alone.
pub(crate) fn on_turn_end(sh: &Arc<Shared>, chat_id: &str) {
    // The flow runs on the app's services; until the host seam is attached there is nothing to
    // run it with.
    let Some(seam) = sh.host.get().cloned() else {
        return;
    };
    if in_flight(chat_id) {
        return;
    }
    let asked = PENDING.lock().unwrap().remove(chat_id);
    // The context size an automatic roll over was started at, for the note it leaves.
    let mut auto_tokens = None;
    if asked.is_none() {
        let window = crate::autoroll::window_of(sh, chat_id);
        let over = sh
            .db
            .snapshot(|tx| crate::autoroll::over_the_line(tx, chat_id, window))
            .ok()
            .flatten();
        match over {
            Some(n) if may_fire(chat_id) => {
                auto_tokens = Some(n);
            }
            _ => return,
        }
    }
    let rt = Arc::new(ChatRuntime { sh: sh.clone() });
    let Some(chat) = chat_to_roll(&rt, chat_id) else {
        return;
    };
    if let Some(Asked { target, mark, at }) = asked {
        let (model, effort) = target;
        // The hand-off is the chat's own reply, written in the turn that called the tool: one
        // after the tool call, never an older reply from before it.
        let handoff = handoff_after(&rt, chat_id, mark).ok().flatten();
        match handoff {
            // Written while its helpers still work, a hand-off cannot say how they ended: the
            // chat is asked for one when they have.
            Some(text) if crate::windup::helpers(&rt, chat_id).is_empty() => {
                let handoff = Handoff { text, since: at };
                start_with_handoff(&rt, &seam.ctx, &chat, handoff, model, effort)
            }
            // Nor is there one when the agent ended the turn without writing text.
            _ => {
                if let Err(e) = start(&rt, &seam.ctx, &chat, model, effort, None) {
                    log::warn!("roll over of {chat_id}: {}", e.message);
                    // The tool answered that it was scheduled: the chat is waiting for it.
                    tell_failed(&rt, chat_id, &e.message);
                }
            }
        }
        return;
    }
    start_auto(&rt, &seam.ctx, &chat, auto_tokens);
}

/// A reply in a running turn reported `reached` tokens of context. A turn can go on for hours
/// without ever reaching [`on_turn_end`], so one well past its line is asked now: the request
/// goes into the running turn.
pub(crate) fn on_reply(sh: &Arc<Shared>, chat_id: &str, reached: u64) {
    let Some(seam) = sh.host.get().cloned() else {
        return;
    };
    if settles_next(chat_id) || rolling_over(chat_id) {
        return;
    }
    let window = crate::autoroll::window_of(sh, chat_id);
    let over = sh
        .db
        .snapshot(|tx| crate::autoroll::over_mid_turn(tx, chat_id, window, reached))
        .unwrap_or(false);
    if !over || !may_fire(chat_id) {
        return;
    }
    let rt = Arc::new(ChatRuntime { sh: sh.clone() });
    if let Some(chat) = chat_to_roll(&rt, chat_id) {
        start_auto(&rt, &seam.ctx, &chat, Some(reached));
    }
}

/// The chat's record, when it is one that can roll over.
fn chat_to_roll(rt: &ChatRuntime, chat_id: &str) -> Option<ChatRecord> {
    let chat = rt
        .db()
        .snapshot(|tx| crate::store::get_chat(tx, chat_id, 0))
        .inspect_err(|e| log::warn!("roll over check for {chat_id}: {e}"))
        .ok()??;
    (!chat.archived && chat.side_source_id.is_none()).then_some(chat)
}

/// Start the roll over Helm decided on; one that cannot start is tried again.
fn start_auto(rt: &Arc<ChatRuntime>, ctx: &OpCtx, chat: &ChatRecord, tokens: Option<u64>) {
    if let Err(e) = start(rt, ctx, chat, None, None, tokens) {
        log::warn!("auto roll over of {}: {}", chat.id, e.message);
        AUTO_DONE.lock().unwrap().remove(&chat.id);
    }
}

/// The roll-over flow when the hand-off is already written: no request turn — the successor
/// starts from the text at once. Used when the chat's own turn ended with `app_roll_over`
/// pending and its last reply is the hand-off. The cascade still runs: the children are told
/// to write their own documents and the roster is appended after the parent's text, because
/// the parent wrote its hand-off before any of them existed. The parent's agent asked for this
/// roll over itself, so it needs no word about it; the person gets a line on what it waits for.
fn start_with_handoff(
    rt: &Arc<ChatRuntime>,
    ctx: &OpCtx,
    chat: &ChatRecord,
    handoff: Handoff,
    model: Option<String>,
    effort: Option<String>,
) {
    let Some(mut in_flight) = InFlight::take(&chat.id) else {
        return;
    };
    with_flight(&chat.id, |f| f.asked = true);
    let children = cascade_targets(rt, chat);
    if !children.is_empty() {
        rt.add_context_row(
            &chat.id,
            ContextKind::Notice,
            &format!(
                "This chat rolls over once its working subagents have written their own roll-over documents, or after {} minutes at most: {}.",
                CASCADE_WAIT.as_secs() / 60,
                titles(&children)
            ),
        );
        send_cascades(rt, chat, &children);
    }
    let handle = rt.handle().clone();
    let rt = Arc::clone(rt);
    let ctx = ctx.clone();
    let chat = chat.clone();
    handle.spawn(async move {
        let result = match wait_for_children(&rt, &chat.id, &children, CASCADE_WAIT).await {
            Ok(()) => {
                let roster = (!children.is_empty()).then(|| roster_for(&rt, &children));
                carry_on(&ctx, &rt, &chat, &handoff, roster.as_deref(), model, effort).await
            }
            halted => halted,
        };
        ended(&ctx, &rt, &chat.id, result);
    });
    in_flight.disarm();
}

/// Wait for the chat's reply to the hand-off request. The chat being archived ends the wait: its
/// turn is stopped then, and whatever it had written so far starts nothing.
async fn wait_for_handoff(
    rt: &ChatRuntime,
    chat: &ChatRecord,
    request: &Request,
) -> Result<Handoff, Halt> {
    let deadline = Instant::now() + HANDOFF_CAP;
    let mut worked = Duration::ZERO;
    loop {
        if worked >= HANDOFF_WAIT || Instant::now() >= deadline {
            withdraw_request(rt, &chat.id, &request.id);
            return Err(Halt::Failed(
                "The agent did not write a hand-off in time. Nothing was changed.".into(),
            ));
        }
        tokio::time::sleep(POLL).await;
        // Quiet is read before archived: an archive marks the chat first and stops its turn
        // afterwards, so a chat that is quiet because of one always reads as archived here.
        let quiet = settled(rt, &chat.id);
        halt_if_archived(rt, &chat.id)?;
        if !quiet {
            if !waits_its_turn(rt, &chat.id, &request.id) {
                worked += POLL;
            }
            match handoff_in_a_loop(rt, chat, &request.id).map_err(|e| e.to_string())? {
                Some(text) => {
                    return Ok(Handoff {
                        text,
                        since: request.since,
                    })
                }
                None => continue,
            }
        }
        // The request's own place in the chat; a child's note can stand between the mark and it.
        let asked_at = rt
            .db()
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT id FROM messages WHERE chat_id = ?1 AND source_key = ?2",
                    [&chat.id, &format!("u:{}", request.id)],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
            })
            .map_err(|e| e.to_string())?
            .unwrap_or(request.mark);
        // Asked in the middle of a turn, the agent may just have worked on: then only a reply
        // laid out as a hand-off counts, and it is asked again now that it is quiet.
        let text = handoff_after(rt, &chat.id, asked_at)
            .map_err(|e| e.to_string())?
            .filter(|text| !request.mid_turn || headings_in(text) >= 3)
            .ok_or_else(|| {
                "The agent stopped without writing a hand-off. Nothing was changed.".to_owned()
            })?;
        return Ok(Handoff {
            text,
            since: request.since,
        });
    }
}

/// The hand-off of a turn that will not end. Some models write it and then make one needless
/// tool call after another, writing it again after each, until the wait runs out. Once
/// [`HANDOFF_STRAYS`] calls have followed a laid-out hand-off, the newest one is taken.
fn handoff_in_a_loop(
    rt: &ChatRuntime,
    chat: &ChatRecord,
    request_id: &str,
) -> rusqlite::Result<Option<String>> {
    // A packet file goes into the hand-off folder, which is named after the stack.
    let folder = chat.stack_id.as_deref().unwrap_or(&chat.id);
    let rows = rt.db().snapshot(|tx| {
        let mut st = tx.prepare(
            "SELECT role, CASE role WHEN 'assistant' THEN text ELSE '' END
             FROM messages
             WHERE chat_id = ?1 AND active = 1
               AND id > (SELECT id FROM messages WHERE chat_id = ?1 AND source_key = ?2)
               AND (role IN ('assistant', 'user')
                    OR role = 'toolResult' AND instr(COALESCE(details, ''), ?3) = 0
                       -- Long arguments are stored cut short, the path with them.
                       AND json_valid(json_extract(details, '$.toolArgs')))
             ORDER BY id",
        )?;
        let rows = st.query_map([&chat.id, &format!("u:{request_id}"), folder], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    let mut newest = None;
    let mut strays = 0;
    for (role, text) in rows {
        match role.as_str() {
            "user" => (newest, strays) = (None, 0),
            "toolResult" => strays += u32::from(newest.is_some()),
            _ if headings_in(&text) >= 3 => newest = Some(text),
            _ => {}
        }
    }
    Ok(newest.filter(|_| strays >= HANDOFF_STRAYS))
}

/// Whether the request has not been taken up yet: still saved, its start held, or queued at the
/// model server.
fn waits_its_turn(rt: &ChatRuntime, chat: &str, request_id: &str) -> bool {
    rt.db()
        .snapshot(|tx| {
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM submissions WHERE id = ?2 AND state = 'saved')
                     OR EXISTS(SELECT 1 FROM chat_dispatch_holds WHERE chat_id = ?1)
                     OR EXISTS(SELECT 1 FROM chat_activity WHERE chat_id = ?1 AND local_ahead > 0)",
                [chat, request_id],
                |r| r.get::<_, bool>(0),
            )
        })
        .unwrap_or(false)
}

/// The hand-off request is still waiting in the queue after the wait ran out: take it back, so it
/// does not run later, ahead of the user's next message. A request already on its way is left.
/// The whole waiting start goes back, so a message of the user's that waits behind it returns to
/// their draft with it; nothing is lost.
fn withdraw_request(rt: &ChatRuntime, chat: &str, request_id: &str) {
    let waiting = rt
        .db()
        .snapshot(|tx| {
            tx.query_row(
                "SELECT state = 'saved' FROM submissions WHERE id = ?1",
                [request_id],
                |r| r.get::<_, bool>(0),
            )
            .optional()
        })
        .ok()
        .flatten()
        .unwrap_or(false);
    if waiting {
        // A chat the user parked by hand stays parked: only the request goes back.
        crate::queue::cancel_waiting_keeping_park(rt, chat);
    }
}

/// The hand-off exists: start the successor, hand it the brief, take the old chat's place and
/// archive the old chat. `roster` is the machine-written list of the cascaded children; it rides
/// after the byte-cut so a long hand-off can never swallow it, and what the user wrote after the
/// hand-off was asked for comes last.
async fn carry_on(
    ctx: &OpCtx,
    rt: &ChatRuntime,
    chat: &ChatRecord,
    handoff: &Handoff,
    roster: Option<&str>,
    model: Option<String>,
    effort: Option<String>,
) -> Result<(), Halt> {
    halt_if_archived(rt, &chat.id)?;
    let mut create = json!({"cwd": chat.cwd, "projectId": chat.project_id});
    // The successor stays on the old chat's board while that board still takes chats; otherwise
    // the host picks its home as for any new chat.
    let boards = crate::store::Boards::of(&ctx.services);
    let board = rt
        .db()
        .snapshot(|tx| {
            Ok::<_, rusqlite::Error>(match boards.chat_board(tx, &chat.id)? {
                Some(b) => boards
                    .board(tx, &b)?
                    .filter(|s| !s.archived && !s.stale)
                    .map(|s| s.id),
                None => None,
            })
        })
        .map_err(|e| e.to_string())?;
    if let Some(b) = board {
        create["boardId"] = json!(b);
    }
    // The asked-for model and effort win; otherwise the successor keeps the old chat's.
    if let Some(m) = model.as_ref().or(chat.model.as_ref()) {
        create["model"] = json!(m);
    }
    if let Some(e) = effort.as_ref().or(chat.effort.as_ref()) {
        create["effort"] = json!(e);
    }
    let ctx2 = ctx.clone();
    let made = tokio::task::spawn_blocking(move || crate::ops::chat_create_carried(&ctx2, create))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.message)?;
    let new_id = made["id"].as_str().unwrap_or_default().to_owned();
    // The successor belongs to the old chat's person before anything runs in it: its first turn
    // reads that person's rules, memories and settings when its worker launches.
    if let Err(e) = rt.db().write(|tx| carry_person(tx, &chat.id, &new_id)) {
        log::warn!("roll over of {}: the successor kept no owner: {e}", chat.id);
    }
    if let Err(e) = rt
        .db()
        .write(|tx| crate::follow::inherit(tx, &chat.id, &new_id))
    {
        log::warn!(
            "roll over of {}: the successor lost its channel: {e}",
            chat.id
        );
    }
    // Before anything runs: Gather only must hold from the successor's first turn.
    if let Err(e) = rt.db().write(|tx| carry_switches(tx, &chat.id, &new_id)) {
        log::warn!(
            "roll over of {}: the successor did not keep the chat's switches: {e}",
            chat.id
        );
    }
    if let Some(j) = rt.sh.stop_judge.get() {
        j.agent_mode_carried(&chat.id, &new_id);
    }
    // The successor carries on in the mode the old chat was in.
    if let Some(m) = crate::submit::picked_mode(&chat.id) {
        crate::submit::seed_mode(&new_id, &m);
    }
    // Muted (and made by the same chat) before its brief, so nothing it does is announced
    // when the old chat was not.
    if let Err(e) = rt
        .db()
        .write(|tx| crate::mute::inherit(tx, &chat.id, &new_id, helm_core::now_ms()))
    {
        log::warn!(
            "roll over of {}: the successor's mute was not set: {e}",
            chat.id
        );
    }
    // Told before its first message goes out, so the project's startup carries on from this chat's.
    if let Err(e) = rt.db().write(|tx| {
        tx.execute(
            "INSERT OR REPLACE INTO chat_succession(chat_id, predecessor_id) VALUES (?1, ?2)",
            [&new_id, &chat.id],
        )
    }) {
        log::warn!(
            "roll over of {}: the successor's predecessor was not recorded: {e}",
            chat.id
        );
    }
    // The successor keeps the old chat's title as it is: the work keeps its name across a roll
    // over, and the hand-off message inside the new chat says which chat it came from.
    let successor_title = chat.title.clone();
    let _ = crate::titles::rename(rt, &new_id, &successor_title);
    // Archived while the new chat was being made: it holds nothing yet, so it goes again.
    if let Err(halt) = halt_if_archived(rt, &chat.id) {
        discard(ctx, rt, &new_id).await;
        return Err(halt);
    }
    // From here nothing runs on the old chat: what comes now is read by the successor.
    with_flight(&chat.id, |f| f.moving = true);
    // Read last, so a message sent a moment ago is in it too.
    let later = later_messages(rt, &chat.id, handoff.since);
    let text = cut(
        &handoff.text,
        MAX_HANDOFF_BYTES,
        "hand-off cut here: it was too long",
    );
    let ended = ended_with(rt, &chat.id);
    let away = on_another_pc(rt, chat);
    let body = [
        Some(text.as_str()),
        away.as_deref(),
        roster,
        ended.as_deref(),
        later.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n\n");
    let message = successor_message(&chat.title, &chat.id, &body);
    let sent = crate::submit::chat_send(
        rt,
        ChatSendArgs {
            chat_id: new_id.clone(),
            submission_id: uuid::Uuid::new_v4().to_string(),
            text: message,
            action: SendAction::Default,
            draft_revision: 0,
            origin: Some(SendOrigin::Action),
            attachments: None,
            context: None,
            page_title: None,
            page_overview: None,
            // The successor's brief is Helm's own continuation word: the kind marks it as roll-over's
            // own, so the transcript folds it under one collapsed line.
            kind: Some(MessageKind::RollOver),
        },
        None,
    );
    if let Err(e) = sent {
        // The successor never got its brief: remove it and leave the old chat as it was.
        discard(ctx, rt, &new_id).await;
        return Err(Halt::Failed(format!(
            "The new chat could not be started ({}). Nothing was changed.",
            e.message
        )));
    }
    // Stop first: the old chat should be idle, but never archive over a working one.
    if !settled(rt, &chat.id) {
        let _ = rt
            .ask(
                &chat.id,
                |reply| Cmd::StopNoResend { reply },
                rt.limits().stop + Duration::from_secs(5),
            )
            .await;
    }
    // The successor's place, the stack links on both rows, the succession row and the old chat's
    // archive are one transaction: a finished roll over has its whole end state or none of it. The
    // succession row went in before the successor's first message (the project's startup carry-on
    // reads it while that message is on its way); it is written here too so this transaction
    // stands on its own.
    let stack = chat.stack_id.clone().unwrap_or_else(|| chat.id.clone());
    let mut tries = 1;
    let (changed, ended) = loop {
        let now = helm_core::now_ms();
        let wrote = rt.db().write(|tx| {
            // The successor stands where the old chat stood, and keeps what it was (muted or not,
            // and who made it): its place in the sidebar, and the chats started under the old one.
            let changed = take_place(tx, &chat.id, &new_id, now)?;
            let ended = end_roll_over(tx, &chat.id, &new_id, &stack, now)?;
            Ok::<_, rusqlite::Error>((changed, ended))
        });
        match wrote {
            Ok(done) => break done,
            Err(e) if tries < END_TRIES => {
                log::warn!("roll over of {}: the last save failed: {e}", chat.id);
                tries += 1;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            // Two chats must not carry on the same work: the old one keeps it.
            Err(e) => {
                let _ = rt
                    .ask(
                        &new_id,
                        |reply| Cmd::StopNoResend { reply },
                        rt.limits().stop + Duration::from_secs(5),
                    )
                    .await;
                discard(ctx, rt, &new_id).await;
                return Err(Halt::Failed(format!(
                    "The new chat could not take over ({e}), so it was removed. Nothing was changed."
                )));
            }
        }
    };
    ctx.events
        .emit(AppEvent::new("sidebar").with("chatIds", json!(changed)));
    announce_item_links(rt, &new_id);
    let (archived, unread) = ended.map_err(|r| {
        format!(
            "The new chat is started but the old one was not archived: {}",
            r.message
        )
    })?;
    for sid in unread {
        if let Err(e) = rt.command(&new_id, Cmd::Dispatch(sid)) {
            log::warn!(
                "roll over of {}: a message waits for its next start: {}",
                chat.id,
                e.message
            );
        }
    }
    // The successor's record changed under any window already holding it (the archive write moved
    // the unsent draft and the open-item state to it): say so before the window moves over.
    if let Ok(clock) = ctx.services.need::<Clock>() {
        let rev = clock.next();
        if let Ok(Some(rec)) = rt
            .db()
            .snapshot(|tx| crate::store::get_chat(tx, &new_id, rev))
        {
            ctx.events.emit(
                ChatEvent::Chat {
                    chat: Box::new(rec),
                }
                .to_app_event(),
            );
        }
    }
    if archived {
        // What the `chat_archive` op does after its write: retire or stop the actor, let the UI
        // hear the row change, and republish attention. The roll over has happened by now, so a
        // missing service stops the notice, not the flow.
        rt.archived(&chat.id);
        if let Ok(clock) = ctx.services.need::<Clock>() {
            let rev = clock.next();
            if let Ok(Some(rec)) = rt
                .db()
                .snapshot(|tx| crate::store::get_chat(tx, &chat.id, rev))
            {
                ctx.events.emit(
                    ChatEvent::Chat {
                        chat: Box::new(rec),
                    }
                    .to_app_event(),
                );
            }
        }
        rt.publish_attention();
    }
    // ifViewing is the old chat: the window follows only while the user is still looking at it,
    // otherwise the UI shows the title as a notice with an Open button.
    ctx.events.emit(
        AppEvent::new("shell_open_chat")
            .with("chatId", new_id)
            .with("ifViewing", chat.id.clone())
            .with("title", successor_title),
    );
    Ok(())
}

/// Remove a successor that is not taking over: its succession row, so nothing is sent on to it,
/// and the chat by the normal archive and delete ops, so the sidebar hears about it.
async fn discard(ctx: &OpCtx, rt: &ChatRuntime, new_id: &str) {
    if let Err(e) = rt
        .db()
        .write(|tx| tx.execute("DELETE FROM chat_succession WHERE chat_id = ?1", [new_id]))
    {
        log::warn!("roll over: the removed chat {new_id} stayed recorded as a successor: {e}");
    }
    let (ctx, args) = (ctx.clone(), json!({"chatId": new_id}));
    let _ = tokio::task::spawn_blocking(move || {
        crate::manage::chat_archive(&ctx, args.clone())
            .and_then(|_| crate::manage::chat_delete(&ctx, args))
    })
    .await;
}

/// Make `new` belong to the person `old` belongs to, and show it to the same profiles.
fn carry_person(tx: &rusqlite::Transaction<'_>, old: &str, new: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE chats SET profile_id = (SELECT profile_id FROM chats WHERE id = ?1) WHERE id = ?2",
        [old, new],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO chat_shares(chat_id, profile_id)
         SELECT ?2, profile_id FROM chat_shares WHERE chat_id = ?1",
        [old, new],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO chat_tags(chat_id, tag)
         SELECT ?2, tag FROM chat_tags WHERE chat_id = ?1",
        [old, new],
    )?;
    Ok(())
}

/// Give `new` the old chat's parent, position and pin, move the old chat's children under it, and
/// copy its mute and creator. Returns the chats whose sidebar rows changed.
fn take_place(
    tx: &rusqlite::Transaction<'_>,
    old: &str,
    new: &str,
    now: i64,
) -> rusqlite::Result<Vec<String>> {
    tx.execute(
        "UPDATE chats SET (parent_chat_id, position, pinned) =
             (SELECT parent_chat_id, position, pinned FROM chats WHERE id = ?1)
         WHERE id = ?2",
        [old, new],
    )?;
    tx.execute(
        "INSERT OR REPLACE INTO chat_parents_elsewhere(chat_id, parent_chat_id)
         SELECT ?2, parent_chat_id FROM chat_parents_elsewhere WHERE chat_id = ?1",
        [old, new],
    )?;
    carry_person(tx, old, new)?;
    let children: Vec<String> = {
        let mut st = tx.prepare("SELECT id FROM chats WHERE parent_chat_id = ?1 AND id <> ?2")?;
        let rows = st.query_map([old, new], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    tx.execute(
        "UPDATE chats SET parent_chat_id = ?2 WHERE parent_chat_id = ?1 AND id <> ?2",
        [old, new],
    )?;
    crate::mute::inherit(tx, old, new, now)?;
    carry_switches(tx, old, new)?;
    move_item_links(tx, old, new)?;
    move_owed(tx, old, new)?;
    let mut changed = vec![new.to_owned(), old.to_owned()];
    changed.extend(children);
    Ok(changed)
}

/// Other crates keep some of what a chat has in tables of their own; a database without one holds
/// nothing there.
fn has_table(tx: &rusqlite::Transaction<'_>, table: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table],
        |r| r.get(0),
    )
}

/// The switches set on the old chat hold in the successor: fast mode, the roll-over size, the
/// end-of-turn check, reply length, Gather only, the Spanish setting, the side panel's context
/// eye and the number of pictures a round makes. What the successor already has of its own stays.
fn carry_switches(tx: &rusqlite::Transaction<'_>, old: &str, new: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE chats SET
             fast_mode = COALESCE(fast_mode, (SELECT fast_mode FROM chats WHERE id = ?1)),
             rollover_tokens =
                 COALESCE(rollover_tokens, (SELECT rollover_tokens FROM chats WHERE id = ?1)),
             end_check = COALESCE(end_check, (SELECT end_check FROM chats WHERE id = ?1)),
             list_hidden = (SELECT list_hidden FROM chats WHERE id = ?1)
         WHERE id = ?2",
        [old, new],
    )?;
    for (table, columns) in [
        ("chat_verbosity", "level, saved_at"),
        (
            "chat_gather_modes",
            "gather, set_by, reason, set_at, told_off",
        ),
        ("es_chat", "mode"),
        ("panel_context", "enabled"),
        ("picture_counts", "count, updated_at"),
    ] {
        if has_table(tx, table)? {
            tx.execute(
                &format!(
                    "INSERT OR IGNORE INTO {table}(chat_id, {columns})
                     SELECT ?2, {columns} FROM {table} WHERE chat_id = ?1"
                ),
                [old, new],
            )?;
        }
    }
    Ok(())
}

/// What the old session was still owed goes to the successor: the waits that would wake it (its
/// archive would cancel them), a question it put to the user, the model it goes back to once a
/// Claude limit opens, and comments on the changes not sent yet.
fn move_owed(tx: &rusqlite::Transaction<'_>, old: &str, new: &str) -> rusqlite::Result<()> {
    for (table, only) in [
        ("agent_waits", " AND delivered = 0 AND state <> 'cancelled'"),
        ("chat_flags", ""),
        ("chat_limit_moves", ""),
        ("review_comments", ""),
    ] {
        if has_table(tx, table)? {
            tx.execute(
                &format!("UPDATE OR IGNORE {table} SET chat_id = ?2 WHERE chat_id = ?1{only}"),
                [old, new],
            )?;
        }
    }
    Ok(())
}

/// The board items the old session was linked to move to the successor, main chat and all.
fn move_item_links(tx: &rusqlite::Transaction<'_>, old: &str, new: &str) -> rusqlite::Result<()> {
    if !has_table(tx, "item_chat_links")? {
        return Ok(());
    }
    // The successor's agent may have linked one itself already: it still takes the main mark.
    tx.execute(
        "UPDATE item_chat_links SET is_main = 1 WHERE chat_id = ?2 AND item_id IN
             (SELECT item_id FROM item_chat_links WHERE chat_id = ?1 AND is_main = 1)",
        [old, new],
    )?;
    tx.execute(
        "UPDATE OR IGNORE item_chat_links SET chat_id = ?2 WHERE chat_id = ?1",
        [old, new],
    )?;
    tx.execute("DELETE FROM item_chat_links WHERE chat_id = ?1", [old])?;
    Ok(())
}

/// Tell what shows board items that the successor has some now.
fn announce_item_links(rt: &ChatRuntime, chat: &str) {
    let ids = rt.db().snapshot(|tx| {
        let mut st = tx.prepare("SELECT item_id FROM item_chat_links WHERE chat_id = ?1")?;
        let rows = st.query_map([chat], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    });
    if let Some(ids) = ids.ok().filter(|ids| !ids.is_empty()) {
        rt.sh
            .events
            .emit(AppEvent::new("item_links").with("itemIds", json!(ids)));
    }
}

/// What the user had half-done in the old chat's composer goes with the work, so a roll over is
/// seamless: the unsent draft, the pictures and file or chat references staged beside it, and
/// the open-item state (which transcript cards are opened, whether the sidebar row is expanded).
/// They move rather than copy: the old session is archived and the successor is where the chat
/// lives now, so one composer holds the draft and a restored old chat cannot send it a second
/// time. Staged files are stored under the attachment's own id, so moving its row is enough.
fn carry_composer(
    tx: &rusqlite::Transaction<'_>,
    old: &str,
    new: &str,
    now: i64,
) -> rusqlite::Result<()> {
    let (draft, revision, state): (Option<String>, i64, Option<String>) = tx.query_row(
        "SELECT draft, draft_revision, sidebar_state FROM chats WHERE id = ?1",
        [old],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if let Some(text) = draft.filter(|d| !d.is_empty()) {
        // A revision newer than either chat's, the way the composer numbers its own saves, so
        // the successor's composer takes the text up and the old one lets it go.
        let next = now.max(revision + 1);
        tx.execute(
            "UPDATE chats SET draft = ?1, draft_revision = MAX(?2, draft_revision + 1) WHERE id = ?3",
            rusqlite::params![text, next, new],
        )?;
        tx.execute(
            "UPDATE chats SET draft = '', draft_revision = ?1 WHERE id = ?2",
            rusqlite::params![next, old],
        )?;
    }
    if state.is_some() {
        tx.execute(
            "UPDATE chats SET sidebar_state = ?1 WHERE id = ?2",
            rusqlite::params![state, new],
        )?;
    }
    for table in ["chat_attachments", "chat_attachment_refs"] {
        tx.execute(
            &format!(
                "UPDATE {table} SET chat_id = ?1 WHERE chat_id = ?2 AND submission_id IS NULL"
            ),
            [new, old],
        )?;
    }
    Ok(())
}

/// Move the messages Claude never read (the user's, other chats', schedules', pages' and Helm's own
/// notices) to the successor, and return them oldest first for it to be handed. What was
/// [`about_the_old_session`] stays.
fn carry_unread(
    tx: &rusqlite::Transaction<'_>,
    old: &str,
    new: &str,
) -> rusqlite::Result<Vec<String>> {
    let mut st = tx.prepare(
        "SELECT s.id, COALESCE(m.origin, 'typed'), m.kind
         FROM submissions s LEFT JOIN submission_meta m ON m.submission_id = s.id
         WHERE s.chat_id = ?1 AND s.state IN ('saved', 'queued')
         ORDER BY s.created_at, s.rowid",
    )?;
    let rows = st
        .query_map([old], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut moved = Vec::new();
    for (id, origin, kind) in rows {
        if about_the_old_session(&origin, kind.as_deref()) {
            continue;
        }
        // It follows the brief, so it is read in the turn the brief opens. Its time moves past
        // the brief's: what still waits for the new worker goes out oldest first.
        tx.execute(
            "UPDATE submissions SET chat_id = ?1, mode = 'steer', created_at = MAX(created_at,
                 COALESCE((SELECT MAX(created_at) FROM submissions WHERE chat_id = ?1), 0) + 1)
             WHERE id = ?2",
            [new, &id],
        )?;
        // It may have been handed over once and come back unread; the turn it was for is the old chat's.
        tx.execute(
            "UPDATE submission_meta SET run_id = NULL, priority = NULL WHERE submission_id = ?1",
            [&id],
        )?;
        for table in ["chat_attachments", "chat_attachment_refs"] {
            tx.execute(
                &format!("UPDATE {table} SET chat_id = ?1 WHERE submission_id = ?2"),
                [new, &id],
            )?;
        }
        moved.push(id);
    }
    Ok(moved)
}

/// The last write of a roll over: the old chat is archived and linked to its successor, and its
/// unread messages ([`carry_unread`]) and composer (draft, staged pictures and references, open
/// cards) move over. They are one transaction, so the composer never ends up in the successor
/// while the user is still in an old chat that was not archived: both happen or neither does. A
/// refused archive moves nothing.
fn end_roll_over(
    tx: &rusqlite::Transaction<'_>,
    old: &str,
    new: &str,
    stack: &str,
    now: i64,
) -> rusqlite::Result<Result<(bool, Vec<String>), crate::archive::Refusal>> {
    // Before the archive, which marks what is still unsent as not sent. The only refusal is a chat
    // that no longer exists, which has no messages either.
    let unread = carry_unread(tx, old, new)?;
    let archived = link_and_archive(tx, old, new, stack, now)?;
    if archived.is_ok() {
        carry_composer(tx, old, new, now)?;
    }
    Ok(archived.map(|archived| (archived, unread)))
}

/// The end of a roll over in one transaction: the stack links on both rows (the old session
/// points at the successor, the successor back at it, both carry the stack id), the recorded
/// succession its other readers use, and the old chat's archive. `Ok(true)` when this is what
/// archived it.
fn link_and_archive(
    tx: &rusqlite::Transaction<'_>,
    old: &str,
    new: &str,
    stack: &str,
    now: i64,
) -> rusqlite::Result<Result<bool, crate::archive::Refusal>> {
    tx.execute(
        "UPDATE chats SET stack_id = ?3, next_session_id = ?2 WHERE id = ?1",
        [old, new, stack],
    )?;
    tx.execute(
        "UPDATE chats SET stack_id = ?3, prev_session_id = ?1 WHERE id = ?2",
        [old, new, stack],
    )?;
    tx.execute(
        "INSERT OR REPLACE INTO chat_succession(chat_id, predecessor_id) VALUES (?1, ?2)",
        [new, old],
    )?;
    crate::archive::archive_in_tx(tx, old, now)
}

/// The roll-over stack of a chat: every session sharing its `stack_id`, oldest first, and the
/// newest of them — where the chat carries on. A chat no roll over has touched answers with a
/// stack of one, itself; a chat that does not exist answers `None`.
pub(crate) fn stack_of(
    tx: &rusqlite::Transaction<'_>,
    chat_id: &str,
) -> rusqlite::Result<Option<ChatStack>> {
    // The outer Option is the row; the inner one is the chat's stack id, null until some roll
    // over touches it.
    let found: Option<Option<String>> = tx
        .query_row("SELECT stack_id FROM chats WHERE id = ?1", [chat_id], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(stack) = found else {
        return Ok(None);
    };
    let mut st = tx.prepare(match &stack {
        Some(_) => {
            "SELECT id, title, archived, created_at, next_session_id FROM chats
                 WHERE stack_id = ?1 ORDER BY created_at, id"
        }
        None => {
            "SELECT id, title, archived, created_at, next_session_id FROM chats
                 WHERE id = ?1"
        }
    })?;
    let rows = match &stack {
        Some(s) => st.query_map([s.as_str()], map_session),
        None => st.query_map([chat_id], map_session),
    }?;
    let mut sessions: Vec<StackSession> = Vec::new();
    let mut latest = chat_id.to_owned();
    for row in rows {
        let (session, next) = row?;
        if next.is_none() {
            latest = session.id.clone();
        }
        sessions.push(session);
    }
    Ok(Some(ChatStack {
        stack_id: stack,
        latest_id: latest,
        sessions,
    }))
}

fn map_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<(StackSession, Option<String>)> {
    Ok((
        StackSession {
            id: r.get(0)?,
            title: r.get(1)?,
            archived: r.get(2)?,
            created_at: r.get(3)?,
        },
        r.get(4)?,
    ))
}

/// A hand-over for a channel that rolls its chats over early and needs no model turn to carry
/// the work (a voice lane does this): `new` is a chat the caller has just started, and it takes
/// over `old`. Everything a finished roll over leaves behind stays as it is — both stack links,
/// the succession row its other readers use, the old chat's archive, its composer and its place
/// in the sidebar — followed by the same notices (`sidebar`, both chat records, the actor stop,
/// attention). Errors when either chat is gone or archived already, when `old` has a successor
/// of its own, or when `new` already belongs to a stack: nothing moves in any of those cases, so
/// the caller keeps using `old`. The checks run inside the write, before any link, so a refusal
/// never leaves half the hand-over applied.
pub fn link_successor(rt: &ChatRuntime, old: &str, new: &str) -> Result<(), String> {
    link_checked(rt, old, new, None)
}

/// [`link_successor`], with one more look taken inside the write: `guard`, when given, answers
/// whether `old` is still fit to be carried over. Anything a caller checked from a separate read
/// may have changed by the time this write runs — the person may have sent into `old` in between,
/// for instance, and archiving would mark that message Not sent under them. A guard re-running
/// that check here, holding the same lock as the link writes, closes the gap: if anything moved,
/// nothing moves. The refusal text names what the caller should try instead of this chat; every
/// other rule is [`link_successor`]'s.
fn link_checked(
    rt: &ChatRuntime,
    old: &str,
    new: &str,
    guard: Option<&dyn Fn(&rusqlite::Transaction<'_>) -> bool>,
) -> Result<(), String> {
    if old == new {
        return Err("The chat cannot take over itself.".to_owned());
    }
    let now = helm_core::now_ms();
    let changed = rt
        .db()
        .write(|tx| -> rusqlite::Result<Result<Vec<String>, String>> {
            let old_row: Option<(Option<String>, Option<String>, i64)> = tx
                .query_row(
                    "SELECT stack_id, next_session_id, archived FROM chats WHERE id = ?1",
                    [old],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((stack, next, archived)) = old_row else {
                return Ok(Err("The chat to carry over does not exist.".to_owned()));
            };
            if archived != 0 {
                return Ok(Err("The chat to carry over is already archived.".to_owned()));
            }
            if next.is_some() {
                return Ok(Err("The chat has already been carried over.".to_owned()));
            }
            let new_row: Option<(Option<String>, i64)> = tx
                .query_row(
                    "SELECT prev_session_id, archived FROM chats WHERE id = ?1",
                    [new],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match new_row {
                None => return Ok(Err("The successor chat does not exist.".to_owned())),
                Some((Some(_), _)) => {
                    return Ok(Err(
                        "The successor is already in a roll-over stack.".to_owned()
                    ))
                }
                Some((_, 1)) => {
                    return Ok(Err("The successor is already archived.".to_owned()));
                }
                Some((None, _)) => {}
            }
            if guard.is_some_and(|g| !g(tx)) {
                return Ok(Err(
                    "The chat was used or became busy after it was checked.".to_owned(),
                ));
            }
            // The checks above leave nothing for the archive to refuse but a vanished chat,
            // which this same transaction has just ruled out — so links and archive cannot
            // part company. The successor stands where the old chat stood: the sidebar place
            // joins the roll over's own writes here rather than in its earlier pass, because
            // this flow is one write start to finish.
            let stack = stack.unwrap_or_else(|| old.to_owned());
            let archived = link_and_archive(tx, old, new, &stack, now)?;
            match archived {
                Ok(true) => {}
                Ok(false) => {
                    return Ok(Err("The chat to carry over is already archived.".to_owned()))
                }
                Err(r) => return Ok(Err(r.message)),
            }
            carry_composer(tx, old, new, now)?;
            take_place(tx, old, new, now).map(Ok)
        })
        .map_err(|e| e.to_string())??;
    if !changed.is_empty() {
        rt.sh
            .events
            .emit(AppEvent::new("sidebar").with("chatIds", json!(changed)));
    }
    // Both records move (the successor inherits its place, the old one archives), so both rows
    // go out under fresh revisions; then what `chat_archive` does after its write.
    let rev = rt.sh.clock.next();
    for id in [old, new] {
        if let Ok(Some(rec)) = rt.db().snapshot(|tx| crate::store::get_chat(tx, id, rev)) {
            rt.sh.events.emit(
                ChatEvent::Chat {
                    chat: Box::new(rec),
                }
                .to_app_event(),
            );
        }
    }
    announce_item_links(rt, new);
    rt.archived(old);
    rt.publish_attention();
    Ok(())
}

/// The chat the person has open in the window, from the saved selection. Kept here so channels
/// that ask [`crate::finished::keeps_open`] agree on what "open" means.
pub fn open_window_chat(tx: &rusqlite::Transaction<'_>) -> Option<String> {
    helm_core::prefs::read(tx, "selection")?
        .get("chatId")?
        .as_str()
        .map(str::to_owned)
}

/// Whether only one automation has ever touched this chat: every submission in it carries that
/// automation's own origin (a missing meta row counts as typed, the way the chat actor treats
/// one), no consent request was decided there (`allowed`/`denied`/`used`, or a `decided_at` set —
/// an expired grant was decided once too), no worker card was answered inside it, and it is not
/// pinned with nothing sitting in its composer. `expected_title` names a fixed title the
/// automation gave the chat by hand (a rename away from it is the person's doing); without one, a
/// manual rename marks the chat as the person's. A failed read answers `Err` — a chat whose state
/// cannot be proved is treated as touched by every caller of this.
pub fn untouched_by(
    tx: &rusqlite::Transaction<'_>,
    chat: &str,
    origin: &str,
    expected_title: Option<&str>,
) -> rusqlite::Result<bool> {
    let shape: i64 = match expected_title {
        Some(title) => tx.query_row(
            "SELECT pinned = 0 AND title = ?2 AND trim(COALESCE(draft, '')) = ''
             FROM chats WHERE id = ?1",
            rusqlite::params![chat, title],
            |r| r.get(0),
        )?,
        None => tx.query_row(
            "SELECT pinned = 0 AND trim(COALESCE(draft, '')) = ''
                  AND NOT EXISTS(SELECT 1 FROM chat_titles WHERE chat_id = chats.id AND state = 'manual')
             FROM chats WHERE id = ?1",
            [chat],
            |r| r.get(0),
        )?,
    };
    if shape != 1 {
        return Ok(false);
    }
    // Every message must come from the automation itself. A submission with no meta row is
    // treated as typed, the same way the chat actor treats one.
    let foreign: i64 = tx.query_row(
        "SELECT COUNT(*) FROM submissions s
         LEFT JOIN submission_meta m ON m.submission_id = s.id
         WHERE s.chat_id = ?1 AND (m.origin IS NULL OR m.origin <> ?2)",
        rusqlite::params![chat, origin],
        |r| r.get(0),
    )?;
    if foreign != 0 {
        return Ok(false);
    }
    // An approval the person answered here makes the chat theirs — and stays theirs after a
    // granted permission runs out: upkeep moves an allowed request to `expired`, the same state
    // an unanswered one ends in, so what marks the person's hand is that they decided it, not
    // which of those endings the row carries. A profile whose consent table has not been created
    // yet simply has no rows, which is no reason to hold back.
    let has_table: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sqlite_master
         WHERE type = 'table' AND name = 'consent_requests'",
        [],
        |r| r.get(0),
    )?;
    if has_table != 0 {
        let answered: i64 = tx.query_row(
            "SELECT COUNT(*) FROM consent_requests
             WHERE chat_id = ?1 AND (state IN ('allowed', 'denied', 'used') OR decided_at IS NOT NULL)",
            [chat],
            |r| r.get(0),
        )?;
        if answered != 0 {
            return Ok(false);
        }
    }
    // Answering one of the worker's own cards — a tool permission, a plan approval, a
    // question — goes straight to the worker and leaves no message or consent row; the chats
    // side keeps one durable mark per chat for it. A missing table has no marks.
    let has_marks: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sqlite_master
         WHERE type = 'table' AND name = 'chat_card_answers'",
        [],
        |r| r.get(0),
    )?;
    if has_marks != 0 {
        let marked: i64 = tx.query_row(
            "SELECT COUNT(*) FROM chat_card_answers WHERE chat_id = ?1",
            [chat],
            |r| r.get(0),
        )?;
        if marked != 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether a fresh chat of one automation family may chain onto this open one, and this one be
/// archived with it: untouched by anyone but the automation (see [`untouched_by`], a failed read
/// counts as touched), and nothing that a roll over would lose is in flight — no running turn,
/// no undelivered message, no approval waiting on the person, no flag. What no query can see —
/// a background job or subagent still running in the chat's worker — is caught at the chain
/// itself, where [`chain_successor`] refuses and the caller keeps both chats plain. A chat only
/// because the person has its window open may chain: the window follows to the successor, exactly
/// as a roll over's does.
pub fn chain_ready(
    tx: &rusqlite::Transaction<'_>,
    chat: &str,
    origin: &str,
    expected_title: Option<&str>,
) -> bool {
    if !matches!(untouched_by(tx, chat, origin, expected_title), Ok(true)) {
        return false;
    }
    let open = open_window_chat(tx);
    match crate::finished::keeps_open(tx, chat, open.as_deref()) {
        Ok(None) => true,
        // An open window alone holds nothing a chain would lose.
        Ok(Some("the person has the chat open")) => true,
        _ => false,
    }
}

/// Chain one automation's fresh chat onto an earlier open chat of the same family: the successor
/// takes over through [`link_successor`] — both stack links, the succession row, the old chat's
/// archive, its place in the sidebar — with none of the hand-off a normal roll over asks its
/// agent for, because the fresh chat starts from its own first message. The same follow notice
/// goes out as a finished roll over sends: the window comes along only while it is still on the
/// old chat; otherwise the UI shows the successor's title as a notice with an Open button.
/// `origin` and `expected_title` name the automation family (as [`chain_ready`] takes them): the
/// link write re-runs readiness under them, so what the caller saw before the write cannot go
/// stale while it runs.
pub fn chain_successor(
    rt: &ChatRuntime,
    old: &str,
    new: &str,
    origin: &str,
    expected_title: Option<&str>,
) -> Result<(), String> {
    // The database cannot see what the chat's own worker still holds. A background job or a
    // running subagent would die with the worker an archive closes, so such a chat is nobody's
    // predecessor — `keeps_open` reads it as idle, this check covers what it cannot know.
    if rt.holds_live_work(old) {
        return Err("the chat still holds work its worker started".to_owned());
    }
    let title = rt
        .db()
        .snapshot(|tx| crate::store::get_chat(tx, new, 0))
        .ok()
        .flatten()
        .map(|c| c.title)
        .unwrap_or_default();
    // A caller that decided this chat was chainable did so from its own read; anything sent into
    // it since would be marked Not sent by the archive. Re-running readiness inside the link's
    // write, under the lock that writes the links, means the gap between look and link cannot
    // swallow a message that landed in it.
    let guard = |tx: &rusqlite::Transaction<'_>| chain_ready(tx, old, origin, expected_title);
    link_checked(rt, old, new, Some(&guard))?;
    rt.sh.events.emit(
        AppEvent::new("shell_open_chat")
            .with("chatId", new.to_owned())
            .with("ifViewing", old.to_owned())
            .with("title", title),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_roll_over_cascades_to_a_working_child_and_hands_both_over() {
        use crate::runtime_tests::{ack, echo, harness, reply};
        use crate::seams::{StopJudge, StopOffer, TurnEnd};
        /// Notes the chats whose turn ends it is offered.
        #[derive(Default)]
        struct Offers(Mutex<Vec<String>>);
        impl StopJudge for Offers {
            fn offer(&self, chat: &str, _: &TurnEnd) -> StopOffer {
                self.0.lock().unwrap().push(chat.to_owned());
                StopOffer::Pass
            }
            fn turn_line(&self, _: &str) -> Option<String> {
                None
            }
        }
        let mut h = harness();
        let offers = Arc::new(Offers::default());
        h.rt.set_stop_judge(offers.clone());
        let (parent, child) = (h.create().await, h.create().await);
        h.db.write(|tx| {
            tx.execute(
                "UPDATE chats SET parent_chat_id = ?1, title = 'Fix the parser' WHERE id = ?2",
                [&parent, &child],
            )
        })
        .unwrap();
        // The parent answers once, so it has a reply to hand over, and its worker stays idle.
        let (psid, _) = h.send(&parent, "build the thing", "default").await;
        let mut pw = h.worker().await;
        pw.ready().await;
        let p0 = pw.expect("prompt").await;
        ack(&pw, &p0).await;
        pw.emit(json!({"type": "agent_start"})).await;
        echo(&pw, &psid).await;
        reply(&h, &pw, "pmsg_1", "Started.").await;
        pw.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        h.until("parent idle", |h| h.status(&parent) == "idle")
            .await;
        // The child is mid-turn when the roll over is asked: a cascade target.
        let (csid, _) = h.send(&child, "fix the grammar", "default").await;
        let mut cw = h.worker().await;
        cw.ready().await;
        let c0 = cw.expect("prompt").await;
        ack(&cw, &c0).await;
        cw.emit(json!({"type": "agent_start"})).await;
        echo(&cw, &csid).await;
        let started = h
            .call("chat_roll_over", json!({"chatId": parent}))
            .await
            .unwrap();
        assert_eq!(started["started"], true);
        // The parent's own agent hears about it at the same moment as its child, so it can say
        // that the child's notice is real; its short answer is not taken for the hand-off.
        let heads_up = pw.expect("prompt").await;
        let heads_up_text = heads_up["text"].as_str().unwrap();
        assert!(
            heads_up_text.contains("about to be rolled over")
                && heads_up_text.contains("Fix the parser"),
            "{heads_up_text}"
        );
        ack(&pw, &heads_up).await;
        pw.emit(json!({"type": "agent_start"})).await;
        pw.emit(json!({"type": "message_end", "message": {"id": "pmsg_h", "role": "assistant", "content": [{"type": "text", "text": "Understood."}], "status": "complete"}}))
            .await;
        pw.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        h.until("the parent waits for its child", |h| {
            h.status(&parent) == "idle"
                && h.col("SELECT text FROM messages WHERE role = 'assistant'")
                    .contains(&"Understood.".to_owned())
        })
        .await;
        // The notice reaches the working child at once, mid-turn, as a steer.
        let notice = cw.expect("prompt").await;
        assert_eq!(notice["streamingBehavior"], "steer");
        let notice_sid = notice["submissionId"].as_str().unwrap().to_owned();
        assert_eq!(
            h.col(&format!(
                "SELECT kind FROM submission_meta WHERE submission_id = '{notice_sid}'"
            )),
            ["roll-over"],
            "the notice carries the roll-over kind, so the transcript folds it"
        );
        let doc = handoff_dir(&h.rt, &parent).join(format!("{child}.md"));
        let notice_text = notice["text"].as_str().unwrap().to_owned();
        assert!(
            notice_text.contains("roll-over document")
                && notice_text.contains("is about to be rolled over")
                && notice_text.contains("the parent chat knows about it")
                && notice_text.contains(&plain_path(&doc)),
            "{notice_text}"
        );
        assert_eq!(
            h.col(&format!(
                "SELECT count(*) FROM submissions WHERE chat_id = '{parent}'
                 AND text LIKE 'This chat is being rolled over%'"
            )),
            ["0"],
            "the parent is not asked until the child has settled"
        );
        // The child "writes" its document, answers, and goes quiet. (No `reply` after the
        // first turn: its flush check expects the one streaming row, and now the parent has
        // an assistant row too.)
        std::fs::create_dir_all(doc.parent().unwrap()).unwrap();
        std::fs::write(
            &doc,
            "# Hand-off\nTask: fix the grammar. State: half done on branch fix-grammar. \
             Next: cover the semicolon cases.\n",
        )
        .unwrap();
        ack(&cw, &notice).await;
        cw.emit(json!({"type": "submission_delivered", "submissionId": notice["submissionId"]}))
            .await;
        cw.emit(json!({"type": "message_end", "message": {"id": "cmsg_1", "role": "assistant", "content": [{"type": "text", "text": "Wrote the roll-over document."}], "status": "complete"}}))
            .await;
        cw.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        // Only now the parent is asked, with the subagents section and the packet folder taught.
        let ask = pw.expect("prompt").await;
        let ask_text = ask["text"].as_str().unwrap().to_owned();
        assert!(
            ask_text.contains("Running subagents")
                && ask_text.contains("packet")
                && ask_text.contains(&plain_path(&handoff_dir(&h.rt, &parent))),
            "{ask_text}"
        );
        ack(&pw, &ask).await;
        pw.emit(json!({"type": "agent_start"})).await;
        pw.emit(json!({"type": "message_end", "message": {"id": "pmsg_2", "role": "assistant", "content": [{"type": "text", "text": "Goal: finish it. Left to do: part two."}], "status": "complete"}}))
            .await;
        pw.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        // What a chat does after its parent told it to stop is settled: no judge sends it on.
        let offered = offers.0.lock().unwrap().join(" ");
        assert_eq!(offered, parent, "only the parent's first turn");
        assert!(settles_next(&child));
        // The successor's first message: hand-off plus the machine-written roster.
        let mut sw = h.worker().await;
        sw.ready().await;
        let first = sw.expect("prompt").await;
        let brief = first["text"].as_str().unwrap().to_owned();
        assert!(
            brief.contains("Left to do: part two.")
                && !brief.contains("Understood.")
                && !brief.contains("Sent by the user")
                && brief.contains("Running subagents (written by Helm)")
                && brief.contains("Fix the parser")
                && brief.contains(&plain_path(&doc))
                && brief.contains("idle, wrote a roll-over document")
                && brief.contains("one new subagent per document"),
            "{brief}"
        );
        h.until("old chat archived", |h| {
            h.col(&format!("SELECT archived FROM chats WHERE id = '{parent}'")) == ["1"]
        })
        .await;
        let succ = h.col(&format!(
            "SELECT chat_id FROM chat_succession WHERE predecessor_id = '{parent}'"
        ))[0]
            .clone();
        assert_eq!(
            h.col(&format!(
                "SELECT COALESCE(parent_chat_id = '{succ}', 0) FROM chats WHERE id = '{child}'"
            )),
            ["1"],
            "the child answers to the successor now"
        );
        h.until("the child is let go with the roll over", |_| {
            !settles_next(&child)
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_straggler_child_never_stops_the_roll_over_past_the_wait_cap() {
        use crate::runtime_tests::{ack, attach_ops_host, harness, reply};
        let mut h = harness();
        attach_ops_host(&h);
        let (parent, with_doc, no_doc) = (h.create().await, h.create().await, h.create().await);
        h.db.write(|tx| {
            tx.execute(
                "UPDATE chats SET parent_chat_id = ?1, title = 'Slow with doc' WHERE id = ?2",
                [&parent, &with_doc],
            )?;
            tx.execute(
                "UPDATE chats SET parent_chat_id = ?1, title = 'Slow, deaf' WHERE id = ?2",
                [&parent, &no_doc],
            )?;
            // Both children are stuck 'running' with a submission outstanding: they never
            // settle, so the wait cap, not their answer, is what lets the roll over proceed.
            tx.execute(
                "UPDATE chats SET status = 'running' WHERE id IN (?1, ?2)",
                [&with_doc, &no_doc],
            )?;
            tx.execute(
                "INSERT INTO submissions(id, chat_id, text, state, created_at)
                 VALUES ('strag-1', ?1, 'work', 'delivered', 1)",
                [&with_doc],
            )
        })
        .unwrap();
        let rec =
            h.db.snapshot(|tx| crate::store::get_chat(tx, &parent, 0))
                .unwrap()
                .unwrap();
        let targets = cascade_targets(&h.rt, &rec);
        assert_eq!(targets.len(), 2, "both running children cascade");
        let doc = handoff_dir(&h.rt, &parent).join(format!("{with_doc}.md"));
        std::fs::create_dir_all(doc.parent().unwrap()).unwrap();
        // The roll over runs with a 50 ms cap: no child settles, so it carries on anyway.
        let seam = h.rt.sh.host.get().unwrap();
        let (ctx, rt) = (
            seam.ctx.clone(),
            seam.ctx.services.need::<ChatRuntime>().unwrap(),
        );
        let rec2 = rec.clone();
        let flow = tokio::spawn(async move {
            roll_forward(
                &ctx,
                &rt,
                &rec2,
                targets,
                (None, None),
                Duration::from_millis(50),
                None,
            )
            .await
        });
        let mut pw = h.worker().await;
        pw.ready().await;
        let ask = pw.expect("prompt").await;
        // The document lands while the parent is still writing its hand-off: the roster is
        // read only after that wait, so this child counts as having written one.
        std::fs::write(
            &doc,
            "# Hand-off\nTask: keep going on branch slow-tail. Worktree ../helm-wt-slow. \
             State: two files left. Next: the tail cases, then the review.\n",
        )
        .unwrap();
        ack(&pw, &ask).await;
        pw.emit(json!({"type": "agent_start"})).await;
        reply(&h, &pw, "pmsg_1", "Goal: carry on.").await;
        pw.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        flow.await
            .unwrap()
            .expect("the roll over carried on past the stragglers");
        let mut sw = h.worker().await;
        sw.ready().await;
        let brief = sw.expect("prompt").await;
        let brief = brief["text"].as_str().unwrap().to_owned();
        assert!(
            brief.contains("Goal: carry on.")
                && brief.contains("Slow with doc")
                && brief.contains("still working, wrote a roll-over document at")
                && brief.contains(&plain_path(&doc))
                && brief.contains("Slow, deaf")
                && brief.contains("no roll-over document was written"),
            "{brief}"
        );
        assert_eq!(
            h.col(&format!("SELECT archived FROM chats WHERE id = '{parent}'")),
            ["1"],
            "the stragglers did not block the archive"
        );
    }

    #[test]
    fn the_hand_off_is_the_reply_to_the_request_and_not_a_later_answer() {
        const FULL: &str = "## Goal\nShip it.\n\n## Done\nPart one.\n\n**Left to do:** part two.\n\n## Key files and branches\nsrc/a.rs";
        const PLAIN: &str = "Ship it: part one is in, part two is left.";
        // (what came after the request, `>` marking a message to the chat; which is the hand-off)
        type Row<'a> = (&'a str, &'a [&'a str], Option<&'a str>);
        let rows: [Row; 9] = [
            ("the only reply", &[PLAIN], Some(PLAIN)),
            ("a word before it", &["Writing it now.", PLAIN], Some(PLAIN)),
            (
                "a later answer",
                &[FULL, "> limit?", "300,000."],
                Some(FULL),
            ),
            (
                "a later answer to one without headings",
                &[PLAIN, "> limit?", "It is 300,000 tokens, as set."],
                Some(PLAIN),
            ),
            (
                "a message before it was written",
                &["Writing a packet first.", "> hurry", "Yes.", FULL],
                Some(FULL),
            ),
            (
                "written again on request",
                &["Goal: x\nDone: y\nLeft to do: z", "> add the files", FULL],
                Some(FULL),
            ),
            (
                "a message before any reply",
                &["> hurry", PLAIN],
                Some(PLAIN),
            ),
            ("an empty reply", &["  ", "> hm"], None),
            ("nothing", &[], None),
        ];
        for (label, said, want) in rows {
            let said: Vec<(bool, String)> = said
                .iter()
                .map(|t| (!t.starts_with('>'), (*t).to_owned()))
                .collect();
            assert_eq!(choose_handoff(&said), want, "{label}");
        }
        assert_eq!(
            headings_in("Done, and the goal is met. Goalposts moved."),
            1
        );
    }

    /// A chat with a helper still working is asked for its hand-off once that one has wound up.
    /// The user writes while the hand-off is being written: the successor gets the hand-off, not
    /// the answer to that message, and the message itself. It is told what ended with the old chat.
    #[tokio::test(start_paused = true)]
    async fn a_message_sent_during_the_hand_off_reaches_the_successor() {
        use crate::runtime_tests::{ack, echo, harness, reply};
        let mut h = harness();
        let chat = h.create().await;
        let (sid, _) = h.send(&chat, "build the thing", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        ack(&w, &p).await;
        w.emit(json!({"type": "agent_start"})).await;
        echo(&w, &sid).await;
        reply(&h, &w, "msg_1", "Started.").await;
        w.emit(json!({"type": "subagent_start", "toolCallId": "sa_1", "agentType": "coder", "name": "The parser", "description": "The parser", "assignment": "Write it.", "startedAt": 1}))
            .await;
        w.emit(json!({"type": "background_tasks", "tasks": [{"id": "b1", "title": "Dev server", "command": "npm run dev", "kind": "shell", "startedAt": 1}]}))
            .await;
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        h.until("idle", |h| h.status(&chat) == "idle").await;
        h.call("chat_roll_over", json!({"chatId": chat}))
            .await
            .unwrap();
        let heads_up = w.expect("prompt").await;
        let text = heads_up["text"].as_str().unwrap();
        assert!(
            text.contains("1 helper is still working for you: \"The parser\""),
            "{text}"
        );
        ack(&w, &heads_up).await;
        w.emit(json!({"type": "agent_start"})).await;
        echo(&w, heads_up["submissionId"].as_str().unwrap()).await;
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        assert!(
            w.no_command_for(Duration::from_secs(60)).await.is_none(),
            "not asked while the helper works"
        );
        w.emit(json!({"type": "subagent_end", "toolCallId": "sa_1", "status": "completed", "report": "saved"}))
            .await;
        let ask = w.expect("prompt").await;
        ack(&w, &ask).await;
        w.emit(json!({"type": "agent_start"})).await;
        let says = |id: &str, text: &str| json!({"type": "message_end", "message": {"id": id, "role": "assistant", "content": [{"type": "text", "text": text}], "status": "complete"}});
        w.emit(says(
            "msg_2",
            "Goal: finish it.\nDone: part one.\nLeft to do: part two.",
        ))
        .await;
        h.until("the hand-off is written", |h| {
            h.col("SELECT count(*) FROM messages WHERE text LIKE 'Goal: finish it.%'") == ["1"]
        })
        .await;
        let (later, _) = h.send(&chat, "Also check\nthe phone app", "default").await;
        assert!(
            w.no_command_for(Duration::from_secs(5)).await.is_none(),
            "it waits for the new chat"
        );
        assert_eq!(h.state(&later), "saved");
        // The turn does not end: it writes a packet file, then calls one tool after another.
        // The packet is long enough that its stored arguments are cut before the path.
        let call = |id: &str, path: PathBuf| {
            let content = "x".repeat(if id == "packet" { 5000 } else { 1 });
            json!({"type": "tool_execution_start", "toolCallId": id, "toolName": "Write", "args": {"content": content, "file_path": path}})
        };
        let packet = handoff_dir(&h.rt, &chat).join("notes.md");
        for (id, path) in [
            ("packet", packet),
            ("stray_1", "a".into()),
            ("stray_2", "b".into()),
        ] {
            w.emit(call(id, path)).await;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        let successors =
            format!("SELECT count(*) FROM chat_succession WHERE predecessor_id = '{chat}'");
        assert_eq!(h.col(&successors), ["0"], "two calls are let through");
        w.emit(call("stray_3", "c".into())).await;
        let mut sw = h.worker().await;
        sw.ready().await;
        let first = sw.expect("prompt").await;
        let brief = first["text"].as_str().unwrap();
        assert!(
            brief.contains("Left to do: part two.")
                && brief.contains("- command: npm run dev")
                && !brief.contains("The parser")
                && !brief.contains("the phone app"),
            "{brief}"
        );
        ack(&sw, &first).await;
        sw.emit(json!({"type": "agent_start"})).await;
        echo(&sw, first["submissionId"].as_str().unwrap()).await;
        let then = sw.expect("prompt").await;
        assert_eq!(then["submissionId"], json!(later), "and is read there");
    }

    /// A chat that asked to roll itself over writes the hand-off in the turn that asked, and
    /// what arrives then is read by the old chat alone: the successor is given it, the user's
    /// words apart from another chat's.
    #[tokio::test(start_paused = true)]
    async fn what_arrives_while_a_chat_hands_itself_off_is_quoted_to_the_successor() {
        use crate::runtime_tests::{ack, echo, harness, reply};
        let mut h = harness();
        h.rt.attach_host(crate::hostcalls::HostSeam {
            ctx: h.api.ctx().clone(),
            tools: Arc::new(helm_hosttools::HostTools::new(Arc::new(
                helm_hosttools::HostToolRegistry::new(),
            ))),
            lines: Arc::new(helm_hosttools::WorkerLines::new()),
        });
        let chat = h.create().await;
        // The person's last message came from another PC, as the devices crate keeps it.
        h.db.write(|tx| {
            tx.execute_batch(&format!(
                "CREATE TABLE device_typed_on (chat_key TEXT PRIMARY KEY, name TEXT);
                 INSERT INTO device_typed_on VALUES ('{chat}', 'Laptop');"
            ))
        })
        .unwrap();
        let (sid, _) = h.send(&chat, "build the thing", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        ack(&w, &p).await;
        w.emit(json!({"type": "agent_start"})).await;
        echo(&w, &sid).await;
        tool_request(&h.rt, &chat, None, None);
        reply(&h, &w, "msg_1", "Goal: a.\nDone: b.\nLeft to do: c.").await;
        let other = uuid::Uuid::new_v4().to_string();
        crate::submit::host_send(
            &h.rt,
            crate::submit::HostSend {
                chat_id: &chat,
                submission_id: &other,
                text: "[Message from another chat] the build moved",
                origin: SubmissionOrigin::OtherChat,
                page: None,
                kind: Some(MessageKind::Steer),
                wait: None,
            },
        )
        .unwrap();
        let steer = w.expect("prompt").await;
        ack(&w, &steer).await;
        w.emit(json!({"type": "submission_delivered", "submissionId": other}))
            .await;
        h.until("it was read", |h| h.state(&other) == "delivered")
            .await;
        let (typed, _) = h.send(&chat, "and the phone app", "default").await;
        let steer = w.expect("prompt").await;
        ack(&w, &steer).await;
        w.emit(json!({"type": "submission_delivered", "submissionId": typed}))
            .await;
        h.until("it was read", |h| h.state(&typed) == "delivered")
            .await;
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        let mut sw = h.worker().await;
        sw.ready().await;
        let first = sw.expect("prompt").await;
        let brief = first["text"].as_str().unwrap();
        let at = |part: &str| {
            brief
                .find(part)
                .unwrap_or_else(|| panic!("{part}: {brief}"))
        };
        assert!(
            at("## Sent by the user") < at("> and the phone app")
                && at("> and the phone app") < at("## Also arrived")
                && at("## Also arrived") < at("> [Message from another chat] the build moved"),
            "{brief}"
        );
        assert!(
            brief.contains("The person is at Laptop, not this PC"),
            "{brief}"
        );
    }

    /// The successor has started when the last save of the roll over fails: it is taken back, so
    /// only the old chat carries on.
    #[tokio::test(start_paused = true)]
    async fn a_roll_over_whose_last_save_fails_leaves_only_the_old_chat() {
        use crate::runtime_tests::{ack, echo, harness, reply};
        let mut h = harness();
        let chat = h.create().await;
        let (sid, _) = h.send(&chat, "build the thing", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        ack(&w, &p).await;
        w.emit(json!({"type": "agent_start"})).await;
        echo(&w, &sid).await;
        reply(&h, &w, "msg_1", "Started.").await;
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        h.until("idle", |h| h.status(&chat) == "idle").await;
        h.db.write(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER full BEFORE UPDATE OF next_session_id ON chats
                 BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END",
            )
        })
        .unwrap();
        h.call("chat_roll_over", json!({"chatId": chat}))
            .await
            .unwrap();
        let ask = w.expect("prompt").await;
        ack(&w, &ask).await;
        w.emit(json!({"type": "agent_start"})).await;
        echo(&w, ask["submissionId"].as_str().unwrap()).await;
        w.emit(json!({"type": "message_end", "message": {"id": "msg_2", "role": "assistant", "content": [{"type": "text", "text": "Goal: a.\nDone: b.\nLeft to do: c."}], "status": "complete"}}))
            .await;
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        h.until("the roll over is over", |_| !in_flight(&chat))
            .await;
        assert_eq!(h.col("SELECT id FROM chats WHERE archived = 0"), [&*chat]);
        assert_eq!(h.col("SELECT count(*) FROM chat_succession"), ["0"]);
        assert_eq!(h.events("chat_roll_over_failed").len(), 1);
    }

    /// The old chat can still be busy when its successor starts, and is stopped then. What
    /// waited for the successor stays ready to move there. A message from a phone never waits: its
    /// answer goes back from the chat it was given to.
    #[tokio::test(start_paused = true)]
    async fn stopping_the_old_chat_keeps_what_waits_for_the_successor() {
        use crate::runtime_tests::{ack, echo, harness};
        let mut h = harness();
        let chat = h.create().await;
        let (sid, _) = h.send(&chat, "build the thing", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        ack(&w, &p).await;
        w.emit(json!({"type": "agent_start"})).await;
        echo(&w, &sid).await;
        let _slot = InFlight::take(&chat).unwrap();
        let (later, _) = h.send(&chat, "Also check the phone app", "default").await;
        assert!(w.no_command_for(Duration::from_secs(5)).await.is_none());
        let phone = uuid::Uuid::new_v4().to_string();
        crate::submit::host_send(
            &h.rt,
            crate::submit::HostSend {
                chat_id: &chat,
                submission_id: &phone,
                text: "from the phone",
                origin: SubmissionOrigin::Telegram,
                page: None,
                kind: None,
                wait: None,
            },
        )
        .unwrap();
        let steer = w.expect("prompt").await;
        assert_eq!(steer["submissionId"], json!(phone));
        ack(&w, &steer).await;
        echo(&w, &phone).await;
        let (stopped, ()) = tokio::join!(
            h.call("chat_stop_no_resend", json!({"chatId": chat})),
            async {
                let abort = w.expect("abort").await;
                let state = json!({"state": "stopping", "cancelledSubmissionIds": []});
                w.respond(&abort, state).await;
                w.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
                    .await;
            }
        );
        stopped.unwrap();
        assert_eq!(h.state(&later), "saved");
    }

    /// A hand-off that does not come is asked for again. With still none, the one the chat filed
    /// starts the successor; without a file the chat is told and keeps the work and what waited.
    #[tokio::test(start_paused = true)]
    async fn a_hand_off_that_does_not_come_is_asked_for_again_and_then_handed_back() {
        use crate::runtime_tests::{ack, echo, harness, reply};
        for filed in [true, false] {
            let mut h = harness();
            let chat = h.create().await;
            let (sid, _) = h.send(&chat, "build the thing", "default").await;
            let mut w = h.worker().await;
            w.ready().await;
            let p = w.expect("prompt").await;
            ack(&w, &p).await;
            w.emit(json!({"type": "agent_start"})).await;
            echo(&w, &sid).await;
            reply(&h, &w, "msg_1", "Started.").await;
            let settle = json!({"type": "agent_settled", "outcome": "complete"});
            w.emit(settle.clone()).await;
            h.until("idle", |h| h.status(&chat) == "idle").await;
            h.call("chat_roll_over", json!({"chatId": chat}))
                .await
                .unwrap();
            let ask = w.expect("prompt").await;
            ack(&w, &ask).await;
            w.emit(json!({"type": "agent_start"})).await;
            echo(&w, ask["submissionId"].as_str().unwrap()).await;
            let (later, _) = h.send(&chat, "one more thing", "default").await;
            // The turn ends without a word.
            w.emit(settle.clone()).await;
            let again = w.expect("prompt").await;
            assert!(
                again["text"].as_str().unwrap().contains("did not arrive"),
                "{again}"
            );
            ack(&w, &again).await;
            w.emit(json!({"type": "agent_start"})).await;
            echo(&w, again["submissionId"].as_str().unwrap()).await;
            if filed {
                let file = handoff_file(&h.rt, &chat, &chat);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, "Goal: a.\nDone: b.\nLeft to do: from the file.").unwrap();
            }
            w.emit(settle.clone()).await;
            let successors =
                format!("SELECT count(*) FROM chat_succession WHERE predecessor_id = '{chat}'");
            if filed {
                let mut sw = h.worker().await;
                sw.ready().await;
                let first = sw.expect("prompt").await;
                let brief = first["text"].as_str().unwrap();
                assert!(brief.contains("Left to do: from the file."), "{brief}");
                assert_eq!(h.col(&successors), ["1"]);
            } else {
                let next = w.expect("prompt").await;
                assert_eq!(next["submissionId"], json!(later), "what waited goes first");
                h.until("the chat is told", |h| {
                    h.col(&format!(
                        "SELECT count(*) FROM submissions WHERE chat_id = '{chat}'
                         AND text LIKE 'The roll over of this chat did not happen.%'"
                    )) == ["1"]
                })
                .await;
                assert_eq!(h.col(&successors), ["0"]);
                assert_eq!(h.events("chat_roll_over_failed").len(), 1);
                assert!(!in_flight(&chat));
            }
        }
    }

    /// Archiving the chat cancels its roll over at each point where nothing has moved yet, and
    /// changes nothing once the successor has its first message.
    #[tokio::test(start_paused = true)]
    async fn archiving_a_chat_cancels_its_roll_over_until_the_successor_has_started() {
        use crate::runtime_tests::{ack, attach_ops_host, echo, harness, reply};
        let mut h = harness();
        attach_ops_host(&h);
        let seam = h.rt.sh.host.get().unwrap();
        let (ctx, rt) = (
            seam.ctx.clone(),
            seam.ctx.services.need::<ChatRuntime>().unwrap(),
        );
        let record = |id: &str| {
            h.db.snapshot(|tx| crate::store::get_chat(tx, id, 0))
                .unwrap()
                .unwrap()
        };
        // While it waits for its children: a child that never settles, and a long cap.
        let (parent, child) = (h.create().await, h.create().await);
        h.db.write(|tx| {
            tx.execute(
                "UPDATE chats SET parent_chat_id = ?1, status = 'running' WHERE id = ?2",
                [&parent, &child],
            )
        })
        .unwrap();
        let rec = record(&parent);
        let targets = cascade_targets(&h.rt, &rec);
        assert_eq!(targets.len(), 1);
        let flow = {
            let (ctx, rt) = (ctx.clone(), rt.clone());
            tokio::spawn(async move {
                let cap = Duration::from_secs(600);
                roll_forward(&ctx, &rt, &rec, targets, (None, None), cap, None).await
            })
        };
        h.call("chat_archive", json!({"chatId": parent}))
            .await
            .unwrap();
        let halted = flow.await.unwrap();
        assert_eq!(halted, Err(Halt::Archived), "waiting for the children");
        ended(&ctx, &rt, &parent, halted);
        h.until("the archived chat says why", |h| {
            h.col(&format!(
                "SELECT count(*) FROM messages WHERE chat_id = '{parent}' AND text LIKE '%roll over was cancelled%'"
            )) == ["1"]
        })
        .await;
        assert!(
            h.events("chat_roll_over_failed").is_empty(),
            "an archive is no failure"
        );
        // While the successor is being made, and once its first message is out. The archive lands
        // at the exact moment through a trigger on the write that moment makes.
        for (label, trigger, cancelled) in [
            ("archived already", "", true),
            ("while the new chat is made", "AFTER INSERT ON chats", true),
            (
                "once the brief is out",
                "AFTER INSERT ON submissions",
                false,
            ),
        ] {
            let old = h.create().await;
            let rec = record(&old);
            let chats = h.col("SELECT count(*) FROM chats");
            let archive = format!("UPDATE chats SET archived = 1 WHERE id = '{old}'");
            h.db.write(|tx| {
                tx.execute_batch(&match trigger {
                    "" => format!("{archive};"),
                    on => format!("CREATE TRIGGER archive_now {on} BEGIN {archive}; END;"),
                })
            })
            .unwrap();
            let handoff = Handoff {
                text: "Goal: carry on.".into(),
                since: 0,
            };
            let done = carry_on(&ctx, &rt, &rec, &handoff, None, None, None).await;
            h.db.write(|tx| tx.execute_batch("DROP TRIGGER IF EXISTS archive_now"))
                .unwrap();
            let successors = h.col(&format!(
                "SELECT count(*) FROM chats c JOIN chat_succession s ON s.chat_id = c.id
                 WHERE s.predecessor_id = '{old}' AND c.archived = 0"
            ));
            if cancelled {
                assert_eq!(done, Err(Halt::Archived), "{label}");
                assert_eq!(successors, ["0"], "{label}");
                assert_eq!(h.col("SELECT count(*) FROM chats"), chats, "{label}");
            } else {
                assert_eq!(done, Ok(()), "{label}");
                assert_eq!(successors, ["1"], "{label}: the successor stays");
            }
        }
        // While the agent writes its hand-off: the text it had written so far starts nothing.
        // The brief that went out above has a worker of its own, which is not this chat's.
        let _started = h.worker().await;
        h.db.write(|tx| tx.execute("DELETE FROM messages WHERE role = 'assistant'", []))
            .unwrap();
        let chat = h.create().await;
        let (sid, _) = h.send(&chat, "build the thing", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        ack(&w, &p).await;
        w.emit(json!({"type": "agent_start"})).await;
        echo(&w, &sid).await;
        reply(&h, &w, "msg_1", "Started.").await;
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        h.until("idle", |h| h.status(&chat) == "idle").await;
        h.call("chat_roll_over", json!({"chatId": chat}))
            .await
            .unwrap();
        assert!(in_flight(&chat));
        let ask = w.expect("prompt").await;
        ack(&w, &ask).await;
        w.emit(json!({"type": "agent_start"})).await;
        w.emit(json!({"type": "message_end", "message": {"id": "msg_2", "role": "assistant", "content": [{"type": "text", "text": "Goal: a.\nDone: b.\nLeft to do: c."}], "status": "complete"}}))
            .await;
        h.call("chat_archive", json!({"chatId": chat}))
            .await
            .unwrap();
        h.until("the roll over is over", |_| !in_flight(&chat))
            .await;
        assert_eq!(
            h.col(&format!(
                "SELECT count(*) FROM chat_succession WHERE predecessor_id = '{chat}'"
            )),
            ["0"],
            "no successor for a chat archived while it wrote"
        );
        assert!(h.events("chat_roll_over_failed").is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_hand_off_request_taken_back_leaves_the_users_park_in_place() {
        use crate::submit::{host_send, HostSend};
        let h = crate::runtime_tests::harness();
        let chat = h.create().await;
        crate::queue::manual_hold(&h.db, &chat, "normal", helm_core::now_ms());
        host_send(
            &h.rt,
            HostSend {
                chat_id: &chat,
                submission_id: "ro-1",
                text: "write the hand-off",
                origin: SubmissionOrigin::Schedule,
                page: None,
                kind: None,
                wait: None,
            },
        )
        .unwrap();
        h.until("the request waits behind the park", |h| {
            h.state("ro-1") == "saved"
        })
        .await;
        withdraw_request(&h.rt, &chat, "ro-1");
        h.until("the request is given back", |h| h.state("ro-1") != "saved")
            .await;
        assert!(
            crate::queue::is_manual(&h.db, &chat),
            "the user's park is still in place"
        );
    }

    #[test]
    fn a_failed_roll_over_start_gives_the_chat_back_to_later_rolls() {
        // A roll over that fails on its way to the background flow must not keep the chat
        // "already running" until the app restarts: the guard drops the slot on the way out.
        let id = "in-flight-guard-test";
        IN_FLIGHT.lock().unwrap().remove(id);
        let guard = InFlight::take(id).expect("the slot is free");
        let child = "in-flight-guard-test-child";
        CASCADED.lock().unwrap().insert(child.into(), id.into());
        assert!(settles_next(id) && settles_next(child));
        assert!(
            InFlight::take(id).is_none(),
            "a second roll over is refused while the first holds the slot"
        );
        drop(guard);
        assert!(
            !IN_FLIGHT.lock().unwrap().contains_key(id),
            "dropping the guard releases the chat again"
        );
        assert!(!settles_next(child), "and the child it had told to stop");
        // Once the background flow has taken over, the flow clears the slot — not the guard.
        let mut guard = InFlight::take(id).expect("free once more");
        guard.disarm();
        drop(guard);
        assert!(
            IN_FLIGHT.lock().unwrap().contains_key(id),
            "the running flow still holds the chat"
        );
        IN_FLIGHT.lock().unwrap().remove(id);
    }

    #[test]
    fn a_cascaded_failure_names_the_children_it_had_stopped() {
        let kids = [
            CascadeChild {
                id: "kid-a".into(),
                title: "Fix the parser".into(),
                doc: PathBuf::from("a.md"),
            },
            CascadeChild {
                id: "kid-b".into(),
                title: "Slow, deaf".into(),
                doc: PathBuf::from("b.md"),
            },
        ];
        let m = failed_after_cascade(
            "The agent did not write a hand-off in time. Nothing was changed.",
            &kids,
        );
        assert!(
            m.starts_with("The agent did not write a hand-off in time.")
                && m.contains("Fix the parser, Slow, deaf")
                && !m.ends_with("Nothing was changed."),
            "{m}"
        );
    }

    #[test]
    fn the_successor_message_links_the_old_chat_and_the_cut_respects_characters() {
        // (title, what the message must contain): the title goes into a chat link, escaped so
        // it cannot break it, with the id kept in the plain text next to it.
        for (title, expect) in [
            ("Fix login", "[Fix login](helm://chats/abc) (chat id abc)"),
            (
                "Fix [a] \\ b",
                "[Fix \\[a\\] \\\\ b](helm://chats/abc) (chat id abc)",
            ),
            ("two\nlines", "[two lines](helm://chats/abc)"),
            ("code `a]`", "[code \\`a\\]\\`](helm://chats/abc)"),
        ] {
            let m = successor_message(title, "abc", "Goal: x");
            assert!(m.contains(expect) && m.ends_with("Goal: x"), "{m}");
        }
        let s = "é".repeat(10);
        let c = cut(&s, 5, "cut here");
        assert!(c.starts_with("éé") && c.contains("cut here"));
        assert_eq!(cut("short", 100, "cut here"), "short");
    }

    #[test]
    fn the_successor_takes_the_old_chats_place_children_mute_and_creator() {
        let (_d, db) = crate::schema::tests::temp_db();
        let mk = || {
            db.write(|tx| crate::store::create_chat(tx, "C:/w/proj", None, None, 1))
                .unwrap()
        };
        let (parent, old, new, kid, maker) = (mk(), mk(), mk(), mk(), mk());
        // Two more levels under the child, so the tree is five deep.
        let (grandkid, last) = (mk(), mk());
        db.write(|tx| {
            tx.execute(
                "UPDATE chats SET parent_chat_id = ?1, position = 3, pinned = 1 WHERE id = ?2",
                [&parent, &old],
            )?;
            tx.execute(
                "UPDATE chats SET parent_chat_id = ?1 WHERE id = ?2",
                [&old, &kid],
            )?;
            for (up, down) in [(&kid, &grandkid), (&grandkid, &last)] {
                tx.execute(
                    "UPDATE chats SET parent_chat_id = ?1 WHERE id = ?2",
                    [up, down],
                )?;
            }
            tx.execute(
                "UPDATE chats SET profile_id = 'p-sam' WHERE id = ?1",
                [&old],
            )?;
            tx.execute(
                "INSERT INTO chat_shares(chat_id, profile_id) VALUES (?1, 'p-ann')",
                [&old],
            )?;
            crate::mute::set_muted(tx, &old, true, 5)?;
            crate::mute::set_created_by(tx, &old, &maker)?;
            // What was half-done in the old chat's composer: a draft, a staged picture, a staged
            // reference, a picture already sent (which stays with the message it went with), and
            // the open-item state.
            tx.execute(
                "UPDATE chats SET draft = 'half a thought', draft_revision = 5,
                        sidebar_state = '{\"v\":1,\"expanded\":true,\"openCards\":[3]}' WHERE id = ?1",
                [&old],
            )?;
            for (id, sub) in [("img-staged", None), ("img-sent", Some("s1"))] {
                tx.execute(
                    "INSERT INTO chat_attachments(id, chat_id, name, mime, bytes, width, height, submission_id, created_at)
                     VALUES (?1, ?2, 'a.png', 'image/png', 1, 1, 1, ?3, 1)",
                    rusqlite::params![id, &old, sub],
                )?;
            }
            tx.execute(
                "INSERT INTO chat_attachment_refs(id, chat_id, kind, target, name, created_at)
                 VALUES ('ref-staged', ?1, 'file', 'C:/w/x.txt', 'x.txt', 1)",
                [&old],
            )?;
            // Switches and a board link, in the tables their own crates make.
            tx.execute_batch(&format!(
                "UPDATE chats SET fast_mode = 1, rollover_tokens = 0, end_check = 'npm test'
                     WHERE id = '{old}';
                 CREATE TABLE panel_context (chat_id TEXT PRIMARY KEY, enabled INTEGER);
                 INSERT INTO panel_context VALUES ('{old}', 1);
                 CREATE TABLE chat_verbosity (chat_id TEXT PRIMARY KEY, level TEXT, saved_at INTEGER);
                 CREATE TABLE chat_gather_modes (chat_id TEXT PRIMARY KEY, gather INTEGER,
                     set_by TEXT, reason TEXT, set_at INTEGER, told_off INTEGER);
                 CREATE TABLE es_chat (chat_id TEXT PRIMARY KEY, mode TEXT);
                 CREATE TABLE item_chat_links (item_id TEXT, chat_id TEXT, is_main INTEGER,
                     PRIMARY KEY (item_id, chat_id));
                 INSERT INTO chat_verbosity VALUES ('{old}', 'low', 1);
                 INSERT INTO chat_gather_modes VALUES ('{old}', 1, 'user', NULL, 1, 1);
                 INSERT INTO es_chat VALUES ('{old}', 'off');
                 INSERT INTO item_chat_links VALUES ('item-a', '{old}', 1), ('item-b', '{old}', 1),
                     ('item-b', '{new}', 0);
                 CREATE TABLE agent_waits (chat_id TEXT, state TEXT, delivered INTEGER);
                 INSERT INTO agent_waits VALUES ('{old}', 'open', 0), ('{old}', 'fired', 1);
                 CREATE TABLE review_comments (id TEXT, chat_id TEXT);
                 INSERT INTO review_comments VALUES ('r', '{old}');
                 INSERT INTO chat_flags VALUES ('{old}', 'Ship it?', 'Blocked', 'normal', 1);
                 INSERT INTO chat_limit_moves VALUES ('{old}', 'opus', 'high', 'local:a/b', 5);
                 INSERT INTO picture_counts(chat_id, count, updated_at) VALUES ('{old}', 4, 1);"
            ))?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
        let changed = db.write(|tx| take_place(tx, &old, &new, 9)).unwrap();
        let carried: (i64, String, i64, String) = db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT c.fast_mode, v.level, g.gather, e.mode
                     FROM chats c JOIN chat_verbosity v ON v.chat_id = c.id
                          JOIN chat_gather_modes g ON g.chat_id = c.id
                          JOIN es_chat e ON e.chat_id = c.id
                     WHERE c.id = ?1",
                    [&new],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            })
            .unwrap();
        assert_eq!(carried, (1, "low".to_owned(), 1, "off".to_owned()));
        let more: (i64, String, i64) = db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT c.rollover_tokens, c.end_check, p.enabled
                     FROM chats c JOIN panel_context p ON p.chat_id = c.id WHERE c.id = ?1",
                    [&new],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .unwrap();
        assert_eq!(more, (0, "npm test".to_owned(), 1));
        let links: (i64, i64) = db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT COUNT(*), SUM(chat_id = ?1 AND is_main = 1) FROM item_chat_links",
                    [&new],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!(
            links,
            (2, 2),
            "both items follow the work, as its main chat"
        );
        let owed: (i64, i64, i64, i64, i64) = db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT (SELECT COUNT(*) FROM agent_waits WHERE chat_id = ?1),
                            (SELECT COUNT(*) FROM review_comments WHERE chat_id = ?1),
                            (SELECT COUNT(*) FROM chat_flags WHERE chat_id = ?1),
                            (SELECT COUNT(*) FROM chat_limit_moves WHERE chat_id = ?1),
                            (SELECT count FROM picture_counts WHERE chat_id = ?1)",
                    [&new],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
            })
            .unwrap();
        assert_eq!(owed, (1, 1, 1, 1, 4), "a delivered wait stays as history");
        assert_eq!(changed, [new.clone(), old.clone(), kid.clone()]);
        let row = |id: &str| -> (Option<String>, Option<i64>, bool, bool, Option<String>) {
            db.snapshot(|tx| {
                tx.query_row(
                    "SELECT parent_chat_id, position, pinned, EXISTS(SELECT 1 FROM chat_mutes WHERE chat_id = chats.id), created_by_chat
                     FROM chats WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
            })
            .unwrap()
        };
        assert_eq!(row(&new), (Some(parent), Some(3), true, true, Some(maker)));
        let owner_and_shares: (String, String) = db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT profile_id, (SELECT group_concat(profile_id) FROM chat_shares
                                         WHERE chat_id = ?1) FROM chats WHERE id = ?1",
                    [&new],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!(owner_and_shares, ("p-sam".to_owned(), "p-ann".to_owned()));
        assert_eq!(
            row(&kid).0,
            Some(new.clone()),
            "the old chat's children move under the successor"
        );
        assert_eq!(
            (row(&grandkid).0, row(&last).0),
            (Some(kid.clone()), Some(grandkid.clone())),
            "and what is under them stays where it was"
        );
        // The composer goes with the work: the draft (under a revision newer than the old one's,
        // so the successor's composer takes it up), the staged attachments and the open cards.
        let composer = |id: &str| -> (String, i64, Option<String>, Vec<String>, i64) {
            db.snapshot(|tx| {
                let (draft, rev, state) = tx.query_row(
                    "SELECT draft, draft_revision, sidebar_state FROM chats WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                let mut st =
                    tx.prepare("SELECT id FROM chat_attachments WHERE chat_id = ?1 ORDER BY id")?;
                let held = st
                    .query_map([id], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                let refs = tx.query_row(
                    "SELECT count(*) FROM chat_attachment_refs WHERE chat_id = ?1",
                    [id],
                    |r| r.get(0),
                )?;
                Ok::<_, rusqlite::Error>((draft, rev, state, held, refs))
            })
            .unwrap()
        };
        // Taking the old chat's place does not move the composer: the old chat is still where
        // the user is until the archive write, which carries it over in the same transaction.
        let before = composer(&old);
        assert_eq!((before.0.as_str(), before.1), ("half a thought", 5));
        assert_eq!(composer(&new).0, "");
        db.write(|tx| end_roll_over(tx, &old, &new, &old, 9))
            .unwrap()
            .unwrap();
        let carried = composer(&new);
        assert_eq!(carried.0, "half a thought");
        assert!(carried.1 > 5, "newer than the old draft's revision");
        assert!(carried.2.as_deref().unwrap().contains("\"openCards\":[3]"));
        assert_eq!((carried.3, carried.4), (vec!["img-staged".to_owned()], 1));
        let left = composer(&old);
        assert_eq!(left.0, "", "the old chat lets the draft go");
        assert!(left.1 > 5);
        assert_eq!(
            (left.3, left.4),
            (vec!["img-sent".to_owned()], 0),
            "a picture already sent stays with its message"
        );
        // Words sent from the old chat after the hand over clear the copy the successor holds,
        // and only when they are that very text.
        let other = db
            .write(|tx| crate::submit::clear_carried_draft(tx, &old, "something else", 20))
            .unwrap();
        assert!(other.is_empty());
        assert_eq!(composer(&new).0, "half a thought");
        let same = db
            .write(|tx| crate::submit::clear_carried_draft(tx, &old, "half a thought\n", 20))
            .unwrap();
        assert_eq!(same, [new.as_str()]);
        let emptied = composer(&new);
        assert_eq!(emptied.0, "");
        assert!(emptied.1 > carried.1);
    }

    #[test]
    fn the_roll_over_end_links_both_sessions_and_archives_the_old_one_in_one_write() {
        let (_d, db) = crate::schema::tests::temp_db();
        let mk = || {
            db.write(|tx| crate::store::create_chat(tx, "C:/w/proj", None, None, 1))
                .unwrap()
        };
        let (old, new) = (mk(), mk());
        // What nobody read goes along, oldest first, except what Helm said about the old session.
        db.write(|tx| {
            for (at, (id, state, origin, kind)) in [
                ("read", "accepted", "other_chat", None),
                ("report", "saved", "other_chat", Some("completed")),
                ("typed", "saved", "typed", None),
                ("note", "saved", "app", None),
                ("wait", "saved", "app", Some("wait-finished")),
                ("due", "saved", "schedule", None),
                ("handed", "saved", "other_chat", None),
            ]
            .into_iter()
            .enumerate()
            {
                tx.execute(
                    "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES (?1, ?2, 't', ?3, ?4)",
                    rusqlite::params![id, old, state, at as i64],
                )?;
                tx.execute(
                    "INSERT INTO submission_meta(submission_id, origin, kind) VALUES (?1, ?2, ?3)",
                    rusqlite::params![id, origin, kind],
                )?;
            }
            // Handed over once, and back unread when that turn's worker went away.
            tx.execute(
                "UPDATE submission_meta SET run_id = 'gone' WHERE submission_id = 'handed'",
                [],
            )
        })
        .unwrap();
        // While the hand-off is written, what was said aloud still goes to the old chat; once
        // the successor is being briefed it waits like the rest, all but the roll over's own.
        let mut at = Flight {
            asked: true,
            ..Flight::default()
        };
        assert!(!waits(at, SubmissionOrigin::Voice, ""));
        at.moving = true;
        assert!(waits(at, SubmissionOrigin::Voice, ""));
        assert!(!waits(
            at,
            SubmissionOrigin::App,
            MessageKind::RollOver.as_str()
        ));
        let (archived, unread) = db
            .write(|tx| end_roll_over(tx, &old, &new, &old, 9))
            .unwrap()
            .unwrap();
        assert!(archived);
        assert_eq!(unread, ["report", "typed", "wait", "due", "handed"]);
        let of = |id: &str| -> Vec<String> {
            db.snapshot(|tx| {
                tx.prepare("SELECT id || ' ' || state FROM submissions WHERE chat_id = ?1 ORDER BY created_at")?
                    .query_map([id], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()
            })
            .unwrap()
        };
        assert_eq!(
            of(&new),
            [
                "report saved",
                "typed saved",
                "wait saved",
                "due saved",
                "handed saved"
            ]
        );
        assert_eq!(of(&old), ["read accepted", "note uncertain"]);
        let row = |id: &str| -> (Option<String>, Option<String>, Option<String>, i64) {
            db.snapshot(|tx| {
                tx.query_row(
                    "SELECT stack_id, prev_session_id, next_session_id, archived FROM chats WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            })
            .unwrap()
        };
        assert_eq!(
            row(&old),
            (Some(old.clone()), None, Some(new.clone()), 1),
            "the old session stays the stack's oldest and points at the successor"
        );
        assert_eq!(
            row(&new),
            (Some(old.clone()), Some(old.clone()), None, 0),
            "the successor carries the same stack id and points back"
        );
        assert_eq!(
            db.snapshot(|tx| {
                tx.query_row(
                    "SELECT predecessor_id FROM chat_succession WHERE chat_id = ?1",
                    [&new],
                    |r| r.get::<_, String>(0),
                )
            })
            .unwrap(),
            old,
            "the succession its other readers use went in with the same write"
        );
        // A refused archive moves no composer: carrying it would fail on the missing chat, and
        // the write would not answer at all.
        let refused = db
            .write(|tx| end_roll_over(tx, "gone", &new, "gone", 9))
            .unwrap();
        assert!(refused.is_err());
    }

    #[test]
    fn stack_of_lists_a_three_session_chain_oldest_first_and_names_the_latest() {
        let (_d, db) = crate::schema::tests::temp_db();
        db.write(|tx| {
            tx.execute_batch(
                "INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 0);
                 INSERT INTO chats(id, project_id, title, created_at, updated_at, archived) VALUES
                   ('a', 'p', 'Work', 1, 1, 0), ('b', 'p', 'Work', 2, 2, 0),
                   ('c', 'p', 'Work', 3, 3, 0), ('x', 'p', 'Alone', 4, 4, 0);
                 INSERT INTO chat_succession(chat_id, predecessor_id) VALUES ('b', 'a'), ('c', 'b');",
            )?;
            crate::schema::link_old_rolls(tx)?;
            tx.execute("UPDATE chats SET archived = 1 WHERE id IN ('a', 'b')", [])
        })
        .unwrap();
        // Asked from any session of the stack, the same answer comes back.
        for from in ["a", "b", "c"] {
            let stack = db.snapshot(|tx| stack_of(tx, from)).unwrap().unwrap();
            assert_eq!(stack.stack_id.as_deref(), Some("a"));
            assert_eq!(stack.latest_id, "c");
            assert_eq!(
                stack
                    .sessions
                    .iter()
                    .map(|s| format!("{}{}", s.id, if s.archived { "!" } else { "" }))
                    .collect::<Vec<_>>(),
                ["a!", "b!", "c"],
                "oldest first, archived sessions marked as such"
            );
        }
        // A chat no roll over touched answers with itself alone, and no stack id.
        let lone = db.snapshot(|tx| stack_of(tx, "x")).unwrap().unwrap();
        assert_eq!(lone.stack_id, None);
        assert_eq!(lone.latest_id, "x");
        assert_eq!(lone.sessions.len(), 1);
        assert_eq!(lone.sessions[0].title, "Alone");
        assert!(db.snapshot(|tx| stack_of(tx, "nope")).unwrap().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn chaining_an_automation_chat_links_both_rows_archives_the_old_and_merges_stacks() {
        let mut h = crate::runtime_tests::harness();
        // Shared clones, so the helpers below never keep `h` borrowed while it runs live actors.
        let (db, rt) = (h.db.clone(), h.rt.clone());
        let mk = |at: i64| {
            db.write(|tx| crate::store::create_chat(tx, "C:/w/proj", None, None, at))
                .unwrap()
        };
        let row = |id: &str| -> (Option<String>, Option<String>, Option<String>, i64) {
            db.snapshot(|tx| {
                tx.query_row(
                    "SELECT stack_id, prev_session_id, next_session_id, archived FROM chats WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            })
            .unwrap()
        };
        // One fresh chat chained onto one plain open chat: both rows linked, the old archived.
        let (old, new) = (mk(1), mk(2));
        chain_successor(&rt, &old, &new, "schedule", None).unwrap();
        assert_eq!(row(&old), (Some(old.clone()), None, Some(new.clone()), 1));
        assert_eq!(row(&new), (Some(old.clone()), Some(old), None, 0));

        // A pile of three chains oldest to newest into one stack whose id is the eldest's.
        let (a, b, c) = (mk(3), mk(4), mk(5));
        chain_successor(&rt, &a, &b, "schedule", None).unwrap();
        chain_successor(&rt, &b, &c, "schedule", None).unwrap();
        assert_eq!(row(&a), (Some(a.clone()), None, Some(b.clone()), 1));
        assert_eq!(
            row(&b),
            (Some(a.clone()), Some(a.clone()), Some(c.clone()), 1)
        );
        assert_eq!(row(&c), (Some(a), Some(b), None, 0));

        // A send that lands after the caller's readiness look but before the link must not be
        // marked "Not sent" under an archive: the link's own write re-runs the family check
        // under its lock. Here the message is already in place when the call comes — what the
        // race window looks like from the outside — and nothing moves. (Without the in-write
        // re-check this would archive, and the send below would come back Not sent.)
        let (gap_old, gap_new) = (mk(61), mk(62));
        db.write(|tx| {
            tx.execute(
                "INSERT INTO submissions(id, chat_id, text, state, created_at)
                 VALUES ('gap-1', ?1, 'I typed this in the gap', 'queued', 5)",
                [&gap_old],
            )?;
            tx.execute(
                "INSERT INTO submission_meta(submission_id, origin) VALUES ('gap-1', 'typed')",
                [],
            )
        })
        .unwrap();
        assert!(chain_successor(&rt, &gap_old, &gap_new, "schedule", None).is_err());
        let (arch, state): (i64, String) = db
            .snapshot(|tx| {
                Ok::<_, rusqlite::Error>((
                    tx.query_row(
                        "SELECT archived FROM chats WHERE id = ?1",
                        [&gap_old],
                        |r| r.get(0),
                    )?,
                    tx.query_row(
                        "SELECT state FROM submissions WHERE id = 'gap-1'",
                        [],
                        |r| r.get(0),
                    )?,
                ))
            })
            .unwrap();
        assert_eq!(
            (arch, state.as_str()),
            (0, "queued"),
            "the chat stays open and the send keeps its state"
        );
        assert_eq!(row(&gap_new), (None, None, None, 0));

        // A chat already archived is nobody's predecessor: nothing moves.
        let (gone, fresh) = (mk(6), mk(7));
        db.write(|tx| tx.execute("UPDATE chats SET archived = 1 WHERE id = ?1", [&gone]))
            .unwrap();
        assert!(chain_successor(&rt, &gone, &fresh, "schedule", None).is_err());
        assert_eq!(
            row(&fresh),
            (None, None, None, 0),
            "the fresh chat stays plain when the chain is refused"
        );

        // A chat whose worker still runs a background job is nobody's predecessor either, even
        // though every database read calls it idle: archiving would close the worker and kill
        // the job with it. The chain is refused and nothing moves.
        let busy = h.create().await;
        let (_bsid, _) = h.send(&busy, "keep watching the build", "default").await;
        let mut bw = h.worker().await;
        bw.ready().await;
        bw.expect("prompt").await;
        bw.emit(json!({
            "type": "background_tasks",
            "tasks": [{
                "id": "bg-1", "title": "a long build", "command": "npm run build",
                "kind": "shell", "startedAt": 1,
            }],
        }))
        .await;
        h.until("the live actor knows about the job", |h| {
            h.rt.live_thread(&busy)
                .is_some_and(|t| !t.background_tasks.is_empty())
        })
        .await;
        assert!(rt.holds_live_work(&busy), "a live job counts as held work");
        let plain = mk(8);
        assert!(
            chain_successor(&rt, &busy, &plain, "schedule", None).is_err(),
            "the busy chat is refused as a predecessor"
        );
        assert_eq!(
            row(&busy),
            (None, None, None, 0),
            "and stays open as it was"
        );
        assert_eq!(
            row(&plain),
            (None, None, None, 0),
            "with the fresh chat left plain"
        );
    }

    #[test]
    fn only_the_automations_own_words_keep_a_chat_chainable() {
        let (_d, db) = crate::schema::tests::temp_db();
        let k = db
            .write(|tx| crate::store::create_chat(tx, "C:/w/proj", None, None, 1))
            .unwrap();
        let seed = |sid: &str, origin: Option<&str>| {
            db.write(|tx| {
                tx.execute(
                    "INSERT INTO submissions(id, chat_id, text, state, created_at)
                     VALUES (?1, ?2, 'prompt', 'complete', 5)",
                    rusqlite::params![sid, &k],
                )?;
                if let Some(o) = origin {
                    tx.execute(
                        "INSERT INTO submission_meta(submission_id, origin) VALUES (?1, ?2)",
                        rusqlite::params![sid, o],
                    )?;
                }
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap();
        };
        seed("s1", Some("schedule"));
        let ready = || {
            db.snapshot(|tx| Ok::<_, rusqlite::Error>(chain_ready(tx, &k, "schedule", None)))
                .unwrap()
        };
        let edit = |sql: &str| {
            db.write(|tx| tx.execute_batch(sql)).unwrap();
        };
        // Table rows: (what the person or the run did, whether a fresh chat may chain onto it).
        type Row = (&'static str, &'static str, bool);
        let rows: [Row; 13] = [
            ("the run's own prompts only", "", true),
            // Touched by a person in any shape: never chained.
            (
                "one typed message makes it theirs",
                "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('t2', ?K, 'I typed this', 'complete', 6);
                 INSERT INTO submission_meta(submission_id, origin) VALUES ('t2', 'typed');",
                false,
            ),
            (
                "a message with no meta row counts as typed",
                "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('n1', ?K, 'who knows', 'complete', 6);",
                false,
            ),
            (
                "an approval they allowed once is theirs for good",
                "CREATE TABLE IF NOT EXISTS consent_requests(id TEXT, chat_id TEXT, state TEXT, decided_at INTEGER, expires_at INTEGER);
                 INSERT INTO consent_requests VALUES ('c1', ?K, 'allowed', 500, 9999999999999);",
                false,
            ),
            (
                "an expired grant was still a decision",
                "CREATE TABLE IF NOT EXISTS consent_requests(id TEXT, chat_id TEXT, state TEXT, decided_at INTEGER, expires_at INTEGER);
                 INSERT INTO consent_requests VALUES ('c2', ?K, 'expired', 500, 900);",
                false,
            ),
            (
                "an approval waiting to be answered holds the chat open",
                "CREATE TABLE IF NOT EXISTS consent_requests(id TEXT, chat_id TEXT, state TEXT, decided_at INTEGER, expires_at INTEGER);
                 INSERT INTO consent_requests VALUES ('c3', ?K, 'pending', NULL, 9999999999999);",
                false,
            ),
            (
                "answering the worker's card marks the chat",
                "INSERT INTO chat_card_answers(chat_id, answered_at) VALUES (?K, 600);",
                false,
            ),
            ("pinning it is theirs", "UPDATE chats SET pinned = 1 WHERE id = ?K;", false),
            (
                "words in its composer are theirs",
                "UPDATE chats SET draft = 'half a thought' WHERE id = ?K;",
                false,
            ),
            (
                "renaming it by hand is theirs",
                "INSERT INTO chat_titles(chat_id, state, attempts, updated_at) VALUES (?K, 'manual', 0, 1);",
                false,
            ),
            (
                "a generated title is nobody's rename",
                "INSERT INTO chat_titles(chat_id, state, attempts, updated_at) VALUES (?K, 'generated', 1, 1);",
                true,
            ),
            // Busy: a chain would lose it. A window alone never does — it follows along.
            (
                "a running turn blocks the chain",
                "UPDATE chats SET status = 'running' WHERE id = ?K;",
                false,
            ),
            (
                "an undelivered message blocks it too",
                "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('q1', ?K, 'queued', 'saved', 7);",
                false,
            ),
        ];
        for (label, sql, want) in rows {
            // Each row stands on its own: start from the same seeded state every time.
            db.write(|tx| {
                tx.execute("DELETE FROM submissions WHERE chat_id = ?1", [&k])?;
                tx.execute(
                    "UPDATE chats SET pinned = 0, draft = '', status = 'idle' WHERE id = ?1",
                    [&k],
                )?;
                tx.execute("DELETE FROM chat_titles WHERE chat_id = ?1", [&k])?;
                tx.execute("DELETE FROM chat_card_answers WHERE chat_id = ?1", [&k])?;
                tx.execute_batch("DROP TABLE IF EXISTS consent_requests")?;
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap();
            seed("s1", Some("schedule"));
            if !sql.is_empty() {
                edit(&sql.replace("?K", &format!("'{k}'")));
            }
            assert_eq!(ready(), want, "{label}");
        }
        // An open window is fine: the successor takes the window over. A flagged chat is not.
        db.write(|tx| {
            tx.execute("DELETE FROM submissions WHERE id = 'q1'", [])?;
            tx.execute_batch("DROP TABLE IF EXISTS consent_requests")?;
            helm_core::prefs::set_raw(tx, "selection", &json!({"chatId": k}))
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
        })
        .unwrap();
        assert!(ready(), "the window follows to the successor");
        edit(&format!(
            "INSERT INTO chat_flags VALUES ('{k}', 'q?', 'because', 'normal', 1);"
        ));
        assert!(
            !ready(),
            "a flag for the person holds the chat open against a chain"
        );
    }
}
