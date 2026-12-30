//! The voice chat: the phone's turns into it, and its answers back out.
//!
//! **In.** [`ChatVoice`] takes each turn the hub forwards and puts it into the voice chat
//! ([`crate::voice::active_chat`]), starting `Voice <name> <date>` (the profile's display name)
//! when there is none. It is stored
//! through the chats crate's host send with origin `voice`, so it never counts as consent and an
//! approval, plan or trust prompt is never answered by it. On a busy chat it is a steer, read at
//! the next tool boundary. Its submission id is fixed per turn id, so a turn delivered twice is
//! stored once, and it is acknowledged to the hub only once it is stored.
//!
//! **Out.** While a turn runs, a mirror task watches the chat and sends ONE working line up the
//! line, only when it changes and at most every [`STATUS_GAP_MS`]. The turn's answer goes up as
//! soon as its end-of-turn row is in the transcript, as a `voice_final`: cleaned and cut for the
//! ear in conversation mode ([`crate::speakable`]), as written in chat mode. An answer the line
//! will not take is kept and offered again, with the same reply id, until it goes up. A turn that
//! stops at an approval, plan or trust prompt says so once, in a sentence, and the answer follows
//! when the turn ends: those are only ever answered in Helm's window. A turn has exactly one
//! `voice_final`; when the waiting sentence was it, the later answer goes up as `voice_notify`
//! news about the voice chat.
//!
//! The mirror answers the latest turn: a turn that arrives while the chat is mid-turn is a steer,
//! and the answer that follows is the one for it.
//!
//! **Whose answer.** The mirror watches every turn of the voice chat, not only those the phone
//! started, and what started a turn decides where its answer goes ([`Route`]): a turn the phone
//! started answers as that turn's `voice_final`; a turn the chat was woken for (a declared wait
//! that fired, a note from the attention watch, a message from another chat) goes up as
//! `voice_notify` news, unless the chat answers exactly `[quiet]`; a turn nobody on the phone
//! started, such as one typed in Helm's window, goes nowhere. Things the chat queued with
//! `app_voice_show` go up just before the answer ([`Outbox`]).
//!
//! The event tap tells the sink whenever the voice chat becomes busy ([`ChatVoice::woken`]), so a
//! turn the chat was woken for is mirrored like any other. [`ChatVoice::deliver_note`] puts a
//! note from the attention watch into the chat.

use crate::agent_settings;
use crate::ai_sync;
use crate::client::{BoxFut, LineHandle, VoiceSink, VoiceTurn};
use crate::exec::AppExecutor;
use crate::notify::title_of;
use crate::sink::{
    chat_facts, first_context, last_exchanges, live_pointer, live_successor, max_row, plain_path,
    profile_name, run_mode_command, snapshot, spoken_mode_command, RealPort, RetryHold, Snap, Stop,
    STATUS_GAP_MS,
};
use crate::telegram::{cut_chars, ChatPort};
use crate::voice::{self, Mode, Reply, TagPolicy, WatchLevel, VOICE_ORIGIN};
use crate::voice_heard::HeardStore;
use crate::voice_show::{Attachment, Shown};
use crate::voice_watch::{Note, NOTE_PREFIX};
use helm_chats::submit::{host_send, HostSend};
use helm_chats::types::{ChatSource, ChatStatus, SubmissionOrigin};
use helm_chats::ChatRuntime;
use helm_core::db::Database;
use helm_hosttools::OpInvoker;
use helm_spanish::{PhoneKind, Spanish};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How often the mirror looks at the chat while it changes.
const POLL: Duration = Duration::from_millis(500);
/// The longest gap between two looks while nothing changes.
const MAX_POLL: Duration = Duration::from_secs(2);
/// The most voice chats mirrored at once: watching a new one leaves the older ones to finish
/// their answers, up to this many.
const MAX_MIRRORS: usize = 3;
/// How long the chat named by an expired tag is still mirrored for news, after the tag ran out.
const EXPIRED_GRACE_MS: i64 = 60 * 60 * 1000;
/// The turns remembered as having had their one `voice_final`.
const FINALS_KEPT: usize = 32;
/// A mirror carried on for a new message finishes quietly when nothing happens this long.
const RESUME_GRACE_MS: i64 = 5_000;
/// A turn that has not started by now gets an answer saying so instead of silence.
pub const START_WAIT_MS: i64 = 120_000;
/// How long a delivery retries a chat that is stopping or full before leaving it to the hub.
const BUSY_RETRY: Duration = Duration::from_secs(20);
/// The longest working line.
const MAX_STATUS_CHARS: usize = 300;
const STARTING: &str = "Helm is still starting; the message will be delivered when Helm is ready.";

/// The working line when nothing is known to be running.
pub const THINKING: &str = "Thinking";
/// The working line when the chat waits on something only Helm's window can answer.
pub const WAITING_STATUS: &str = "Waiting for you to approve something on the PC";
/// What is said of that, once.
pub const WAITING_ANSWER: &str = "I'm waiting for you to approve something on the PC.";
pub const NOT_STARTED: &str =
    "I've not started on that yet. It's saved, so you don't need to say it again. Helm on the PC \
     shows what's in the way.";
pub const NOTHING_TO_SAY: &str = "Done.";

/// Where the working line and the answers go: the line in the app, a recorder in tests.
/// `person` is the hub person whose phone this is (`""`: none named, the hub's own default).
pub trait VoiceUpstream: Send + Sync {
    fn status(&self, person: &str, turn: &str, text: &str);
    /// `false` when the reply was not sent (the line is down); the mirror then offers it again.
    fn reply(&self, person: &str, reply: &Reply) -> bool;
    /// One thing to show, sent just before the reply it belongs to. `false` when it was not sent.
    fn attachment(&self, _person: &str, _frame: &Value) -> bool {
        true
    }
    /// The person's AI choice was changed on this PC. `false` when it was not sent.
    fn ai_set(&self, _person: &str, _report: &ai_sync::Report) -> bool {
        false
    }
    /// The models and efforts the person may pick. `false` when it was not sent.
    fn ai_options(
        &self,
        _person: &str,
        _options: &[(String, String)],
        _efforts: &[String],
    ) -> bool {
        false
    }
}

impl VoiceUpstream for LineHandle {
    fn status(&self, person: &str, turn: &str, text: &str) {
        self.voice_status(person, turn, text)
    }
    fn reply(&self, person: &str, reply: &Reply) -> bool {
        self.voice_reply(person, reply)
    }
    fn attachment(&self, person: &str, frame: &Value) -> bool {
        self.voice_attachment(person, frame.clone())
    }
    fn ai_set(&self, person: &str, report: &ai_sync::Report) -> bool {
        self.voice_ai_set(person, report)
    }
    fn ai_options(&self, person: &str, options: &[(String, String)], efforts: &[String]) -> bool {
        self.voice_ai_options(person, options, efforts)
    }
}

/// Where the messages the phone shows are told to the Spanish layer, so it can make their Spanish
/// view. `person` is the hub person whose phone it is (`""`: none named).
pub trait PhoneNotes: Send + Sync {
    /// An answer, sent up as `id`, that the phone shows. `chat` and `row` name where it came from.
    fn reply(&self, person: &str, id: &str, chat: &str, row: Option<i64>, text: &str);
}

impl PhoneNotes for Spanish {
    fn reply(&self, person: &str, id: &str, chat: &str, row: Option<i64>, text: &str) {
        let person = Some(person).filter(|p| !p.is_empty());
        self.note_phone_message(person, id, PhoneKind::Reply, Some(chat), row, text);
    }
}

/// What the mirror is to answer with, and how: the latest turn, its mode, the conversation, and
/// what the phone's screen last said about itself.
#[derive(Clone, Debug, Default)]
pub struct Live {
    /// The phone's latest turn; the mirror's answers belong to it.
    pub turn: Option<String>,
    pub mode: Mode,
    pub conversation: String,
    /// The phone's screen is in front, and in which mode.
    pub presence_live: bool,
    pub presence_mode: Mode,
}

// ---- the mirror ------------------------------------------------------------------------

/// What an answer says.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// The agent's own words.
    Answer(String),
    /// The turn waits on something only Helm's window can answer.
    Waiting,
    /// No turn started for the message.
    NotStarted,
    /// The turn ended with nothing to say.
    Nothing,
}

/// An answer owed to the phone: its reply id is fixed, so a resend is the same reply.
#[derive(Clone, Debug, PartialEq)]
pub struct Owed {
    pub id: String,
    /// The transcript row it answers, when it is a turn's end.
    row: Option<i64>,
    pub what: What,
}

impl Owed {
    /// An answer that answers no transcript row in particular.
    pub fn unrowed(id: impl Into<String>, what: What) -> Self {
        Owed {
            id: id.into(),
            row: None,
            what,
        }
    }

    /// The text it is made into a reply from.
    pub fn text(&self) -> &str {
        match &self.what {
            What::Answer(t) => t,
            What::Waiting => WAITING_ANSWER,
            What::NotStarted => NOT_STARTED,
            What::Nothing => NOTHING_TO_SAY,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Up {
    Status(String),
    Final(Owed),
}

/// The working line: what is running now, in the few words the dock shows.
pub fn render_status(running: &[String]) -> String {
    if running.is_empty() {
        THINKING.to_owned()
    } else {
        cut_chars(&running.join(", "), MAX_STATUS_CHARS).0
    }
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
    /// The waiting prompts already spoken of.
    waited: HashSet<String>,
    /// The transcript row of the last answer that reached the phone.
    sent_through: i64,
    /// An answer not yet confirmed sent, offered again on every step until [`Self::ack`].
    pending: Option<Owed>,
    /// Whether an answer of this exchange has gone up, so a close says nothing twice.
    answered: bool,
    /// The pending answer is the exchange's close: once it is sent, the mirror is done.
    closing: bool,
    /// Carried on for a message that may already have been answered: if nothing happens, it
    /// finishes without a word instead of saying the turn never started.
    resumed: bool,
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
            waited: HashSet::new(),
            sent_through: 0,
            pending: None,
            answered: false,
            closing: false,
            resumed: false,
            retry: RetryHold::default(),
            done: false,
        }
    }

    /// A mirror carried on after another finished, for a message that came in as it did.
    pub fn resumed(baseline: i64, now: i64) -> Self {
        Mirror {
            resumed: true,
            ..Mirror::new(baseline, now)
        }
    }

    /// The transcript row after which the exchange being answered began: the baseline, or the
    /// last answer already sent when the mirror has carried on past one.
    pub fn route_base(&self) -> i64 {
        self.baseline.max(self.sent_through)
    }

    fn owe(&mut self, row: Option<i64>, what: What, closing: bool) -> Vec<Up> {
        let owed = Owed {
            id: uuid::Uuid::new_v4().to_string(),
            row,
            what,
        };
        self.pending = Some(owed.clone());
        self.closing = closing;
        vec![Up::Final(owed)]
    }

    /// Report whether the answer with this reply id reached the phone. One that did is never sent
    /// up twice; one that did not stays offered. When the exchange is closed out, the mirror
    /// finishes with the send that carried the last word.
    pub fn ack(&mut self, id: &str, ok: bool) {
        if !ok || self.pending.as_ref().is_none_or(|p| p.id != id) {
            return;
        }
        if let Some(p) = self.pending.take() {
            if let Some(row) = p.row {
                self.sent_through = self.sent_through.max(row);
            }
            if p.what != What::Waiting {
                self.answered = true;
            }
        }
        if self.closing {
            self.done = true;
        }
    }

    pub fn step(&mut self, s: &Snap, now: i64) -> Vec<Up> {
        if self.done {
            return vec![];
        }
        if let Some(p) = &self.pending {
            // An answer is owed to the phone: offer it again before anything new.
            return vec![Up::Final(p.clone())];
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
                    // sample: a steered-in message opens the next turn at the first boundary,
                    // so the chat may never show idle between the turns.
                    return self.owe(Some(*id), What::Answer(text.clone()), false);
                }
            }
            if let Some((id, _)) = s.question.as_ref().or(s.blocked.as_ref()) {
                if !self.waited.insert(id.clone()) {
                    return vec![];
                }
                self.last_status = None;
                self.last_at = Some(now);
                let mut out = vec![Up::Status(WAITING_STATUS.to_owned())];
                out.extend(self.owe(None, What::Waiting, false));
                return out;
            }
            // The turn's answer has gone up: the chat is only winding down, so no working line.
            if s.turn_done
                .as_ref()
                .is_some_and(|(id, _)| *id <= self.sent_through)
            {
                return vec![];
            }
            let st = render_status(&s.running);
            let due = self.last_at.is_none_or(|t| now - t >= STATUS_GAP_MS);
            if self.last_status.as_ref() != Some(&st) && due {
                self.last_status = Some(st.clone());
                self.last_at = Some(now);
                return vec![Up::Status(st)];
            }
            vec![]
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
                self.last_status = Some(st.to_owned());
                self.last_at = Some(now);
                return vec![Up::Status(st.to_owned())];
            }
            vec![]
        } else if self.started || s.final_text.is_some() || (begun && s.stopped.is_some()) {
            // Settled: seen idle twice in a row, so the last streamed row is flushed.
            self.idle_seen += 1;
            if self.idle_seen < 2 {
                return vec![];
            }
            let unsent = s
                .turn_done
                .as_ref()
                .is_some_and(|(id, _)| *id > self.sent_through);
            let due = match (&s.stopped, &s.turn_done, &s.final_text) {
                // A turn that stopped on an error says so in words, never with the error row or
                // a reply the error cut short.
                (Some(stop), _, _) if !unsent => Some((None, What::Answer(stop.last_word()))),
                // Its answer went up while the chat was still busy: the exchange just closes.
                (_, Some((id, _)), _) if *id <= self.sent_through => None,
                (_, Some((id, text)), _) => Some((Some(*id), What::Answer(text.clone()))),
                (_, None, Some(text)) => Some((None, What::Answer(text.clone()))),
                (_, None, None) if self.answered => None,
                (_, None, None) => Some((None, What::Nothing)),
            };
            match due {
                Some((row, what)) => self.owe(row, what, true),
                None => {
                    self.done = true;
                    vec![]
                }
            }
        } else if self.resumed {
            // The message was answered by the mirror before this one, or its turn is about to
            // start: give it a moment, then finish without a word.
            if now - self.began >= RESUME_GRACE_MS {
                self.done = true;
            }
            vec![]
        } else if now - self.began >= START_WAIT_MS {
            // A turn that never started: say so once and finish. The message itself is saved
            // in the chat, so this is the extra word, not the only path to the answer.
            self.owe(None, What::NotStarted, true)
        } else {
            vec![]
        }
    }
}

/// The reply for an answer owed, in the mode and conversation the phone is in.
pub fn reply_for(live: &Live, owed: &Owed, now: i64) -> Reply {
    Reply::from_text(
        owed.id.clone(),
        live.turn.clone(),
        live.mode,
        owed.text(),
        live.conversation.clone(),
        now,
    )
}

/// Unprompted news, in the mode the phone's screen is in. `conversation` is the voice chat's
/// current one when it is known, else the last the phone was told.
pub fn news_for(
    live: &Live,
    conversation: Option<&str>,
    owed: &Owed,
    about: Option<String>,
    now: i64,
) -> Reply {
    let mut r = Reply::from_text(
        owed.id.clone(),
        None,
        live.presence_mode,
        owed.text(),
        conversation
            .map(str::to_owned)
            .unwrap_or_else(|| live.conversation.clone()),
        now,
    );
    r.about = about;
    r
}

// ---- whose answer ----------------------------------------------------------------------

/// Who an exchange in the voice chat is for.
#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    /// The phone started it: its answer is that turn's reply.
    Phone,
    /// Nobody asked: a declared wait finished, the attention watch noted something, or another
    /// chat wrote to this one. What the chat says goes up as news, about that chat if one is named.
    News { about: Option<String> },
    /// Typed in Helm's window, or the app's own note: nothing goes up.
    Silent,
}

/// A user message of the exchange: how it entered the chat, and what it said.
#[derive(Clone, Debug, PartialEq)]
pub struct Starter {
    pub origin: SubmissionOrigin,
    pub text: String,
}

const WAIT_PREFIX: &str = "[Wait finished]";
const OTHER_CHAT_PREFIX: &str = "[Message from another chat: \"";

fn is_news(s: &Starter) -> bool {
    let t = s.text.trim_start();
    match s.origin {
        SubmissionOrigin::OtherChat => true,
        SubmissionOrigin::App => t.starts_with(WAIT_PREFIX) || t.starts_with(NOTE_PREFIX),
        _ => false,
    }
}

/// The title of the chat a piece of news is about, when it names one.
fn about_of(text: &str, title_of: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let text = text.trim_start();
    if let Some(rest) = text.strip_prefix(OTHER_CHAT_PREFIX) {
        // `[Message from another chat: "<title>" (<id>)]`: the title may hold quotes itself.
        let head = rest.lines().next().unwrap_or_default();
        return head
            .rsplit_once("\" (")
            .map(|(t, _)| t.to_owned())
            .filter(|t| !t.is_empty());
    }
    if let Some(rest) = text.strip_prefix(WAIT_PREFIX) {
        // `Wait <id> on chat <chat id>: ...`; waits on a file, process or pull request name none.
        let id = rest.split_once(" on chat ")?.1.split(':').next()?.trim();
        return title_of(id).filter(|t| !t.trim().is_empty());
    }
    if text.starts_with(NOTE_PREFIX) {
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with(NOTE_PREFIX))
            .collect();
        if let [only] = lines.as_slice() {
            // `[Attention] <title>: <reason>`; the note never leaves a ": " in a title.
            let body = only[NOTE_PREFIX.len()..].trim_start();
            return body.split_once(": ").map(|(t, _)| t.to_owned());
        }
    }
    None
}

/// Who the exchange is for, from the messages that began it. A message from the phone wins over
/// everything; otherwise the latest piece of news names what the answer is about. `fallback` is
/// for an exchange whose messages are not in the transcript yet.
pub fn route_of(
    starters: &[Starter],
    fallback: &Route,
    title_of: &dyn Fn(&str) -> Option<String>,
) -> Route {
    if starters.iter().any(|s| s.origin == SubmissionOrigin::Voice) {
        return Route::Phone;
    }
    match starters.iter().rev().find(|s| is_news(s)) {
        Some(s) => Route::News {
            about: about_of(&s.text, title_of),
        },
        None if starters.is_empty() => fallback.clone(),
        None => Route::Silent,
    }
}

/// The messages of the chat after transcript row `after`, with how each entered it (blocking).
pub fn starters(db: &Database, chat: &str, after: i64) -> Vec<Starter> {
    db.snapshot(|tx| {
        let mut st = tx.prepare(
            "SELECT COALESCE(sm.origin, 'app'), m.text FROM messages m
             JOIN submissions s ON m.source_key = 'u:' || s.id AND s.chat_id = m.chat_id
             LEFT JOIN submission_meta sm ON sm.submission_id = s.id
             WHERE m.chat_id = ?1 AND m.id > ?2 AND m.role = 'user' ORDER BY m.id",
        )?;
        let rows = st
            .query_map(rusqlite::params![chat, after], |r| {
                Ok(Starter {
                    origin: SubmissionOrigin::parse(&r.get::<_, String>(0)?),
                    text: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok::<_, rusqlite::Error>(rows)
    })
    .unwrap_or_default()
}

/// The last transcript row that ended a turn, or 0: a turn that starts after it begins an
/// exchange nobody on the phone is waiting on (blocking).
pub fn last_answer_row(db: &Database, chat: &str) -> i64 {
    db.snapshot(|tx| {
        tx.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM messages WHERE chat_id = ?1 AND role = 'assistant'
             AND active = 1 AND json_valid(details)
             AND json_extract(details, '$.stopReason') = 'end_turn'",
            [chat],
            |r| r.get(0),
        )
    })
    .unwrap_or(0)
}

/// What becomes of an answer owed.
#[derive(Clone, Debug, PartialEq)]
pub enum Delivery {
    /// As the reply to the phone's turn.
    Phone,
    /// As news.
    News(Option<String>),
    /// Not at all.
    Skip,
}

/// An answer that is only `[quiet]`, in any case and spacing: the chat's way of saying the news
/// was not worth telling.
pub fn is_quiet(text: &str) -> bool {
    text.split_whitespace()
        .collect::<String>()
        .eq_ignore_ascii_case("[quiet]")
}

/// Where an answer goes. News says nothing for a turn that gave nothing to say, and nothing for
/// `[quiet]`; a turn blocked on a prompt only Helm's window can answer is still worth telling.
pub fn decide(route: &Route, owed: &Owed) -> Delivery {
    match route {
        Route::Phone => Delivery::Phone,
        Route::Silent => Delivery::Skip,
        Route::News { about } => match &owed.what {
            What::Answer(t) if !is_quiet(t) => Delivery::News(about.clone()),
            What::Waiting => Delivery::News(about.clone()),
            _ => Delivery::Skip,
        },
    }
}

/// What the mirror sends with: the line, the things queued to be shown, and the claim on them.
pub struct Outbox {
    up: Arc<dyn VoiceUpstream>,
    /// The hub person whose phone the answers go to (`""`: none named).
    person: String,
    shown: Arc<Shown>,
    chat: String,
    /// The things taken from the queue for the answer being sent, by its reply id. They stay
    /// claimed until the answer is confirmed sent, so a resend carries the same ones.
    claimed: Option<(String, Vec<Attachment>)>,
    /// Where each answer is noted before it goes up, so the phone's report of how much of it was
    /// heard can be matched to it.
    heard: Option<HeardStore>,
    /// The phone's turns that have had their one `voice_final`, newest last. Shared by every
    /// mirror, so a later answer to the same turn goes up as news whichever mirror sends it.
    finals: Arc<Mutex<VecDeque<String>>>,
    /// The voice chat's title, for an answer that goes up as news about it.
    title: Option<String>,
    /// Told of each answer that went up with words in it, for the phone's Spanish view.
    notes: Option<Arc<dyn PhoneNotes>>,
}

impl Outbox {
    pub fn new(
        up: Arc<dyn VoiceUpstream>,
        person: String,
        shown: Arc<Shown>,
        chat: String,
    ) -> Self {
        Outbox {
            up,
            person,
            shown,
            chat,
            claimed: None,
            heard: None,
            finals: Arc::default(),
            title: None,
            notes: None,
        }
    }

    /// Tell `notes` of every answer that goes up with the agent's words in it.
    pub fn with_notes(mut self, notes: Arc<dyn PhoneNotes>) -> Self {
        self.notes = Some(notes);
        self
    }

    /// Share the record of turns that had their `voice_final` with other mirrors.
    pub fn with_finals(mut self, finals: Arc<Mutex<VecDeque<String>>>) -> Self {
        self.finals = finals;
        self
    }

    /// The voice chat's title as it is now.
    pub fn set_title(&mut self, title: Option<String>) {
        self.title = title;
    }

    fn had_final(&self, turn: &str) -> bool {
        self.finals
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|t| t == turn)
    }

    fn note_final(&self, turn: &str) {
        let mut f = self.finals.lock().unwrap_or_else(|p| p.into_inner());
        if !f.iter().any(|t| t == turn) {
            f.push_back(turn.to_owned());
            while f.len() > FINALS_KEPT {
                f.pop_front();
            }
        }
    }

    /// Note every spoken answer in `heard` as it goes up.
    pub fn with_heard(mut self, heard: HeardStore) -> Self {
        self.heard = Some(heard);
        self
    }

    /// The working line, for the phone's own turn only.
    pub fn status(&self, route: &Route, live: &Live, text: &str) {
        if *route == Route::Phone {
            if let Some(turn) = &live.turn {
                self.up.status(&self.person, turn, text);
            }
        }
    }

    /// Send one answer owed, with what was queued to be shown just before it. `true` when it is
    /// dealt with: sent, or deliberately not sent (the queue is then emptied). `false` leaves it
    /// owed, and the next try sends the same things again.
    ///
    /// A turn of the phone's gets one `voice_final`. A second answer for it (the turn said it was
    /// waiting on an approval, then finished) goes up as news about the voice chat instead.
    pub fn send(
        &mut self,
        route: &Route,
        live: &Live,
        conversation: Option<&str>,
        owed: &Owed,
        now: i64,
    ) -> bool {
        let final_for = match (decide(route, owed), &live.turn) {
            (Delivery::Phone, Some(turn)) if !self.had_final(turn) => Some(turn.clone()),
            _ => None,
        };
        let mut reply = match decide(route, owed) {
            Delivery::Skip => {
                self.shown.clear(&self.chat);
                self.claimed = None;
                return true;
            }
            Delivery::Phone if final_for.is_some() => reply_for(live, owed, now),
            Delivery::Phone => news_for(live, conversation, owed, self.title.clone(), now),
            Delivery::News(about) => news_for(live, conversation, owed, about, now),
        };
        if self.claimed.as_ref().is_none_or(|(id, _)| *id != owed.id) {
            self.claimed = Some((owed.id.clone(), self.shown.take(&self.chat)));
        }
        let things = self
            .claimed
            .as_ref()
            .map(|(_, t)| t.as_slice())
            .unwrap_or_default();
        for (i, a) in things.iter().enumerate() {
            if !self.up.attachment(&self.person, &a.frame(&owed.id, i + 1)) {
                return false;
            }
        }
        reply.attachments = things.len() as u8;
        if let Some(heard) = &self.heard {
            heard.sent(
                &reply.id,
                &reply.conversation,
                &reply.text,
                reply.sentences.len(),
                now,
            );
        }
        let sent = self.up.reply(&self.person, &reply);
        if sent {
            self.claimed = None;
            if let Some(turn) = &final_for {
                self.note_final(turn);
            }
            // Only the agent's own words get a Spanish view, not "Done." or a waiting sentence.
            if let (Some(notes), What::Answer(_)) = (&self.notes, &owed.what) {
                notes.reply(&self.person, &reply.id, &self.chat, owed.row, &reply.text);
            }
        }
        sent
    }
}

/// A request to watch a chat that is already being watched: the mirror carries on with it once
/// its own exchange ends, so a message that came in just as it finished is not left unwatched.
#[derive(Default)]
pub struct Next {
    /// The mirror has finished; a new request needs a new mirror.
    closed: bool,
    /// The baseline and fallback of the message to carry on for.
    again: Option<(i64, Route)>,
}

/// Watch a chat until the exchange it is in has ended. `fallback` says who an exchange is for
/// while its messages are not in the transcript yet.
#[allow(clippy::too_many_arguments)]
pub async fn mirror(
    rt: ChatRuntime,
    db: Arc<Database>,
    mut out: Outbox,
    baseline: i64,
    live: Arc<Mutex<Live>>,
    // Both lanes' tag files: the chat being mirrored belongs to one of them, and the mirror asks
    // each for the conversation to answer with.
    tag_paths: Vec<PathBuf>,
    mut fallback: Route,
    next: Arc<Mutex<Next>>,
) {
    let chat = out.chat.clone();
    let mut m = Mirror::new(baseline, helm_core::now_ms());
    loop {
        let mut wait = POLL;
        let mut last: Option<Snap> = None;
        while !m.done {
            tokio::time::sleep(wait).await;
            let (rt2, db2, chat2) = (rt.clone(), db.clone(), chat.clone());
            let (mark, base, fb) = (m.baseline, m.route_base(), fallback.clone());
            // Nothing is ever approved by voice: a prompt that is not a plain question blocks.
            let Ok((s, route, title)) = tokio::task::spawn_blocking(move || {
                let s = snapshot(&rt2, &db2, &chat2, mark, false);
                let began = starters(&db2, &chat2, base);
                let route = route_of(&began, &fb, &|id| title_of(&db2, id));
                (s, route, title_of(&db2, &chat2))
            })
            .await
            else {
                return;
            };
            out.set_title(title);
            // Look often while the chat moves, less often while it stands still.
            wait = if last.as_ref() == Some(&s) {
                (wait + POLL / 2).min(MAX_POLL)
            } else {
                POLL
            };
            for item in m.step(&s, helm_core::now_ms()) {
                let now = helm_core::now_ms();
                let state = live.lock().unwrap_or_else(|p| p.into_inner()).clone();
                match item {
                    Up::Status(t) => out.status(&route, &state, &t),
                    Up::Final(owed) => {
                        // The tag file and the heard notes are files: read and written off the
                        // async threads.
                        let (tag_paths2, chat2) = (tag_paths.clone(), chat.clone());
                        let (route2, id) = (route.clone(), owed.id.clone());
                        let Ok((back, sent)) = tokio::task::spawn_blocking(move || {
                            let conversation = tag_paths2
                                .iter()
                                .find_map(|p| voice::load_tag(p).filter(|t| t.chat_id == chat2))
                                .map(|t| t.conversation);
                            let sent =
                                out.send(&route2, &state, conversation.as_deref(), &owed, now);
                            (out, sent)
                        })
                        .await
                        else {
                            return;
                        };
                        out = back;
                        m.ack(&id, sent);
                        if sent {
                            wait = POLL;
                        }
                    }
                }
            }
            last = Some(s);
        }
        // Carry on for a message that arrived as this exchange ended, or finish.
        let again = {
            let mut n = next.lock().unwrap_or_else(|p| p.into_inner());
            let again = n.again.take();
            n.closed = again.is_none();
            again
        };
        let Some((b, fb)) = again else {
            return;
        };
        m = Mirror::resumed(b.max(m.route_base()), helm_core::now_ms());
        fallback = fb;
    }
}

// ---- in --------------------------------------------------------------------------------

/// Everything a delivery needs, cloned into the blocking pool. All of it is for one profile:
/// its voice files and folder, and the hub person its frames carry (`""` when the profile has
/// no person yet).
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
    /// The deep lane's tag file.
    pub tag_path: PathBuf,
    /// The quick lane's tag file: its own chat, limits and age.
    pub quick_tag_path: PathBuf,
    /// Where chats that arrive from the hub are shown (the one shared channel-board setting).
    pub board_id: Option<String>,
    /// This profile's policy file, re-read where a limit is asked for.
    pub policy_path: PathBuf,
    /// Where this profile's heard notes live.
    pub heard_path: PathBuf,
    /// The folder a new voice chat starts in.
    pub folder: String,
    pub file: voice::PolicyFile,
    pub policy: TagPolicy,
}

/// What a delivery did.
#[derive(Clone, Debug, PartialEq)]
pub enum Placed {
    /// Stored as a voice-origin submission. `ignored` says, for a chat this turn just opened,
    /// why the model or effort saved for voice chats was not used.
    Sent {
        chat: String,
        baseline: i64,
        conversation: String,
        ignored: Option<String>,
    },
    /// This turn was already stored (a resend) and its turn is over: nothing more to do.
    Already,
}

/// Put one turn into its chat (blocking). `notes` are bracketed lines for the agent that go in
/// front of the message (replies the user did not hear). `Err` leaves the turn unacknowledged at
/// the hub.
pub fn place(c: &Ctx, turn: &VoiceTurn, notes: &[String], now: i64) -> Result<Placed, String> {
    let sid = voice::submission_id(&turn.id);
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
            // The mirror reads what comes after its baseline, and the turn's own message is
            // part of it: one row before that message.
            let baseline = row.map_or_else(|| max_row(&c.db, &chat), |r| r - 1);
            let conversation = voice::load_tag(&c.tag_path)
                .filter(|t| t.chat_id == chat)
                .map(|t| t.conversation)
                .unwrap_or_default();
            Placed::Sent {
                chat,
                baseline,
                conversation,
                ignored: None,
            }
        } else {
            Placed::Already
        });
    }
    let lane = voice::Lane::parse(turn.urgency.as_deref());
    let tag_path = if lane == voice::Lane::Quick {
        &c.quick_tag_path
    } else {
        &c.tag_path
    };
    let (model, effort) = c.file.new_chat(lane);
    let saved_model = model;
    // A blank model follows the voice list when the user has one (the chat's `chat_create` picks
    // from the voice source), as Telegram and the speakers do; with no list the voice line keeps
    // its quick Claude model.
    let model = model.map(str::to_owned).or_else(|| {
        let listed =
            c.rt.local_models()
                .is_some_and(|l| !l.source_list(ChatSource::Voice).is_empty());
        (!listed).then(|| voice::FALLBACK_MODEL.to_owned())
    });
    let port = RealPort {
        db: &c.db,
        rt: &c.rt,
        ops: &*c.ops,
        handle: &c.handle,
        folder: &c.folder,
        label: "voice",
        source: ChatSource::Voice,
        new_chat_model: model,
        new_chat_effort: effort.map(str::to_owned),
        ignored: std::sync::Mutex::new(None),
        profile_id: Some(c.profile_id.clone()),
        board_id: c.board_id.clone(),
    };
    let who = profile_name(&c.db, &c.profile_id);
    let (mut tag, created) = voice::active_chat(tag_path, &port, &c.policy, who.as_deref(), now)?;
    let ignored = port
        .ignored
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    // An ongoing voice chat that opened from the voice list follows it: a new utterance re-picks,
    // and the chat moves when the pick names another usable model, from its next turn. A model the
    // person saved for this lane is theirs and is kept. A chat just created already opened on the
    // pick, and a roll-over below opens a fresh one on it. A picture in progress waits the move
    // out; the wait is logged.
    if !created && saved_model.is_none() {
        if let Some(waiting) = helm_chats::local::re_pick(&c.rt, &tag.chat_id, ChatSource::Voice) {
            log::info!("relay: {waiting}");
        }
    }
    // A chat that has grown past the lane's size rolls over when the next turn arrives, but only
    // once it is idle: a roll archives the old chat and stops what runs there, so rolling during
    // an answer in flight would drop that answer (and any ask on it) mid-turn. The utterance
    // then goes to the old chat, and the next quiet moment rolls. When it does roll, a fresh
    // chat in the same lane takes its place, with what was last said written into its first
    // message by Helm (no model turn), and the old one archived and linked as its earlier
    // session. The turn is then delivered to the new chat, not the old one — an agent hand-off
    // would occupy a small local model right when the next utterance lands.
    let mut rolled = {
        let size =
            c.db.snapshot(|tx| {
                Ok::<_, rusqlite::Error>(helm_chats::turn_usage::context_reported_at(
                    tx,
                    &tag.chat_id,
                ))
            })
            .ok()
            .flatten();
        voice::roll_due(
            size.map(|(n, _)| n),
            first_context(&c.db, &tag.chat_id),
            c.file.roll_at(lane),
        ) && c
            .db
            .snapshot(|tx| {
                // Only work in flight holds the roll: a running turn, an undelivered message or
                // an approval waiting on the person — a flag on the chat must not stop it
                // rolling forever. A failed read counts as "holds": no roll without proof the
                // chat is idle. What only the live worker knows — a background job or subagent
                // it started — holds it too: the roll archives the old chat, and closing its
                // worker would end that work with it (the same check every chain-away makes).
                Ok::<_, rusqlite::Error>(!helm_chats::finished::holds_turn(tx, &tag.chat_id)?)
            })
            .unwrap_or(false)
            && !c.rt.holds_live_work(&tag.chat_id)
    };
    let mut carry: Option<String> = None;
    if rolled {
        let old = tag.chat_id.clone();
        let title: Option<String> =
            c.db.snapshot(|tx| {
                use rusqlite::OptionalExtension as _;
                tx.query_row("SELECT title FROM chats WHERE id = ?1", [&old], |r| {
                    r.get(0)
                })
                .optional()
            })
            .ok()
            .flatten();
        let exchanges = last_exchanges(&c.db, &old);
        let quotes: Vec<(&str, &str)> = exchanges
            .iter()
            .map(|(who, said)| (*who, said.as_str()))
            .collect();
        let note = voice::carry_note(title.as_deref().unwrap_or("an earlier chat"), &quotes);
        match port.create(&voice::chat_title(who.as_deref(), now)) {
            Ok(new_id) => {
                if let Err(e) = helm_chats::rollover::link_successor(&c.rt, &old, &new_id) {
                    // The roll-over did not complete (the old chat refused to archive, say): the
                    // turn goes to the tagged chat as usual rather than being lost — and it is
                    // no longer a first message, so no pointer line rides along.
                    log::warn!("relay: a voice chat could not roll over early: {e}");
                    rolled = false;
                } else {
                    carry = Some(note);
                    tag.tokens_at_start = port.facts(&new_id).map(|f| f.tokens).unwrap_or(0);
                    tag.chat_id = new_id;
                    // A rolled-over chat is a new conversation, like any fresh voice chat.
                    tag.conversation = voice::new_conversation();
                    tag.started_at = now;
                    tag.last_turn_at = now;
                    let _ = voice::save_tag(tag_path, Some(&tag));
                }
            }
            Err(e) => {
                log::warn!("relay: the voice roll-over could not open a chat: {e}");
                rolled = false;
            }
        }
    }
    let baseline = max_row(&c.db, &tag.chat_id);
    let (said, _) = cut_chars(&turn.text, voice::MAX_TEXT_CHARS);
    // The first message of a lane's chat — fresh or rolled over — points at the other lane's live
    // chat, so "and the bedroom" still resolves when the phone switched lanes.
    let pointer = if created || rolled {
        let other = if lane == voice::Lane::Quick {
            &c.tag_path
        } else {
            &c.quick_tag_path
        };
        voice::current(other, &FactsOnly(&c.db), &c.policy, now)
            .and_then(|t| live_pointer(&c.db, &t.chat_id))
    } else {
        None
    };
    let mut text = voice::delivered_text(
        Mode::parse(&turn.mode),
        turn.continues.is_some(),
        turn.age_minutes,
        notes,
        pointer.as_deref(),
        &said,
    );
    if let Some(note) = carry.as_deref() {
        // The carried-over words go in front of the user's own.
        text = format!("{note}\n{text}");
    }
    // The chat opened without the model or effort saved for it: say so in the chat, where the
    // agent and the user can see it.
    if let Some(why) = &ignored {
        text.push_str(&format!("\n\n[Helm] {why}"));
    }
    let started = std::time::Instant::now();
    loop {
        let r = host_send(
            &c.rt,
            HostSend {
                chat_id: &tag.chat_id,
                submission_id: &sid,
                text: &text,
                origin: VOICE_ORIGIN,
                page: None,
                kind: None,
                wait: None,
            },
        );
        match r {
            Ok(_) => break,
            Err(e)
                if matches!(e.code.as_str(), "busy" | "capacity")
                    && started.elapsed() < BUSY_RETRY =>
            {
                std::thread::sleep(Duration::from_secs(1));
            }
            Err(e) => return Err(e.message),
        }
    }
    Ok(Placed::Sent {
        chat: tag.chat_id,
        baseline,
        conversation: tag.conversation,
        ignored,
    })
}

// ---- the sink --------------------------------------------------------------------------

/// The app's voice sink. The executor's wiring gives it the chat runtime and database; the op
/// dispatcher ([`ChatVoice::attach_ops`]) and the line ([`ChatVoice::attach_line`]) arrive at
/// start.
pub struct ChatVoice {
    exec: Arc<AppExecutor>,
    ops: OnceLock<Arc<dyn OpInvoker>>,
    up: OnceLock<Arc<dyn VoiceUpstream>>,
    profile_dir: PathBuf,
    serial: tokio::sync::Mutex<()>,
    /// What the phone last said about its screen, per profile id.
    live: Mutex<HashMap<String, Arc<Mutex<Live>>>>,
    /// The chats being mirrored, oldest first, at most [`MAX_MIRRORS`].
    watching: Mutex<Vec<Watched>>,
    /// The phone's turns that have had their one `voice_final`, per profile id.
    finals: Mutex<HashMap<String, Arc<Mutex<VecDeque<String>>>>>,
    /// What `app_voice_show` queued for the next answer.
    shown: Arc<Shown>,
    /// Each profile's voice chat id as its tag file last said, and when it was read; the event
    /// tap asks on every busy chat, so a file is read at most every [`TAG_RECHECK`].
    tagged: Mutex<HashMap<String, TagEntry>>,
    /// The Spanish layer, once it is attached: told of what the phone shows, and of what its
    /// reader does with it.
    spanish: OnceLock<Arc<Spanish>>,
}

/// One profile's voice chat id as its tag file last said, and when that was read.
type TagEntry = (Option<Instant>, Vec<String>);

/// How long the voice chat's id is trusted before the tag file is read again.
const TAG_RECHECK: Duration = Duration::from_secs(5);

/// One chat being mirrored.
struct Watched {
    chat: String,
    task: tokio::task::JoinHandle<()>,
    next: Arc<Mutex<Next>>,
}

/// What delivering a note to the voice chat came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Noted {
    Sent,
    /// There is no voice chat to tell (none yet, or it has expired).
    Skipped,
    Failed(String),
}

/// Put a note into the voice chat as a message from the app (blocking). `None` when no voice
/// chat holds the tag. A note is not a turn from the phone, so the idle time does not move.
pub fn place_note(
    c: &Ctx,
    submission_id: &str,
    text: &str,
    now: i64,
) -> Result<Option<(String, i64)>, String> {
    let Some(tag) = voice::current(&c.tag_path, &FactsOnly(&c.db), &c.policy, now) else {
        return Ok(None);
    };
    let baseline = max_row(&c.db, &tag.chat_id);
    host_send(
        &c.rt,
        HostSend {
            chat_id: &tag.chat_id,
            submission_id,
            text,
            origin: SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .map_err(|e| e.message)?;
    Ok(Some((tag.chat_id, baseline)))
}

impl ChatVoice {
    pub fn new(exec: Arc<AppExecutor>, profile_dir: PathBuf) -> Self {
        ChatVoice {
            exec,
            ops: OnceLock::new(),
            up: OnceLock::new(),
            profile_dir,
            serial: tokio::sync::Mutex::new(()),
            live: Mutex::new(HashMap::new()),
            watching: Mutex::new(Vec::new()),
            finals: Mutex::new(HashMap::new()),
            shown: Arc::default(),
            tagged: Mutex::new(HashMap::new()),
            spanish: OnceLock::new(),
        }
    }

    /// Hand the Spanish layer what the phone shows and what its reader does with it.
    pub fn attach_spanish(&self, spanish: Arc<Spanish>) {
        let _ = self.spanish.set(spanish);
    }

    /// The queue `app_voice_show` fills.
    pub fn shown(&self) -> Arc<Shown> {
        self.shown.clone()
    }

    fn live_for(&self, profile_id: &str) -> Arc<Mutex<Live>> {
        self.live
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(profile_id.to_owned())
            .or_default()
            .clone()
    }

    fn finals_for(&self, profile_id: &str) -> Arc<Mutex<VecDeque<String>>> {
        self.finals
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(profile_id.to_owned())
            .or_default()
            .clone()
    }

    fn remember_chat(&self, profile_id: &str, chat: &str) {
        let mut guard = self.tagged.lock().unwrap_or_else(|p| p.into_inner());
        let t = guard
            .entry(profile_id.to_owned())
            .or_insert((None, Vec::new()));
        // The other lane's cached chat stays; the fresh one joins (or replaces its lane's entry
        // when it is a roll-over of the same conversation).
        let (at, chats) = &mut *t;
        if at.is_some() && !chats.iter().any(|c| c == chat) {
            if chats.len() >= 2 {
                chats.remove(0);
            }
            chats.push(chat.to_owned());
        } else if at.is_none() || chats.is_empty() {
            *chats = vec![chat.to_owned()];
        }
        *at = Some(Instant::now());
    }

    /// Every chat the profile's tag files name, expired or not: news for any of them is still
    /// mirrored until the next turn from the phone starts another, or until an hour after its idle
    /// time or age limit ran out. Both lanes count.
    fn tagged_chats(&self, profile_id: &str, paths: &voice::Paths) -> Vec<String> {
        let mut t = self.tagged.lock().unwrap_or_else(|p| p.into_inner());
        let e = t.entry(profile_id.to_owned()).or_insert((None, Vec::new()));
        if e.0.is_none_or(|at| at.elapsed() > TAG_RECHECK) {
            let policy = voice::load_file(&paths.policy).check().unwrap_or_default();
            let now = helm_core::now_ms();
            let held = |tag: &PathBuf| {
                voice::load_tag(tag)
                    .filter(|g| {
                        let ran_out =
                            (g.last_turn_at + policy.idle_ms).min(g.started_at + policy.max_age_ms);
                        now < ran_out + EXPIRED_GRACE_MS
                    })
                    .map(|g| g.chat_id)
            };
            e.1 = [held(&paths.tag), held(&paths.tag_quick)]
                .into_iter()
                .flatten()
                .collect();
            // Restamp the refresh, or every busy event after the first expiry re-reads both
            // tag files and the policy.
            e.0 = Some(Instant::now());
        }
        e.1.clone()
    }

    /// Every profile's tagged voice chats, refreshed. A chat is a voice chat when any profile's
    /// tag names it.
    fn all_tagged(&self) -> Vec<(String, Vec<String>)> {
        let db = match self
            .exec
            .wiring()
            .and_then(|w| w.services.get::<Database>())
        {
            Some(db) => db,
            None => return vec![],
        };
        crate::people::migrate(&self.profile_dir, &db);
        let profiles = db
            .snapshot(|tx| helm_profiles::store::list(tx))
            .unwrap_or_default();
        profiles
            .into_iter()
            .map(|p| {
                let paths = crate::people::voice_paths(&self.profile_dir, &p.id);
                let chats = self.tagged_chats(&p.id, &paths);
                (p.id, chats)
            })
            .collect()
    }

    /// Whether `chat` is the voice chat of any profile, in either lane.
    pub fn is_voice_chat(&self, chat: &str) -> bool {
        self.all_tagged()
            .iter()
            .any(|(_, ts)| ts.iter().any(|t| t == chat))
    }

    /// The profile whose voice chat (either lane) `chat` is, when it is one.
    fn profile_of_voice_chat(&self, chat: &str) -> Option<String> {
        self.all_tagged()
            .into_iter()
            .find(|(_, ts)| ts.iter().any(|t| t == chat))
            .map(|(p, _)| p)
    }

    /// The home profile's paths — the one the attention watch writes to.
    fn home_paths(&self) -> Option<voice::Paths> {
        let db = self.exec.wiring()?.services.get::<Database>()?;
        let home = crate::people::profile_for(&db, None).ok()?;
        Some(crate::people::voice_paths(&self.profile_dir, &home.id))
    }

    /// What the attention watch wakes the chat for, as Settings last saved it (the home
    /// profile's switch).
    pub fn watch_level(&self) -> WatchLevel {
        self.home_paths()
            .map(|p| voice::load_file(&p.policy).watch)
            .unwrap_or_default()
    }

    /// The home profile's voice chat while its tag holds (not idle, old, full or gone), else
    /// `None`. The attention watch notes go there.
    pub async fn active_chat(&self, now: i64) -> Option<String> {
        let db = self.exec.wiring()?.services.get::<Database>()?;
        let paths = self.home_paths()?;
        let policy = voice::load_file(&paths.policy).check().unwrap_or_default();
        tokio::task::spawn_blocking(move || {
            voice::current(&paths.tag, &FactsOnly(&db), &policy, now).map(|t| t.chat_id)
        })
        .await
        .ok()
        .flatten()
    }

    /// The voice chat became busy. If no turn of it is being mirrored (it was woken: a wait
    /// finished, a note arrived, another chat wrote to it, or the user typed in Helm), mirror this
    /// one, so its answer goes where it belongs.
    pub async fn woken(&self, chat: &str) {
        let Some(pid) = self.profile_of_voice_chat(chat) else {
            return;
        };
        let watched = self
            .watching
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|w| w.chat == chat && !w.task.is_finished());
        if watched {
            return;
        }
        let Ok(c) = self.ctx_for_profile(&pid) else {
            return;
        };
        let (db, id) = (c.db.clone(), chat.to_owned());
        let Ok(baseline) = tokio::task::spawn_blocking(move || last_answer_row(&db, &id)).await
        else {
            return;
        };
        self.watch(&c, chat, baseline, Route::Silent);
    }

    /// Put a note from the attention watch into the voice chat, and mirror the turn it starts.
    pub async fn deliver_note(&self, note: &Note, now: i64) -> Noted {
        // Behind the phone's own deliveries, and never holding them up for long: a chat that is
        // busy or full fails the note, which the watch tries again after a while.
        let _turn = self.serial.lock().await;
        // The attention watch's notes go to the home profile's voice chat (one watcher, one
        // set of attention rows: telling every person's phone the same news would be noise).
        let c = match self.ctx(None) {
            Ok(c) => c,
            Err(e) => return Noted::Failed(e),
        };
        let (c2, text, sid) = (
            c.clone(),
            note.text.clone(),
            voice::note_submission_id(&note.key),
        );
        match tokio::task::spawn_blocking(move || place_note(&c2, &sid, &text, now)).await {
            Ok(Ok(Some((chat, baseline)))) => {
                self.remember_chat(&c.profile_id, &chat);
                self.watch(&c, &chat, baseline, Route::News { about: None });
                Noted::Sent
            }
            Ok(Ok(None)) => Noted::Skipped,
            Ok(Err(e)) => Noted::Failed(e),
            Err(_) => Noted::Failed("The delivery did not finish.".into()),
        }
    }

    pub fn attach_ops(&self, ops: Arc<dyn OpInvoker>) {
        let _ = self.ops.set(ops);
    }

    pub fn attach_line(&self, up: Arc<dyn VoiceUpstream>) {
        let _ = self.up.set(up);
    }

    /// The person's AI choice was changed on this PC (Settings, or a chat through the `voice`
    /// key) and is committed: when the model or effort is not what the hub last agreed to, it is
    /// sent up. A line that is down keeps nothing; the hub is offered the choice again when the
    /// next line comes up and it says it holds an older one.
    pub fn ai_changed(&self, profile_id: &str) {
        let (Some(w), Some(up)) = (self.exec.wiring(), self.up.get()) else {
            return;
        };
        let Some(db) = w.services.get::<Database>() else {
            return;
        };
        let profile = db
            .snapshot(|tx| helm_profiles::store::get(tx, profile_id))
            .ok()
            .flatten();
        let report = ai_sync::local_change(&self.profile_dir, profile_id, helm_core::now_ms());
        if let (Some(profile), Some(report)) = (profile, report) {
            report_ai(&self.profile_dir, &profile, up, &report);
        }
    }

    /// [`ChatVoice::ai_changed`] as the hook a settings change runs once it is committed. It holds
    /// the sink only weakly, so the registration never keeps it alive.
    pub fn ai_reporter(self: &Arc<Self>) -> ai_sync::VoiceChanged {
        let this = Arc::downgrade(self);
        Arc::new(move |profile_id: &str| {
            if let Some(voice) = this.upgrade() {
                voice.ai_changed(profile_id);
            }
        })
    }

    /// Tell the hub which models and efforts each of `people` may pick (`None`: the line's own
    /// person), as this PC's picker lists them.
    fn offer_ai_options(&self, people: Vec<Option<String>>) {
        let (Some(ops), Some(up)) = (self.ops.get().cloned(), self.up.get().cloned()) else {
            return;
        };
        tokio::spawn(async move {
            match ops
                .invoke("model_catalogue", json!({ "harness": "claude" }))
                .await
            {
                Ok(catalogue) => {
                    let (options, efforts) = ai_sync::options_from_catalogue(&catalogue);
                    for person in people {
                        up.ai_options(person.as_deref().unwrap_or(""), &options, &efforts);
                    }
                }
                Err(e) => log::warn!("relay: the model list could not be read: {}", e.message),
            }
        });
    }

    /// What the phone last said about its screen, and the turn being answered — the home
    /// profile's, for callers that speak for no profile in particular.
    pub fn live(&self) -> Live {
        match self.home_profile_id() {
            Some(pid) => self
                .live_for(&pid)
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
            None => Live::default(),
        }
    }

    fn home_profile_id(&self) -> Option<String> {
        let db = self.exec.wiring()?.services.get::<Database>()?;
        crate::people::profile_for(&db, None).ok().map(|p| p.id)
    }

    /// The delivery context for the profile that runs the channel of hub person `person`
    /// (`None`: an older hub's frame, the home profile).
    pub(crate) fn ctx(&self, person: Option<&str>) -> Result<Ctx, String> {
        let w = self.exec.wiring().ok_or(STARTING)?;
        let ops = self.ops.get().cloned().ok_or(STARTING)?;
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
        Ok(self.ctx_of(&rt, &db, &ops, profile))
    }

    /// The context of a named profile id, for the paths already known to be this PC's.
    pub(crate) fn ctx_for_profile(&self, profile_id: &str) -> Result<Ctx, String> {
        let w = self.exec.wiring().ok_or(STARTING)?;
        let ops = self.ops.get().cloned().ok_or(STARTING)?;
        let rt = w
            .services
            .get::<ChatRuntime>()
            .ok_or("Helm's chats are not available.")?;
        let db = w
            .services
            .get::<Database>()
            .ok_or("Helm's database is not available.")?;
        crate::people::migrate(&self.profile_dir, &db);
        let profile = db
            .snapshot(|tx| helm_profiles::store::get(tx, profile_id))
            .ok()
            .flatten()
            .ok_or("This PC has no such profile.")?;
        Ok(self.ctx_of(&rt, &db, &ops, profile))
    }

    fn ctx_of(
        &self,
        rt: &Arc<ChatRuntime>,
        db: &Arc<Database>,
        ops: &Arc<dyn OpInvoker>,
        profile: helm_profiles::store::Profile,
    ) -> Ctx {
        let paths = crate::people::voice_paths(&self.profile_dir, &profile.id);
        // Read once per delivery, so a change in Settings applies to the next message.
        let file = voice::load_file(&paths.policy);
        // Voice chats follow the board chosen for the speakers; read it for this profile.
        let board = crate::speaker::load_file(
            &crate::speaker::paths(&self.profile_dir, &profile.id).policy,
        )
        .board()
        .map(str::to_owned);
        Ctx {
            rt: (**rt).clone(),
            db: db.clone(),
            ops: ops.clone(),
            handle: tokio::runtime::Handle::current(),
            person: profile.hub_person_id.unwrap_or_default(),
            profile_id: profile.id,
            tag_path: paths.tag,
            quick_tag_path: paths.tag_quick,
            board_id: board,
            policy_path: paths.policy,
            heard_path: paths.heard,
            folder: plain_path(&paths.folder),
            policy: file.check().unwrap_or_default(),
            file,
        }
    }

    /// Watch `chat`. One already being watched carries on for this message once its own exchange
    /// ends. Mirrors of other chats keep going, so an answer they owe still goes up; past
    /// [`MAX_MIRRORS`] the oldest stops. `fallback` says who an exchange is for until its
    /// messages are in the transcript.
    fn watch(&self, c: &Ctx, chat: &str, baseline: i64, fallback: Route) {
        let Some(up) = self.up.get().cloned() else {
            return;
        };
        let mut w = self.watching.lock().unwrap_or_else(|p| p.into_inner());
        w.retain(|m| !m.task.is_finished());
        if let Some(m) = w.iter().find(|m| m.chat == chat) {
            let mut n = m.next.lock().unwrap_or_else(|p| p.into_inner());
            if !n.closed {
                n.again = Some((baseline, fallback));
                return;
            }
        }
        w.retain(|m| m.chat != chat);
        while w.len() >= MAX_MIRRORS {
            w.remove(0).task.abort();
        }
        let next = Arc::new(Mutex::new(Next::default()));
        let mut outbox = Outbox::new(up, c.person.clone(), self.shown.clone(), chat.to_owned())
            .with_heard(HeardStore::new(c.heard_path.clone()))
            .with_finals(self.finals_for(&c.profile_id));
        if let Some(spanish) = self.spanish.get() {
            outbox = outbox.with_notes(spanish.clone());
        }
        let task = c.handle.spawn(mirror(
            c.rt.clone(),
            c.db.clone(),
            outbox,
            baseline,
            self.live_for(&c.profile_id),
            vec![c.tag_path.clone(), c.quick_tag_path.clone()],
            fallback,
            next.clone(),
        ));
        w.push(Watched {
            chat: chat.to_owned(),
            task,
            next,
        });
    }
}

/// Send a choice up for `profile`'s person and note that the hub and this PC agree on it, when it
/// went. A profile the hub knows no person for sends nothing.
fn report_ai(
    dir: &std::path::Path,
    profile: &helm_profiles::store::Profile,
    up: &Arc<dyn VoiceUpstream>,
    report: &ai_sync::Report,
) {
    let Some(person) = ai_sync::reporting_person(profile) else {
        return;
    };
    if up.ai_set(person.as_deref().unwrap_or(""), report) {
        ai_sync::mark_reported(dir, &profile.id, report);
    }
}

impl VoiceSink for ChatVoice {
    fn deliver<'a>(&'a self, turn: VoiceTurn) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            // One at a time: two turns with no tag must not start two chats.
            let _turn = self.serial.lock().await;
            let c = self.ctx(turn.person.as_deref())?;
            // A working-mode command is answered by Helm itself: it opens no chat.
            if let Some(cmd) = spoken_mode_command(&turn.text) {
                let words = run_mode_command(c.ops.as_ref(), cmd).await;
                let now = helm_core::now_ms();
                let conversation = voice::current(&c.tag_path, &FactsOnly(&c.db), &c.policy, now)
                    .map(|t| t.conversation)
                    .unwrap_or_else(voice::new_conversation);
                let reply = Reply::from_text(
                    voice::submission_id(&turn.id),
                    Some(turn.id.clone()),
                    Mode::parse(&turn.mode),
                    &words,
                    conversation,
                    now,
                );
                // Not sent: the hub keeps the turn and offers it again.
                return match self.up.get() {
                    Some(up) if up.reply(&c.person, &reply) => Ok(()),
                    _ => Err("The line is down.".to_owned()),
                };
            }
            let c2 = c.clone();
            let t2 = turn.clone();
            let heard = HeardStore::new(c.heard_path.clone());
            let placed = tokio::task::spawn_blocking(move || {
                let now = helm_core::now_ms();
                // What the phone did not play of the answers so far rides along with this
                // message, once. A message that opens a new conversation carries nothing.
                let conversation =
                    voice::current(&c2.tag_path, &FactsOnly(&c2.db), &c2.policy, now)
                        .map(|t| t.conversation);
                let notes = heard.pending(conversation.as_deref(), now);
                let placed = place(&c2, &t2, &notes.lines, now)?;
                if matches!(placed, Placed::Sent { .. }) {
                    heard.clear(&notes.ids, now);
                }
                Ok::<_, String>(placed)
            })
            .await
            .map_err(|_| "The delivery did not finish.".to_owned())??;
            let Placed::Sent {
                chat,
                baseline,
                conversation,
                ignored,
            } = placed
            else {
                return Ok(());
            };
            // What the reader wrote is shown on the phone too, so the Spanish view gets it.
            if let Some(spanish) = self.spanish.get().cloned() {
                let (person, id, chat, text) = (
                    c.person.clone(),
                    turn.id.clone(),
                    chat.clone(),
                    turn.text.clone(),
                );
                tokio::task::spawn_blocking(move || {
                    let person = Some(person.as_str()).filter(|p| !p.is_empty());
                    spanish.note_phone_message(
                        person,
                        &id,
                        PhoneKind::Own,
                        Some(&chat),
                        None,
                        &text,
                    );
                });
            }
            let live = {
                let cell = self.live_for(&c.profile_id);
                let mut l = cell.lock().unwrap_or_else(|p| p.into_inner());
                l.turn = Some(turn.id);
                l.mode = Mode::parse(&turn.mode);
                l.conversation = conversation;
                l.clone()
            };
            // The phone is told too, as news: the first answer of a chat that opened without its
            // saved model would otherwise come from a model nobody chose.
            if let (Some(why), Some(up)) = (ignored, self.up.get()) {
                let note = Owed::unrowed(uuid::Uuid::new_v4().to_string(), What::Answer(why));
                up.reply(
                    &c.person,
                    &news_for(&live, None, &note, None, helm_core::now_ms()),
                );
            }
            self.remember_chat(&c.profile_id, &chat);
            self.watch(&c, &chat, baseline, Route::Phone);
            Ok(())
        })
    }

    fn stop<'a>(&'a self, person: Option<String>, turn: String) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let Ok(c) = self.ctx(person.as_deref()) else {
                return;
            };
            // Only the turn being answered: an older one has nothing running to stop.
            let answering = self
                .live_for(&c.profile_id)
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .turn
                .clone();
            if answering.as_deref() != Some(turn.as_str()) {
                return;
            }
            let Some(tag) = voice::load_tag(&c.tag_path) else {
                return;
            };
            if let Err(e) = c
                .ops
                .invoke("chat_stop", json!({ "chatId": tag.chat_id }))
                .await
            {
                log::warn!("relay: stopping a voice turn failed: {}", e.message);
            }
        })
    }

    fn heard<'a>(&'a self, person: Option<String>, reports: Vec<Value>) -> BoxFut<'a, ()> {
        Box::pin(async move {
            // Kept for the next message; the chat is never woken for a report.
            let Ok(c) = self.ctx(person.as_deref()) else {
                return;
            };
            let store = HeardStore::new(c.heard_path);
            let _ =
                tokio::task::spawn_blocking(move || store.report(&reports, helm_core::now_ms()))
                    .await;
        })
    }

    fn presence(&self, person: Option<String>, live: bool, mode: &str) {
        let pid = match self.ctx(person.as_deref()) {
            Ok(c) => c.profile_id,
            Err(_) => return,
        };
        let cell = self.live_for(&pid);
        let mut l = cell.lock().unwrap_or_else(|p| p.into_inner());
        l.presence_live = live;
        l.presence_mode = Mode::parse(mode);
    }

    fn fresh<'a>(&'a self, person: Option<String>) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let Ok(c) = self.ctx(person.as_deref()) else {
                return;
            };
            // "Start fresh" clears both lanes: the next turn of either opens a new chat.
            let mut cleared = voice::save_tag(&c.tag_path, None).is_ok();
            cleared &= voice::save_tag(&c.quick_tag_path, None).is_ok();
            if !cleared {
                log::warn!("relay: a voice chat tag could not be removed");
            }
            *self
                .tagged
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .entry(c.profile_id)
                .or_insert((None, Vec::new())) = (None, Vec::new());
        })
    }

    fn es_events<'a>(&'a self, person: Option<String>, events: Vec<Value>) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let Some(spanish) = self.spanish.get().cloned() else {
                return;
            };
            let _ = tokio::task::spawn_blocking(move || {
                spanish.phone_events(person.as_deref(), &events)
            })
            .await;
        })
    }

    fn es_translate<'a>(
        &'a self,
        person: Option<String>,
        request: String,
        text: String,
        to: String,
    ) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let Some(spanish) = self.spanish.get().cloned() else {
                return;
            };
            let _ = tokio::task::spawn_blocking(move || {
                spanish.phone_span(person.as_deref(), &request, &text, &to)
            })
            .await;
        })
    }

    fn ai_choice<'a>(
        &'a self,
        person: Option<String>,
        choice: ai_sync::HubChoice,
    ) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let Some(w) = self.exec.wiring() else {
                return;
            };
            let Some(db) = w.services.get::<Database>() else {
                return;
            };
            let (dir, up, events) = (
                self.profile_dir.clone(),
                self.up.get().cloned(),
                w.events.clone(),
            );
            let done = tokio::task::spawn_blocking(move || {
                crate::people::migrate(&dir, &db);
                let profile = crate::people::profile_for(&db, person.as_deref())?;
                let now = helm_core::now_ms();
                match ai_sync::on_hub_value(&dir, &profile.id, &choice, now)? {
                    ai_sync::Outcome::Adopted => Ok(true),
                    ai_sync::Outcome::Unchanged => Ok(false),
                    ai_sync::Outcome::Report(report) => {
                        if let Some(up) = &up {
                            report_ai(&dir, &profile, up, &report);
                        }
                        Ok(false)
                    }
                }
            })
            .await;
            match done {
                // Settings shows the new choice without being asked.
                Ok(Ok(true)) => {
                    events.emit(helm_ipc::AppEvent::new(agent_settings::VOICE_EVENT));
                    events.emit(helm_ipc::AppEvent::new(agent_settings::EVENT));
                }
                Ok(Ok(false)) => {}
                Ok(Err::<bool, String>(e)) => {
                    log::warn!("relay: the hub's AI choice was not taken: {e}")
                }
                Err(_) => log::warn!("relay: the hub's AI choice was not taken"),
            }
        })
    }

    /// The people this PC speaks for are told whether to show Spanish, and anything the phone
    /// missed while no line was up is sent again. The hub is also told which models each may pick.
    fn line_up(&self) {
        let Some(db) = self
            .exec
            .wiring()
            .and_then(|w| w.services.get::<Database>())
        else {
            return;
        };
        let linked = db
            .snapshot(|tx| helm_profiles::store::linked_claims(tx))
            .unwrap_or_default();
        // A home profile that is not linked to a hub person is the line's own person.
        let home_linked = linked.iter().any(|(_, _, home)| *home);
        let mut people: Vec<Option<String>> = linked.into_iter().map(|(_, p, _)| Some(p)).collect();
        if !home_linked {
            people.push(None);
        }
        self.offer_ai_options(people.clone());
        let Some(spanish) = self.spanish.get().cloned() else {
            return;
        };
        tokio::task::spawn_blocking(move || {
            for person in people {
                spanish.phone_state_now(person.as_deref());
            }
        });
    }
}

// ---- settings --------------------------------------------------------------------------

/// The active voice chat, as Settings shows it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceChatView {
    pub id: String,
    pub title: String,
    pub started_at: i64,
    /// Tokens used since the chat was tagged (what the token limit counts).
    pub tokens_used: u64,
}

/// Settings → Hub's Voice block: the chat the phone talks to, and the limits.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceView {
    /// `None` when no chat holds the tag (or it has expired): the next turn starts one.
    pub chat: Option<VoiceChatView>,
    /// Blank: the same model as any other new chat.
    pub model: String,
    /// Blank: the same effort as any other new chat.
    pub effort: String,
    pub idle_minutes: i64,
    pub max_age_hours: i64,
    pub max_tokens: u64,
    pub watch: WatchLevel,
    /// Whether this PC takes this person's voice turns (the switch, or its default: on for the
    /// home profile, off for the others).
    pub take_voice: bool,
    /// The model a quick turn opens its chat with; blank: no quick lane — quick turns open like
    /// deep ones.
    pub quick_model: String,
    /// The effort a quick turn opens its chat with; blank: the same as any other new chat.
    pub quick_effort: String,
    /// The context size at which each lane's chat rolls over when the next turn arrives; 0 is off.
    pub quick_roll_at: u64,
    pub deep_roll_at: u64,
}

pub fn voice_view(
    db: &Database,
    profile_dir: &std::path::Path,
    profile_id: &str,
    now: i64,
) -> VoiceView {
    let paths = crate::people::voice_paths(profile_dir, profile_id);
    let file = voice::load_file(&paths.policy);
    let policy = file.check().unwrap_or_default();
    let chat = voice::load_tag(&paths.tag).and_then(|tag| {
        let facts = chat_facts(db, &tag.chat_id);
        if voice::expired(&tag, facts, &policy, now).is_some() {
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
        Some(VoiceChatView {
            title: title.unwrap_or_else(|| "Voice".into()),
            started_at: tag.started_at,
            tokens_used: facts
                .map(|f| f.tokens.saturating_sub(tag.tokens_at_start))
                .unwrap_or(0),
            id: tag.chat_id,
        })
    });
    let is_home = db
        .snapshot(|tx| helm_profiles::store::home(tx))
        .ok()
        .flatten()
        .is_some_and(|h| h.id == profile_id);
    let take_voice = voice::takes_voice(&file, is_home);
    VoiceView {
        chat,
        model: file.model,
        effort: file.effort,
        idle_minutes: file.idle_minutes,
        max_age_hours: file.max_age_hours,
        max_tokens: file.max_tokens,
        watch: file.watch,
        take_voice,
        quick_model: file.quick_model,
        quick_effort: file.quick_effort,
        quick_roll_at: file.quick_roll_at,
        deep_roll_at: file.deep_roll_at,
    }
}

/// A port over facts alone, for reading the tag without being able to start a chat.
pub struct FactsOnly<'a>(pub &'a Database);

impl ChatPort for FactsOnly<'_> {
    fn facts(&self, chat_id: &str) -> Option<crate::telegram::ChatFacts> {
        chat_facts(self.0, chat_id)
    }
    fn successor(&self, chat_id: &str) -> Option<String> {
        live_successor(self.0, chat_id)
    }
    fn create(&self, _title: &str) -> Result<String, String> {
        Err("No voice chat is started from here.".into())
    }
}
