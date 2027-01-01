//! The rendering service: answers what the interface asks about a message, keeps the cache and
//! runs the jobs in the line: message translations one at a time, and beside them what a card
//! waits for.
//!
//! A card (a word, a selection) gets two answers: the offline translator's at once, and then the one
//! of the chat's own model, which takes its place. Messages are put into Spanish by the local model
//! alone. What the reader types in Spanish is put into English by the chat's own model before it is
//! sent ([`Renderer::to_english`]).
//!
//! A message is looked up by its text, never by its row, so the desktop and the phone share a
//! rendering of the same words. Asking never waits on a model: a cached rendering is answered at
//! once, anything else is queued and answered `pending`, and an event says when it is done.

use super::check::{self, Aim, Facts, Verdict};
use super::lesson;
use super::phone::PhoneOut;
use super::plan::{self, Kind, Plan};
use super::protect::{self, protect};
use super::queue::{Class, Job, Pushed, Queue};
use super::schema::{self, Row, SpanRow};
use super::translator::{is_claude, Offline, Translator, NO_LOCAL_MODEL};
use super::types::{
    EsCheck, EsEnglish, EsFix, EsLessonAnswer, EsLessonSection, EsLessonVote, EsMode, EsOffline,
    EsRenderState, EsRendering, EsSpanAnswer, EsWord, EsWordMeaning, EsWordUnit,
};
use crate::learner::types::{
    Analysis, Band, Glossed, Lang, LongReplies, Snapshot, Source, View, Writing,
};
use crate::learner::Learner;
use crate::lexicon::{fold, tokenize};
use crate::settings::{self, Spanish, Zone};
use helm_chats::local::{PAID_PROVIDER, PICTURE_PROVIDER};
use helm_core::db::Database;
use helm_ipc::{AppEvent, EventSink};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// A refusal for a while (no model, a busy server, a failed try) is not asked again for this long.
const PAUSE_MS: i64 = 60_000;
/// A message dropped from a full line is not asked again for this long.
const DISPLACED_PAUSE_MS: i64 = 20_000;
/// A rendering that failed for good is tried again only after this long (or on request).
const FAILED_RETRY_MS: i64 = 3_600_000;
/// A selection whose answer never came is asked again after this long.
const SPAN_STALE_MS: i64 = 300_000;
/// The newest messages of a chat that get a fresh rendering when the reader's level moved.
const NEWEST_ROWS: i64 = 5;
/// The longest Spanish text a phone frame carries.
const PHONE_MAX_CHARS: usize = 30_000;
/// The most words a phone frame carries.
const PHONE_MAX_WORDS: usize = 400;
/// The most undelivered renderings sent when the phone's line comes back.
const PHONE_RESEND: i64 = 30;
/// The longest selection translated on its own.
pub const MAX_SPAN_CHARS: usize = 2_000;

const LOST: &str = "The Spanish lost part of the code or links, so this stays in English.";
const BUSY: &str = "The local model is busy.";
const NO_ANSWER: &str = "The local model could not answer this.";
const DOWNLOADING: &str = "The offline translator is still downloading.";
const CLAUDE_SLOW: &str = "Claude did not answer in time.";
const CLAUDE_NO_ANSWER: &str = "Claude could not answer this.";
const OTHERS_FIRST: &str = "Helm is translating other messages first; this will be tried again.";
/// How long a model has for one try, and for the whole of a job, in milliseconds.
type Limit = (u64, u64);
/// For the one answer the phone gets, when the offline translator could give it instead.
const ONCE: Limit = (6_000, 7_500);
/// For the better answer on a card. A local model may have to be loaded first.
const BETTER_CLAUDE: Limit = (25_000, 30_000);
const BETTER_LOCAL: Limit = (30_000, 45_000);
/// For what the reader typed: they are waiting for it to be sent.
const TYPED: Limit = (15_000, 18_000);
/// How often the local model is waited for anew to replace a rough rendering, and how many of those
/// waits a job it left unanswered counts for.
const MAX_TRIES: u8 = 6;
const UNANSWERED_TRIES: u8 = 3;
/// The most words of one sentence the offline translator is asked about.
const MAX_ROUGH_WORDS: usize = 4;

/// Timings a test can shorten.
#[derive(Clone, Debug)]
pub struct Config {
    /// How often a job waiting for a local chat to finish looks again.
    pub busy_every: Duration,
    /// How long it waits before giving up.
    pub busy_max: Duration,
    /// How long a message waits for a busy model before the offline translator does it.
    pub grace: Duration,
    /// How long the better answer on a card waits for a busy local model, when there is a quick one.
    pub card_wait: Duration,
    /// After a job it did not answer, the model is not asked for what the offline translator can
    /// do for this long.
    pub struck_ms: i64,
    /// How long the pitch of a person is remembered.
    pub snapshot_ttl_ms: i64,
    /// Whether a finished translation prepares its marked words' in-sentence answers behind it.
    /// Tests that count the translator's calls turn it off; the app leaves it on.
    pub prepare: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            busy_every: Duration::from_secs(3),
            busy_max: Duration::from_secs(600),
            grace: Duration::from_secs(2),
            card_wait: Duration::from_secs(30),
            struck_ms: 60_000,
            snapshot_ttl_ms: 10_000,
            prepare: true,
        }
    }
}

/// What a caller of `render` asks for beyond the message.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderOpts {
    /// Show it in Spanish although the layer is off for this chat right now.
    pub force: bool,
    /// Translate again, whatever is cached.
    pub again: bool,
    /// A full rendering of a message that would be a summary.
    pub translate_all: bool,
}

pub(crate) struct RenderJob {
    profile: String,
    kind: Kind,
    mode: EsMode,
    text: String,
    sha: String,
    lang: Lang,
    again: bool,
    rerender: bool,
    /// The reader asked for it, so it is made although the layer is off for the chat.
    asked: bool,
    chat_id: Option<String>,
    message_id: Option<i64>,
    source: Source,
    /// How many waits for the model this newer rendering has behind it.
    tries: u8,
    /// Rows to tell when the job is done.
    targets: Vec<(String, i64)>,
    /// Phone messages waiting for it: the hub person and the phone's id.
    phones: Vec<(Option<String>, String)>,
}

/// Which answer a card's job is to bring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    /// The offline translator's, at once.
    Quick,
    /// The chat's own model's, which takes the place of the quick one.
    Better,
    /// One answer and no second: the local model's, or the quick one while it is busy.
    Once,
    /// The local model's, made behind everything else before anyone asks.
    Prepared,
}

impl How {
    fn class(self, quick: Class) -> Class {
        match self {
            How::Quick | How::Once => quick,
            How::Better => Class::Better,
            How::Prepared => Class::Prep,
        }
    }

    /// The line key of this job: those for one card run beside each other.
    fn key(self, card: &str) -> String {
        match self {
            How::Quick => card.to_owned(),
            How::Better => format!("b|{card}"),
            How::Once => format!("o|{card}"),
            How::Prepared => format!("p|{card}"),
        }
    }
}

/// Why a card has no answer: its state and a plain sentence.
type Refused = (EsRenderState, String);

pub(crate) struct SpanJob {
    how: How,
    id: i64,
    profile: String,
    text: String,
    to: String,
    band: String,
    /// The chat it was selected in, whose model gives the better answer.
    chat_id: Option<String>,
    /// Phone requests waiting for it: the hub person and the request id.
    phones: Vec<(Option<String>, String)>,
}

#[derive(Clone)]
pub(crate) struct WordJob {
    how: How,
    profile: String,
    sha: String,
    sentence: String,
    /// The English original of the message the sentence comes from, when there is one: the model
    /// reads the sentence against what it said, so a meaning is not guessed from the Spanish alone.
    english: Option<String>,
    words: Vec<String>,
    /// The chat the sentence was read in: its model gives the better answer, and the stored one is
    /// forgotten with it.
    chat_id: Option<String>,
}

pub(crate) struct LessonJob {
    profile: String,
    selection: String,
    /// The sentence the selection sits in, when it does.
    sentence: Option<String>,
    /// The English original of the message, when there is one.
    english: Option<String>,
    /// "Make it again": the stored parts and sections are left behind and it is all made anew.
    again: bool,
    chat_id: Option<String>,
}

pub(crate) enum Work {
    Render(RenderJob),
    Span(SpanJob),
    Word(WordJob),
    Lesson(LessonJob),
}

impl RenderJob {
    /// The same work, to be done again by the local model.
    fn better(&self) -> Self {
        RenderJob {
            profile: self.profile.clone(),
            text: self.text.clone(),
            sha: self.sha.clone(),
            chat_id: self.chat_id.clone(),
            targets: self.targets.clone(),
            phones: self.phones.clone(),
            again: false,
            rerender: true,
            ..*self
        }
    }
}

impl Job for Work {
    fn merge(&mut self, later: Self) {
        match (self, later) {
            (Work::Render(a), Work::Render(b)) => {
                a.again |= b.again;
                // Wanted now by one of the two, it no longer waits behind everything else.
                a.rerender &= b.rerender;
                a.asked |= b.asked;
                for t in b.targets {
                    if !a.targets.contains(&t) {
                        a.targets.push(t);
                    }
                }
                for p in b.phones {
                    if !a.phones.contains(&p) {
                        a.phones.push(p);
                    }
                }
            }
            (Work::Span(a), Work::Span(b)) => {
                for p in b.phones {
                    if !a.phones.contains(&p) {
                        a.phones.push(p);
                    }
                }
            }
            (Work::Word(a), Work::Word(b)) => {
                for w in &b.words {
                    if !a.words.contains(w) {
                        a.words.push(w.clone());
                    }
                }
            }
            (Work::Lesson(a), Work::Lesson(b)) => {
                a.again |= b.again;
            }
            _ => {}
        }
    }
}

/// How a job ended.
enum Done {
    /// There is a rendering (cached, or made now).
    Ready(Box<Row>),
    /// It did not work out for good; the sentence is kept with the row.
    Failed(String),
    /// It did not work out for now; asked again after a pause.
    Paused(EsRenderState, String),
}

/// Whether a local model can take a job now.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Standing {
    Free,
    Busy,
    /// Its server does not answer.
    Gone,
}

struct Pause {
    state: EsRenderState,
    reason: String,
    until: i64,
}

pub struct Renderer {
    db: Arc<Database>,
    events: Arc<dyn EventSink>,
    pub(crate) learner: Arc<Learner>,
    zone: Arc<dyn Zone>,
    translator: Arc<dyn Translator>,
    queue: Arc<Queue<Work>>,
    started: AtomicBool,
    phone: Mutex<Option<Arc<dyn PhoneOut>>>,
    /// The reader's profile folder: the extra lesson guidance beside the built-in guide lives
    /// there, where an agent may change it without a release.
    guidance: Mutex<Option<PathBuf>>,
    pauses: Mutex<HashMap<String, Pause>>,
    /// Until when the model counts as busy because it left a job unanswered.
    struck: Mutex<i64>,
    snapshots: Mutex<HashMap<String, (i64, Snapshot)>>,
    cfg: Config,
    me: Weak<Renderer>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Whether two words are the same but for their capitals, accented ones included.
fn same_word(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn render_key(profile: &str, kind: Kind, mode: EsMode, sha: &str) -> String {
    format!("r|{profile}|{}|{}|{sha}", kind.as_str(), mode.as_str())
}

fn span_key(id: i64) -> String {
    format!("s|{id}")
}

/// What a card says when the translator's run did not work: never the helper's own words.
fn plain_failure(error: &str, claude: bool) -> &'static str {
    match (error.contains("timed out"), claude) {
        (true, true) => CLAUDE_SLOW,
        (false, true) => CLAUDE_NO_ANSWER,
        (true, false) => BUSY,
        (false, false) => NO_ANSWER,
    }
}

/// Whether an error says the model did not answer at all, and not that it answered badly.
fn unanswered(error: &str) -> bool {
    let e = error.to_lowercase();
    ["timed out", "connect", "econn"]
        .iter()
        .any(|said| e.contains(said))
}

fn helper_mode(mode: EsMode) -> &'static str {
    match mode {
        EsMode::Full => "full",
        EsMode::Summary => "summary",
        EsMode::Own | EsMode::OwnSpanish => "own",
    }
}

fn why_off(reason: crate::learner::types::EsActiveReason) -> &'static str {
    use crate::learner::types::EsActiveReason as R;
    match reason {
        R::Remote => "This chat runs on another computer, so it stays in English.",
        R::ChatOff => "The Spanish view is off for this chat.",
        R::OffToday => "The Spanish view is off for today.",
        R::OutsideWindow => "The Spanish view is off outside its hours.",
        R::Disabled | R::NotChosen | R::Window | R::AllDay | R::ChatOn => {
            "The Spanish view is off."
        }
    }
}

impl Renderer {
    pub fn new(
        db: Arc<Database>,
        events: Arc<dyn EventSink>,
        learner: Arc<Learner>,
        zone: Arc<dyn Zone>,
        translator: Arc<dyn Translator>,
    ) -> Arc<Self> {
        Self::with_config(db, events, learner, zone, translator, Config::default())
    }

    pub fn with_config(
        db: Arc<Database>,
        events: Arc<dyn EventSink>,
        learner: Arc<Learner>,
        zone: Arc<dyn Zone>,
        translator: Arc<dyn Translator>,
        cfg: Config,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| Renderer {
            db,
            events,
            learner,
            zone,
            translator,
            queue: Arc::new(Queue::new()),
            started: AtomicBool::new(false),
            phone: Mutex::new(None),
            guidance: Mutex::new(None),
            pauses: Mutex::new(HashMap::new()),
            struck: Mutex::new(0),
            snapshots: Mutex::new(HashMap::new()),
            cfg,
            me: me.clone(),
        })
    }

    /// Hook the renderer into the Spanish service: its state changes reach the phone, and old
    /// renderings are pruned. Reads nothing else and starts no work.
    pub fn install(self: &Arc<Self>, spanish: &Spanish) {
        let _ = spanish.render.set(self.clone());
        let weak = Arc::downgrade(self);
        spanish.on_state_change(Arc::new(move |profile: &str| {
            if let Some(r) = weak.upgrade() {
                r.state_changed(profile);
            }
        }));
        let now = helm_core::now_ms();
        let _ = self.db.write(|tx| {
            schema::prune(tx, now)?;
            settings::prune_hist(tx)
        });
        if let Some(o) = self.translator.offline() {
            let events = self.events.clone();
            o.on_change(Arc::new(move || {
                events.emit(AppEvent::new("spanish").with("what", "offline"));
            }));
        }
        for profile in self
            .db
            .snapshot(|tx| settings::profiles(tx))
            .unwrap_or_default()
        {
            self.fetch_offline(&profile);
        }
    }

    // ---- The offline translator ----

    /// Have the offline translator ready before it is needed, for a reader whose layer is on.
    fn fetch_offline(&self, profile: &str) {
        let Some(o) = self.translator.offline() else {
            return;
        };
        let s = self.settings(profile);
        if s.enabled && s.offline {
            o.fetch(false);
        }
    }

    /// Where the offline translator stands; `fetch` downloads it now, past a failed try.
    pub(crate) fn offline_state(&self, profile: &str, fetch: bool) -> EsOffline {
        let Some(o) = self.translator.offline() else {
            return EsOffline::default();
        };
        if fetch {
            o.fetch(true);
        } else {
            self.fetch_offline(profile);
        }
        o.state()
    }

    /// The offline translator, when this reader uses it and it is here. One that is not is sent
    /// for: a job of theirs is running, so the layer is in use.
    fn offline_for(&self, profile: &str) -> Option<&dyn Offline> {
        let o = self.translator.offline()?;
        if !self.settings(profile).offline {
            return None;
        }
        if !o.ready() {
            o.fetch(false);
            return None;
        }
        Some(o)
    }

    /// Why there is no answer, with a word on the offline translator while it is on its way.
    fn refusal(&self, profile: &str, why: &str) -> String {
        let coming = self.settings(profile).offline
            && self
                .translator
                .offline()
                .is_some_and(|o| o.state().downloading);
        if coming {
            format!("{why} {DOWNLOADING}")
        } else {
            why.to_owned()
        }
    }

    /// A short text through the offline translator, its code and links kept.
    fn offline_text(o: &dyn Offline, text: &str, to: &str) -> Option<String> {
        let protected = protect(text);
        let answer = o.translate(&protected.text, to, None).ok()?;
        let said = answer.get("text").and_then(Value::as_str)?.trim();
        if said.is_empty() {
            return None;
        }
        protect::restore(said, &protected.spans, false).ok()
    }

    fn settings(&self, profile: &str) -> crate::learner::types::EsSettings {
        self.db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(settings::load(tx, profile)))
            .unwrap_or_default()
    }

    /// The local model this reader's jobs go to.
    fn route(&self, profile: &str) -> Result<Value, String> {
        let preferred = self.settings(profile).model;
        self.translator.route(preferred.as_deref())
    }

    /// The model of the chat something was read or typed in. Without such a chat, or in one that only
    /// makes pictures or is billed for each answer, it is the local model.
    fn chat_route(&self, profile: &str, chat_id: Option<&str>) -> Result<Value, String> {
        let chat = chat_id.and_then(|c| self.chat_model(c));
        match chat.as_ref().map(|(p, m)| (p.as_deref(), m.as_deref())) {
            None | Some((Some(PICTURE_PROVIDER | PAID_PROVIDER), _)) => self.route(profile),
            Some((provider, model)) => self.translator.route_chat(provider, model),
        }
    }

    /// A chat's local server (none: Claude) and its model.
    fn chat_model(&self, chat_id: &str) -> Option<(Option<String>, Option<String>)> {
        use rusqlite::OptionalExtension;
        self.db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT provider, model FROM chats WHERE id = ?1",
                    [chat_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
            })
            .ok()
            .flatten()
    }

    /// A job failed. When the model left it unanswered, the offline translator goes first for a
    /// while, for a reader who has it.
    fn strike(&self, profile: &str, error: &str) {
        if unanswered(error) && self.offline_for(profile).is_some() {
            *lock(&self.struck) = helm_core::now_ms() + self.cfg.struck_ms;
        }
    }

    /// The local model answered a job, so it is there again: one that was still loading when it left
    /// a job unanswered is not passed over any longer.
    fn answered(&self, route: &Value) {
        if !is_claude(route) {
            *lock(&self.struck) = 0;
        }
    }

    pub(crate) fn db(&self) -> &Arc<Database> {
        &self.db
    }

    pub fn set_phone_out(&self, out: Arc<dyn PhoneOut>) {
        *lock(&self.phone) = Some(out);
    }

    /// Where the extra lesson guidance lives: the reader's profile folder.
    pub fn set_guidance_dir(&self, dir: PathBuf) {
        *lock(&self.guidance) = Some(dir);
    }

    fn guidance_dir(&self) -> Option<PathBuf> {
        lock(&self.guidance).clone()
    }

    fn phone_out(&self) -> Option<Arc<dyn PhoneOut>> {
        lock(&self.phone).clone()
    }

    // ---- What the pitch is ----

    /// What a rendering is pitched with now. Remembered for a few seconds, so a screenful of
    /// messages asks the database once.
    fn snapshot(&self, profile: &str, now: i64) -> Result<Snapshot, String> {
        if let Some((at, s)) = lock(&self.snapshots).get(profile) {
            if now - at < self.cfg.snapshot_ttl_ms && now >= *at {
                return Ok(s.clone());
            }
        }
        let s = self.learner.snapshot(profile, now)?;
        lock(&self.snapshots).insert(profile.to_owned(), (now, s.clone()));
        Ok(s)
    }

    fn fresh_snapshot(&self, profile: &str, now: i64) -> Result<Snapshot, String> {
        lock(&self.snapshots).remove(profile);
        self.snapshot(profile, now)
    }

    // ---- Pauses ----

    fn pause(&self, key: &str, state: EsRenderState, reason: &str, now: i64, ms: i64) {
        lock(&self.pauses).insert(
            key.to_owned(),
            Pause {
                state,
                reason: reason.to_owned(),
                until: now + ms,
            },
        );
    }

    fn paused(&self, key: &str, now: i64) -> Option<(EsRenderState, String)> {
        let mut g = lock(&self.pauses);
        g.retain(|_, p| p.until > now);
        g.get(key).map(|p| (p.state, p.reason.clone()))
    }

    fn unpause(&self, key: &str) {
        lock(&self.pauses).remove(key);
    }

    // ---- Asking about messages ----

    /// The newest few messages of a chat that can be shown in Spanish.
    fn in_newest(&self, chat_id: &str, id: i64) -> bool {
        self.db
            .snapshot(|tx| {
                let mut st = tx.prepare(
                    "SELECT id FROM messages
                     WHERE chat_id = ?1 AND active = 1 AND role IN ('user', 'assistant') AND text != ''
                     ORDER BY timestamp DESC, id DESC LIMIT ?2",
                )?;
                let ids = st
                    .query_map(rusqlite::params![chat_id, NEWEST_ROWS], |r| r.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, rusqlite::Error>(ids.contains(&id))
            })
            .unwrap_or(false)
    }

    /// A message's role, status, text, details and the moment it arrived (the row's timestamp:
    /// for a reply the moment its streaming began, one consistent moment for the whole message).
    fn load_message(&self, chat_id: &str, id: i64) -> Option<(String, String, String, Value, i64)> {
        self.db
            .snapshot(|tx| {
                use rusqlite::OptionalExtension;
                tx.query_row(
                    "SELECT role, status, text, details, timestamp FROM messages
                     WHERE id = ?1 AND chat_id = ?2 AND active = 1",
                    rusqlite::params![id, chat_id],
                    |r| {
                        let details: Option<String> = r.get(3)?;
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            details
                                .and_then(|d| serde_json::from_str(&d).ok())
                                .unwrap_or(Value::Null),
                            r.get::<_, i64>(4)?,
                        ))
                    },
                )
                .optional()
            })
            .ok()
            .flatten()
    }

    /// Whether the layer was on for this person and chat when the message arrived.
    fn arrived_active(&self, profile: &str, chat_id: &str, at: i64) -> bool {
        self.db
            .snapshot(|tx| {
                Ok::<_, rusqlite::Error>(settings::arrived_active(
                    tx,
                    profile,
                    chat_id,
                    at,
                    &*self.zone,
                ))
            })
            .unwrap_or(false)
    }

    /// The answer for each of these messages of a chat. Never waits on a model.
    pub fn render(
        &self,
        profile: &str,
        chat_id: &str,
        ids: &[i64],
        opts: RenderOpts,
    ) -> Vec<EsRendering> {
        let now = helm_core::now_ms();
        let active = self.active(profile, Some(chat_id), now);
        let remote = active.reason == crate::learner::types::EsActiveReason::Remote;
        let off = (remote || (!active.active && !opts.force)).then_some(active.reason);
        let long_replies = self
            .db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(settings::load(tx, profile).long_replies))
            .unwrap_or(LongReplies::Summary);
        ids.iter()
            .map(|id| match off {
                Some(reason) => {
                    EsRendering::without(*id, EsRenderState::Off, Some(why_off(reason).into()))
                }
                None => self.render_one(profile, chat_id, *id, long_replies, opts, now),
            })
            .collect()
    }

    fn active(
        &self,
        profile: &str,
        chat_id: Option<&str>,
        now: i64,
    ) -> crate::learner::types::EsActive {
        self.db
            .snapshot(|tx| {
                Ok::<_, rusqlite::Error>(settings::effective(
                    tx,
                    profile,
                    chat_id,
                    now,
                    &*self.zone,
                ))
            })
            .unwrap_or(crate::learner::types::EsActive {
                active: false,
                reason: crate::learner::types::EsActiveReason::Disabled,
                until: None,
                phone: false,
            })
    }

    fn render_one(
        &self,
        profile: &str,
        chat_id: &str,
        id: i64,
        long_replies: crate::learner::types::LongReplies,
        opts: RenderOpts,
        now: i64,
    ) -> EsRendering {
        let off = |why: &str| EsRendering::without(id, EsRenderState::Off, Some(why.into()));
        let Some((role, status, text, details, at)) = self.load_message(chat_id, id) else {
            return off("That message is not there any more.");
        };
        let Some((kind, text)) = plan::own_text(&role, &status, &text, &details) else {
            return off("This message is not shown in Spanish.");
        };
        let snap = match self.snapshot(profile, now) {
            Ok(s) => s,
            Err(e) => return EsRendering::without(id, EsRenderState::Failed, Some(e)),
        };
        let lang = match kind {
            Kind::Own => self.learner.detect_language(&text),
            Kind::Reply => Lang::English,
        };
        let Some(plan) = plan::plan(kind, &text, lang, long_replies, opts.translate_all) else {
            return off("There is nothing here to put into Spanish.");
        };
        let key = render_key(profile, kind, plan.mode, &plan.sha);
        let (found, beside) = self.find_best(profile, &plan, opts.translate_all);
        // Made again where there is one to read meanwhile, it waits behind what has none.
        let has_one = found.as_ref().is_some_and(|r| r.ready)
            || (opts.again && self.has_good(profile, kind, plan.mode, &plan.sha));
        let stand_in = |state, reason: Option<String>| EsRendering {
            mode: Some(plan.mode),
            ..EsRendering::without(id, state, reason)
        };
        match found {
            Some(row) if row.ready && !opts.again => {
                // Asked for now, an old rough one is the whole reply to show (see `find_best`).
                if opts.translate_all && row.rough {
                    let _ = self.db.write(|tx| schema::touch(tx, row.id, now));
                }
                // An older or a rough rendering stays while a newer one is made, but only for the
                // newest few messages: further up, nobody is reading it now.
                let stale =
                    row.rough || (row.version != snap.version && row.band != snap.band.as_str());
                if stale && self.in_newest(chat_id, id) {
                    let mut job = self.render_job(profile, &plan, chat_id, id, false, true);
                    // A rough whole reply the reader asked for beside a summary is made anew as
                    // what it is; any other rough one as what was planned.
                    if row.rough && beside {
                        job.mode = row.mode;
                    }
                    job.asked = opts.force;
                    let key = render_key(profile, kind, job.mode, &plan.sha);
                    if self.paused(&key, now).is_none() && !self.queue.has(&key) {
                        self.enqueue(job, Class::Rerender, now);
                    }
                }
                self.to_rendering(&row, id, profile, now)
            }
            Some(row)
                if !row.ready
                    && !opts.again
                    && row.version == snap.version
                    && now - row.created_at < FAILED_RETRY_MS =>
            {
                stand_in(EsRenderState::Failed, row.reason.clone())
            }
            _ => {
                if opts.again {
                    self.unpause(&key);
                } else if let Some((state, why)) = self.paused(&key, now) {
                    return stand_in(state, Some(why));
                }
                // Only what arrived while the layer was on is put into Spanish on its own; an
                // older message stays in English unless the reader asks for it.
                if !opts.force && !opts.again && !self.arrived_active(profile, chat_id, at) {
                    return EsRendering {
                        askable: true,
                        ..off("This arrived while the Spanish view was off.")
                    };
                }
                // Already in the line, or being made: answer with what it is, do not queue it twice.
                if !opts.again && self.queue.has(&key) {
                    return stand_in(EsRenderState::Pending, None);
                }
                let class = match (kind, plan.mode) {
                    (_, EsMode::OwnSpanish) => Class::Check,
                    _ if has_one => Class::Rerender,
                    (Kind::Own, _) => Class::Own,
                    (Kind::Reply, _) => Class::Reply,
                };
                let mut job = self.render_job(profile, &plan, chat_id, id, opts.again, has_one);
                job.asked = opts.force || opts.again;
                self.enqueue(job, class, now);
                stand_in(EsRenderState::Pending, None)
            }
        }
    }

    /// Whether the local model has made this one before (or, for a summary, the whole reply).
    fn has_good(&self, profile: &str, kind: Kind, mode: EsMode, sha: &str) -> bool {
        self.db
            .snapshot(|tx| schema::has_good(tx, profile, kind.as_str(), mode, sha))
            .unwrap_or(true)
    }

    /// The stored rendering to show for a plan: in the planned mode, or (for a reply that would
    /// be a summary) a full one the reader already asked for; then also whether that one stands
    /// beside a summary that is there too.
    fn find_best(&self, profile: &str, plan: &Plan, translate_all: bool) -> (Option<Row>, bool) {
        let kind = plan.kind.as_str();
        self.db
            .snapshot(|tx| {
                let planned = schema::find(tx, profile, kind, plan.mode, &plan.sha)?;
                if plan.mode != EsMode::Summary || translate_all {
                    return Ok((planned, false));
                }
                // A rough full one stands in for a summary until there is one; made after it, it is
                // the whole reply the reader asked for.
                let summary = planned.as_ref().filter(|p| p.ready).map(|p| p.created_at);
                let full = schema::find(tx, profile, kind, EsMode::Full, &plan.sha)?
                    .filter(|r| r.ready)
                    .filter(|r| !r.rough || summary.is_none_or(|made| r.created_at > made));
                let beside = full.is_some() && summary.is_some();
                Ok::<_, rusqlite::Error>((full.or(planned), beside))
            })
            .unwrap_or_default()
    }

    fn render_job(
        &self,
        profile: &str,
        plan: &Plan,
        chat_id: &str,
        id: i64,
        again: bool,
        rerender: bool,
    ) -> RenderJob {
        RenderJob {
            profile: profile.to_owned(),
            kind: plan.kind,
            mode: plan.mode,
            text: plan.text.clone(),
            sha: plan.sha.clone(),
            lang: plan.lang,
            again,
            rerender,
            asked: false,
            tries: 0,
            chat_id: Some(chat_id.to_owned()),
            message_id: Some(id),
            source: Source::Desktop,
            targets: vec![(chat_id.to_owned(), id)],
            phones: Vec::new(),
        }
    }

    fn enqueue(&self, job: RenderJob, class: Class, now: i64) {
        let key = render_key(&job.profile, job.kind, job.mode, &job.sha);
        self.push(key, class, Work::Render(job), now);
    }

    fn push(&self, key: String, class: Class, work: Work, now: i64) {
        self.ensure_worker();
        if let Pushed::Displaced(old, work) = self.queue.push(class, key, work) {
            match work {
                // Its rows ask again when they are seen; not at once, or the line would only churn.
                Work::Render(j) => {
                    self.pause(
                        &old,
                        EsRenderState::Waiting,
                        OTHERS_FIRST,
                        now,
                        DISPLACED_PAUSE_MS,
                    );
                    self.emit_rendering(&j.targets);
                }
                // A card still open asks again once it is told; a selection is not asked about twice,
                // so one with no answer yet says why.
                Work::Span(j) => {
                    self.finish_span(
                        j.id,
                        EsRenderState::Waiting,
                        None,
                        Some(OTHERS_FIRST),
                        false,
                    );
                    self.emit_span(j.id);
                }
                Work::Word(j) => self.emit_word(&j.sha),
                Work::Lesson(_) => {}
            }
        }
    }

    fn ensure_worker(&self) {
        if self
            .started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        // A card and a lesson each have workers of their own: a card is never held up by a message
        // waiting for the model, by the better answer to another card, nor by a lesson that takes
        // minutes. What only the model can do, and what waits for it to do better, never holds a
        // message up.
        let better: Takes = |c| c == Class::Better;
        let workers: [(&str, Takes); 6] = [
            ("spanish-translate", |c| {
                !matches!(c, Class::Lesson | Class::Better) && !c.background()
            }),
            ("spanish-background", Class::background),
            ("spanish-card", |c| matches!(c, Class::Span | Class::Word)),
            ("spanish-better", better),
            ("spanish-better-2", better),
            ("spanish-lesson", |c| c == Class::Lesson),
        ];
        for (name, takes) in workers {
            let queue = self.queue.clone();
            let weak = self.me.clone();
            let spawned = std::thread::Builder::new()
                .name(name.into())
                .spawn(move || loop {
                    let (key, work) = queue.next(takes);
                    let Some(me) = weak.upgrade() else { return };
                    let ran =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| me.run(work)));
                    if ran.is_err() {
                        log::warn!("a Spanish translation job failed unexpectedly");
                    }
                    queue.done(&key);
                });
            if let Err(e) = spawned {
                self.started.store(false, Ordering::SeqCst);
                log::warn!("the Spanish translator did not start: {e}");
            }
        }
    }

    /// Wait until every job has run (tests).
    #[cfg(test)]
    pub(crate) fn wait_idle(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.queue.idle() {
                // A job that just finished may still be handing its answer over.
                std::thread::sleep(Duration::from_millis(20));
                if self.queue.idle() {
                    return true;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn emit_rendering(&self, targets: &[(String, i64)]) {
        let mut chats: Vec<&str> = Vec::new();
        for (c, _) in targets {
            if !chats.contains(&c.as_str()) {
                chats.push(c);
            }
        }
        for chat in chats {
            let ids: Vec<i64> = targets
                .iter()
                .filter(|(c, _)| c == chat)
                .map(|(_, id)| *id)
                .collect();
            self.events.emit(
                AppEvent::new("spanish")
                    .with("what", "rendering")
                    .with("chatId", chat)
                    .with("ids", json!(ids)),
            );
        }
    }

    // ---- A stored rendering, read now ----

    /// A rendering against what the reader knows at this moment.
    fn to_rendering(&self, row: &Row, id: i64, profile: &str, now: i64) -> EsRendering {
        let failed = |why: &str| EsRendering::without(id, EsRenderState::Failed, Some(why.into()));
        let Ok(analysis) = self.analyse_row(profile, row, now) else {
            return failed("The word list could not be read.");
        };
        let allow_missing = row.mode == EsMode::Summary;
        let Ok(spanish) = protect::restore(&row.spanish, &row.spans, allow_missing) else {
            return failed("The stored Spanish is damaged.");
        };
        EsRendering {
            message_id: id,
            state: EsRenderState::Ready,
            reason: None,
            askable: false,
            mode: Some(row.mode),
            spanish: Some(spanish),
            words: words_of(&analysis),
            fixes: row.fixes.clone(),
            version: row.version,
            band: Band::parse(&row.band),
            check: row.check.clone(),
            rough: row.rough,
        }
    }

    fn analyse_row(&self, profile: &str, row: &Row, now: i64) -> Result<Analysis, String> {
        self.learner
            .analyse(profile, &row.spanish, &row.kept.join(" "), &row.words, now)
    }

    // ---- What the reader did ----

    /// What the reader did with one message on screen: looked at it, hovered words, selected
    /// parts. Only words that are in the message count.
    #[allow(clippy::too_many_arguments)]
    pub fn view(
        &self,
        profile: &str,
        chat_id: &str,
        message_id: i64,
        seen: bool,
        hovered: &[String],
        spans: &[String],
        source: Source,
    ) -> Result<(), String> {
        let Some((role, status, text, details, _at)) = self.load_message(chat_id, message_id)
        else {
            return Ok(());
        };
        let Some((kind, text)) = plan::own_text(&role, &status, &text, &details) else {
            return Ok(());
        };
        let sha = plan::sha_of(&text);
        let row = self
            .db
            .snapshot(|tx| schema::find_ready(tx, profile, kind.as_str(), &sha))
            .map_err(|e| e.to_string())?;
        let Some(row) = row else { return Ok(()) };
        self.record_for_row(
            profile,
            &row,
            Some(chat_id.to_owned()),
            Some(message_id),
            seen,
            hovered,
            spans,
            source,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_for_row(
        &self,
        profile: &str,
        row: &Row,
        chat_id: Option<String>,
        message_id: Option<i64>,
        seen: bool,
        hovered: &[String],
        spans: &[String],
        source: Source,
    ) -> Result<(), String> {
        let now = helm_core::now_ms();
        let analysis = self.analyse_row(profile, row, now)?;
        let counted: Vec<&crate::learner::types::Token> =
            analysis.tokens.iter().filter(|t| t.counted).collect();
        let mut lemmas: Vec<String> = Vec::new();
        for t in &counted {
            if !lemmas.contains(&t.lemma) {
                lemmas.push(t.lemma.clone());
            }
        }
        let weak_at_view: Vec<String> = lemmas
            .iter()
            .filter(|l| counted.iter().any(|t| &t.lemma == *l && t.weak))
            .cloned()
            .collect();
        let in_message = |l: &str| lemmas.iter().any(|m| same_word(m, l));
        let hovered: Vec<String> = hovered
            .iter()
            .map(|h| h.trim().to_lowercase())
            .filter(|h| in_message(h))
            .collect();
        let selected: Vec<Vec<String>> = spans
            .iter()
            .map(|text| {
                let mut found: Vec<String> = Vec::new();
                for tok in tokenize(text) {
                    let key = tok.text.to_lowercase();
                    if let Some(t) = counted.iter().find(|t| t.key == key) {
                        if !found.contains(&t.lemma) {
                            found.push(t.lemma.clone());
                        }
                    }
                }
                found
            })
            .filter(|f| !f.is_empty())
            .collect();
        // Words he wrote himself are scored by what he wrote; reading them back is not a sighting.
        let seen = seen && row.mode != EsMode::OwnSpanish;
        if !seen && hovered.is_empty() && selected.is_empty() {
            return Ok(());
        }
        let view = View {
            chat_id,
            message_id,
            lemmas,
            seen,
            hovered,
            spans: selected,
            weak_at_view,
            source,
        };
        // The rows on screen are asked again only when a word crossed the known line: a view that
        // merely moved strengths changes nothing the reader sees underlined.
        if self.learner.record_view(profile, &view, now)? > 0 {
            self.events
                .emit(AppEvent::new("spanish").with("what", "words"));
        }
        Ok(())
    }

    // ---- Selections ----

    /// Translate a selection on its own. The answer is the row at once (`pending` unless it was
    /// asked before); an event says when it moved. On the desktop the quick answer comes first and
    /// then that of the model of `chat_id`; the phone takes one answer and gets one.
    pub fn span(
        &self,
        profile: &str,
        text: &str,
        to: &str,
        chat_id: Option<&str>,
        phone: Option<(Option<String>, String)>,
    ) -> Result<EsSpanAnswer, String> {
        let text = text.trim();
        let n = text.chars().count();
        if n == 0 || n > MAX_SPAN_CHARS {
            return Err(format!("A selection is 1 to {MAX_SPAN_CHARS} characters."));
        }
        if to != "en" && to != "es" {
            return Err("A selection is translated to \"en\" or \"es\".".into());
        }
        let now = helm_core::now_ms();
        let band = if to == "es" {
            self.snapshot(profile, now)?.band.as_str().to_owned()
        } else {
            "-".to_owned()
        };
        let sha = plan::sha_of(text);
        let existing = self
            .db
            .snapshot(|tx| schema::span_find(tx, profile, &sha, to, &band))
            .map_err(|e| e.to_string())?;
        let push = |how: How, id: i64, phones| {
            let job = SpanJob {
                how,
                id,
                profile: profile.to_owned(),
                text: text.to_owned(),
                to: to.to_owned(),
                band: band.clone(),
                chat_id: chat_id.map(str::to_owned),
                phones,
            };
            self.push(
                how.key(&span_key(id)),
                how.class(Class::Span),
                Work::Span(job),
                now,
            );
        };
        if let Some(row) = existing.as_ref().filter(|r| r.state == "ready") {
            // Selected again, a quick one is shown and the model asked for its own.
            let better = How::Better.key(&span_key(row.id));
            if row.rough && !self.queue.has(&better) && self.paused(&better, now).is_none() {
                push(How::Better, row.id, Vec::new());
            }
            let answer = self.span_answer(row);
            if let Some((hub, request)) = &phone {
                self.deliver_span(hub.as_deref(), request, &answer);
            }
            return Ok(answer);
        }
        let waiting_already = existing.as_ref().is_some_and(|r| {
            r.state == "pending"
                && now - r.created_at < SPAN_STALE_MS
                && [How::Quick, How::Better, How::Once]
                    .iter()
                    .any(|how| self.queue.has(&how.key(&span_key(r.id))))
        });
        let id = match &existing {
            Some(r) if waiting_already => r.id,
            _ => self
                .db
                .write(|tx| schema::span_start(tx, profile, &sha, to, &band, now))
                .map_err(|e| e.to_string())?,
        };
        if phone.is_some() {
            push(How::Once, id, phone.into_iter().collect());
        } else if !waiting_already {
            self.unpause(&How::Better.key(&span_key(id)));
            if self.offline_for(profile).is_some() {
                push(How::Quick, id, Vec::new());
            }
            push(How::Better, id, Vec::new());
        }
        self.span_get(profile, id)
    }

    pub fn span_get(&self, profile: &str, id: i64) -> Result<EsSpanAnswer, String> {
        let row = self
            .db
            .snapshot(|tx| schema::span_get(tx, id, profile))
            .map_err(|e| e.to_string())?;
        row.map(|r| self.span_answer(&r))
            .ok_or_else(|| "There is no such selection.".to_owned())
    }

    fn span_answer(&self, r: &SpanRow) -> EsSpanAnswer {
        EsSpanAnswer {
            id: r.id,
            state: match r.state.as_str() {
                "ready" => EsRenderState::Ready,
                "failed" => EsRenderState::Failed,
                "waiting" => EsRenderState::Waiting,
                _ => EsRenderState::Pending,
            },
            text: r.result.clone(),
            reason: r.reason.clone(),
            rough: r.rough,
            improving: r.rough && self.improving(&span_key(r.id), helm_core::now_ms()),
        }
    }

    /// Whether the better answer to a card is on its way: one that was given up is paused.
    fn improving(&self, card: &str, now: i64) -> bool {
        let key = How::Better.key(card);
        self.queue.has(&key) && self.paused(&key, now).is_none()
    }

    fn deliver_span(&self, hub: Option<&str>, request: &str, answer: &EsSpanAnswer) {
        let Some(out) = self.phone_out() else { return };
        let body = match (&answer.text, &answer.reason) {
            (Some(t), _) => json!({ "text": t }),
            (None, why) => {
                json!({ "error": why.clone().unwrap_or_else(|| "Translating did not work.".into()) })
            }
        };
        let _ = out.span(hub, request, &body);
    }

    // ---- Running a job ----

    fn run(&self, work: Work) {
        match work {
            Work::Render(j) => self.run_render(j),
            Work::Span(j) => self.run_span(j),
            Work::Word(j) => self.run_word(j),
            Work::Lesson(j) => self.run_lesson(j),
        }
    }

    /// Whether a local chat is answering a turn: on a server that does not say what its slots
    /// are doing, a message translation never cuts in front of one.
    fn busy(&self) -> bool {
        self.db
            .snapshot(|tx| {
                tx.query_row(
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM chats
                         WHERE {} AND status IN ('starting', 'running', 'stopping'))",
                        helm_chats::local::uses_card_sql("provider")
                    ),
                    [],
                    |r| r.get::<_, bool>(0),
                )
            })
            .unwrap_or(false)
    }

    /// Whether the local server can take a job now: a free slot where the server says, else no
    /// local chat mid-turn (which a `card` does not wait for).
    fn standing(&self, route: &Value, card: bool) -> Standing {
        if *lock(&self.struck) > helm_core::now_ms() {
            return Standing::Busy;
        }
        let free = match self.translator.free_slots(route) {
            Some(idle) => idle > 0,
            None if !self.translator.reachable(route) => return Standing::Gone,
            None => card || !self.busy(),
        };
        if free {
            Standing::Free
        } else {
            Standing::Busy
        }
    }

    /// Wait until a local model can take a message, and answer the way to it, or why there is none.
    /// One that is not there is not waited for. `offline` says whether the offline translator can
    /// do it instead, looked at each time: then the wait is short.
    fn wait_model(&self, profile: &str, offline: impl Fn() -> bool) -> Result<Value, String> {
        let start = Instant::now();
        let route = self.route(profile)?;
        loop {
            match self.standing(&route, false) {
                Standing::Free => return Ok(route),
                Standing::Gone => return Err(NO_LOCAL_MODEL.into()),
                Standing::Busy => {}
            }
            let most = if offline() {
                self.cfg.grace
            } else {
                self.cfg.busy_max
            };
            let left = most.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err("The local model was busy.".into());
            }
            std::thread::sleep(self.cfg.busy_every.min(left));
        }
    }

    /// [`wait_model`](Self::wait_model) for work in the background: behind every message and card,
    /// and when `patient` also for a model that is not there yet.
    fn wait_behind(&self, profile: &str, patient: bool) -> Result<Value, String> {
        let start = Instant::now();
        loop {
            // Asked anew each time: another model may be on the card by now.
            let route = self.route(profile);
            let standing = match &route {
                Ok(_) if self.queue.wanted_waits() => Standing::Busy,
                Ok(r) => self.standing(r, false),
                Err(_) => Standing::Gone,
            };
            match standing {
                Standing::Free => return route,
                Standing::Gone if !patient => {
                    return Err(route.err().unwrap_or_else(|| NO_LOCAL_MODEL.into()))
                }
                _ => {}
            }
            let left = self.cfg.busy_max.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(route
                    .err()
                    .unwrap_or_else(|| "The local model was busy.".into()));
            }
            // A model that is not there is looked for less often.
            let pause = self.cfg.busy_every * if standing == Standing::Gone { 5 } else { 1 };
            std::thread::sleep(pause.min(left));
        }
    }

    /// Ask one model for a card's answer, within `limit`. A local one is first waited for, `wait` at
    /// most, when there is an offline translator: the card has its answer by then, or can have it.
    fn ask_model<T>(
        &self,
        profile: &str,
        route: Result<Value, String>,
        (limit, wait): (Limit, Duration),
        ask: &Value,
        take: &dyn Fn(&Value) -> Option<T>,
    ) -> Result<T, Refused> {
        let route = route.map_err(|e| (EsRenderState::Waiting, e))?;
        let claude = is_claude(&route);
        if !claude && self.offline_for(profile).is_some() {
            let start = Instant::now();
            while self.standing(&route, true) != Standing::Free {
                let left = wait.saturating_sub(start.elapsed());
                if left.is_zero() {
                    return Err((EsRenderState::Waiting, BUSY.into()));
                }
                std::thread::sleep(self.cfg.busy_every.min(left));
            }
        }
        let mut job = ask.clone();
        merge_route(&mut job, &route);
        job["timeoutMs"] = json!(limit.0);
        job["wholeMs"] = json!(limit.1);
        let answer = self.translator.run(&job).map_err(|e| {
            if !claude {
                self.strike(profile, &e);
            }
            (EsRenderState::Waiting, plain_failure(&e, claude).to_owned())
        })?;
        self.answered(&route);
        let none = if claude { CLAUDE_NO_ANSWER } else { NO_ANSWER };
        take(&answer).ok_or((EsRenderState::Failed, none.to_owned()))
    }

    /// The answer to a card's question, and whether it is the quick one. `take` reads a model's,
    /// `quick` makes the offline translator's, and `has_one` says whether the card has one by now.
    #[allow(clippy::too_many_arguments)]
    fn answer_card<T>(
        &self,
        how: How,
        profile: &str,
        chat_id: Option<&str>,
        ask: &Value,
        take: &dyn Fn(&Value) -> Option<T>,
        quick: &dyn Fn(&dyn Offline) -> Option<T>,
        has_one: &dyn Fn() -> bool,
    ) -> Result<(T, bool), Refused> {
        let quickly = || self.offline_for(profile).and_then(quick).map(|t| (t, true));
        let model = |route, limit, wait| {
            self.ask_model(profile, route, (limit, wait), ask, take)
                .map(|t| (t, false))
        };
        match how {
            How::Quick => quickly().ok_or((EsRenderState::Failed, NO_ANSWER.into())),
            How::Once => {
                let offline = self.offline_for(profile).is_some();
                let limit = if offline { ONCE } else { BETTER_LOCAL };
                model(self.route(profile), limit, Duration::ZERO).or_else(|e| quickly().ok_or(e))
            }
            How::Prepared => model(
                self.wait_behind(profile, true),
                BETTER_LOCAL,
                Duration::ZERO,
            ),
            How::Better => {
                let route = self.chat_route(profile, chat_id);
                let claude = route.as_ref().is_ok_and(is_claude);
                let limit = if claude { BETTER_CLAUDE } else { BETTER_LOCAL };
                model(route, limit, self.cfg.card_wait).or_else(|e| {
                    if has_one() {
                        return Err(e);
                    }
                    if let Some(made) = quickly() {
                        return Ok(made);
                    }
                    if claude && self.offline_for(profile).is_none() {
                        return model(self.route(profile), BETTER_LOCAL, Duration::ZERO)
                            .map_err(|_| e);
                    }
                    Err(e)
                })
            }
        }
    }

    fn run_span(&self, job: SpanJob) {
        let card = span_key(job.id);
        let row = || {
            self.db
                .snapshot(|tx| schema::span_get(tx, job.id, &job.profile))
                .ok()
                .flatten()
        };
        let has_one = || row().is_some_and(|r| r.state == "ready");
        // A quick answer is only made better; any other ends the asking.
        let done = row().is_none_or(|r| r.state == "ready" && !(r.rough && job.how == How::Better));
        if !done {
            let ask = json!({ "task": "span", "text": job.text, "to": job.to, "band": job.band });
            let made = self.answer_card(
                job.how,
                &job.profile,
                job.chat_id.as_deref(),
                &ask,
                &|v| v["text"].as_str().map(str::to_owned),
                &|o| Self::offline_text(o, &job.text, &job.to),
                &has_one,
            );
            let better = How::Better.key(&card);
            let given_up = |state, why: &str| {
                self.pause(&better, state, why, helm_core::now_ms(), PAUSE_MS);
            };
            match &made {
                Ok((text, rough)) => {
                    self.finish_span(job.id, EsRenderState::Ready, Some(text), None, *rough);
                    if job.how == How::Better {
                        if *rough {
                            given_up(EsRenderState::Waiting, NO_ANSWER);
                        } else {
                            self.unpause(&better);
                        }
                    }
                }
                // The better answer is still to come, or has failed and said so.
                Err(_) if job.how == How::Quick && self.queue.has(&better) => {}
                Err((state, why)) => {
                    let why = self.refusal(&job.profile, why);
                    self.finish_span(job.id, *state, None, Some(&why), false);
                    if job.how == How::Better {
                        given_up(*state, &why);
                    }
                }
            }
        }
        self.emit_span(job.id);
        if let (false, Some(r)) = (job.phones.is_empty(), row()) {
            let answer = self.span_answer(&r);
            for (hub, request) in &job.phones {
                self.deliver_span(hub.as_deref(), request, &answer);
            }
        }
    }

    fn finish_span(
        &self,
        id: i64,
        state: EsRenderState,
        text: Option<&str>,
        why: Option<&str>,
        rough: bool,
    ) {
        let state = match state {
            EsRenderState::Ready => "ready",
            other => state_name(&other),
        };
        let _ = self
            .db
            .write(|tx| schema::span_finish(tx, id, state, text, why, rough));
    }

    fn emit_span(&self, id: i64) {
        self.events
            .emit(AppEvent::new("spanish").with("what", "span").with("id", id));
    }

    /// Whether Spanish is still shown in one of these chats: work nobody asked for is left out
    /// once it was switched off while the job waited.
    fn still_on<'a>(&self, profile: &str, mut chats: impl Iterator<Item = &'a str>) -> bool {
        let now = helm_core::now_ms();
        chats.any(|c| self.active(profile, Some(c), now).active)
    }

    fn run_render(&self, job: RenderJob) {
        let now = helm_core::now_ms();
        let on_its_own = !job.asked && job.source == Source::Desktop && job.phones.is_empty();
        if on_its_own && !self.still_on(&job.profile, job.targets.iter().map(|(c, _)| c.as_str())) {
            // One that has a rendering keeps it: nothing to tell.
            if !job.rerender {
                self.emit_rendering(&job.targets);
            }
            return;
        }
        let key = render_key(&job.profile, job.kind, job.mode, &job.sha);
        let done = self.make_rendering(&job, now);
        match &done {
            Done::Ready(row) => {
                self.unpause(&key);
                // The local model's own goes behind it, once it can be asked.
                if row.rough {
                    self.enqueue(job.better(), Class::Rerender, now);
                }
            }
            // What was to be replaced stays as it is. One that only found no room, or no answer,
            // waits again; any other is asked for after a pause. The reader who asked for it is
            // told that it is over.
            Done::Failed(_) | Done::Paused(..) if job.rerender => {
                let (state, why, ms, tries) = match &done {
                    Done::Paused(EsRenderState::Waiting, why) => {
                        (EsRenderState::Waiting, why, PAUSE_MS, 1)
                    }
                    Done::Paused(state, why) if unanswered(why) => {
                        (*state, why, PAUSE_MS, UNANSWERED_TRIES)
                    }
                    Done::Paused(state, why) => (*state, why, PAUSE_MS, MAX_TRIES),
                    Done::Failed(why) => (EsRenderState::Failed, why, FAILED_RETRY_MS, MAX_TRIES),
                    Done::Ready(_) => return,
                };
                let tries = job.tries + tries;
                if !job.again && tries < MAX_TRIES {
                    self.enqueue(RenderJob { tries, ..job }, Class::Rerender, now);
                    return;
                }
                self.pause(&key, state, why, helm_core::now_ms(), ms);
                if job.again {
                    self.emit_rendering(&job.targets);
                }
                return;
            }
            Done::Failed(_) => {}
            Done::Paused(state, why) => self.pause(&key, *state, why, now, PAUSE_MS),
        }
        self.emit_rendering(&job.targets);
        if let Done::Ready(row) = &done {
            for (hub, phone_id) in &job.phones {
                self.deliver_phone(&job.profile, hub.as_deref(), phone_id, row);
            }
            // The marked words of it get their in-sentence answers prepared behind this job. A rough
            // one is about to be replaced, words and all.
            if self.cfg.prepare && !row.rough {
                let english = (job.kind == Kind::Reply).then_some(job.text.as_str());
                self.prepare_words(&job.profile, job.chat_id.as_deref(), row, english, now);
            }
        }
    }

    /// Make the rendering a job asks for, or find that it already exists.
    fn make_rendering(&self, job: &RenderJob, now: i64) -> Done {
        let snap = match self.fresh_snapshot(&job.profile, now) {
            Ok(s) => s,
            Err(e) => return Done::Paused(EsRenderState::Failed, e),
        };
        if !job.again {
            if let Some(r) = &self.stored(job) {
                let good = r.version == snap.version && !r.rough;
                if r.ready && (good || !job.rerender) {
                    return Done::Ready(Box::new(r.clone()));
                }
                if !r.ready && r.version == snap.version && now - r.created_at < FAILED_RETRY_MS {
                    return Done::Failed(r.reason.clone().unwrap_or_default());
                }
            }
        }
        // The offline translator stands in only where there is nothing better to keep showing, and
        // never for the reader's own Spanish: it cannot see a mistake.
        let stands_in = !job.rerender
            && job.mode != EsMode::OwnSpanish
            && !self.has_good(&job.profile, job.kind, job.mode, &job.sha);
        // Looked for when it is needed: it may have arrived during the wait.
        let offline = || stands_in.then(|| self.offline_for(&job.profile)).flatten();
        let rough = || {
            let row = self.rough_text(job, &snap, offline()?, now)?;
            self.keep(&row);
            Some(Done::Ready(Box::new(row)))
        };
        let route = if job.rerender || job.mode == EsMode::OwnSpanish {
            // Nobody waits for a newer one. What the reader asked for, or has no answer to yet,
            // is told at once that there is no model.
            self.wait_behind(&job.profile, job.rerender && !job.again)
        } else {
            self.wait_model(&job.profile, || offline().is_some())
        };
        // Another worker may have made it during the wait.
        if !job.again {
            let made = self
                .stored(job)
                .filter(|r| r.ready && !r.rough && r.version == snap.version);
            if let Some(r) = made {
                return Done::Ready(Box::new(r));
            }
        }
        let route = match route {
            Ok(r) => r,
            Err(why) => {
                return rough().unwrap_or_else(|| {
                    let why = self.refusal(&job.profile, &why);
                    Done::Paused(EsRenderState::Waiting, why)
                })
            }
        };
        let first_time = !self
            .db
            .snapshot(|tx| schema::ever_rendered(tx, &job.profile, job.kind.as_str(), &job.sha))
            .unwrap_or(true);
        let made = if job.mode == EsMode::OwnSpanish {
            self.check_text(job, &snap, &route, first_time, now)
        } else {
            self.render_text(job, &snap, &route, first_time, now)
        };
        match made {
            Err(done) => {
                if let Done::Paused(_, why) = &done {
                    self.strike(&job.profile, why);
                }
                if let Some(stand_in) = rough() {
                    return stand_in;
                }
                // What a newer one was to replace stays as it is.
                if let (Done::Failed(why), false) = (&done, job.rerender) {
                    self.store_failure(job, &snap, why, now);
                }
                done
            }
            Ok(row) => {
                self.keep(&row);
                Done::Ready(Box::new(row))
            }
        }
    }

    /// The rendering a job is to make, as it is stored now.
    fn stored(&self, job: &RenderJob) -> Option<Row> {
        self.db
            .snapshot(|tx| schema::find(tx, &job.profile, job.kind.as_str(), job.mode, &job.sha))
            .ok()
            .flatten()
    }

    fn keep(&self, row: &Row) {
        if let Err(e) = self.db.write(|tx| schema::put(tx, row)) {
            log::warn!("a Spanish rendering could not be kept: {e}");
        }
    }

    /// The offline translator's rendering of a message: all of it, for it cannot make a summary,
    /// and not pitched at anyone. `None` when it did not come out whole.
    fn rough_text(
        &self,
        job: &RenderJob,
        snap: &Snapshot,
        offline: &dyn Offline,
        now: i64,
    ) -> Option<Row> {
        if job.text.chars().count() > plan::MAX_FULL_CHARS {
            return None;
        }
        let protected = protect(&job.text);
        let answer = offline.translate(&protected.text, "es", None);
        let spanish = match &answer {
            Ok(v) => v.get("text").and_then(Value::as_str)?.trim().to_owned(),
            Err(e) => {
                log::warn!("the offline translator could not do a message: {e}");
                return None;
            }
        };
        let whole = !spanish.is_empty()
            && protect::restore(&spanish, &protected.spans, false).is_ok()
            && !check::adds_markup(&spanish, &protected.text);
        if !whole {
            return None;
        }
        let mode = match job.mode {
            EsMode::Summary => EsMode::Full,
            m => m,
        };
        Some(Row {
            mode,
            kept: kept_words(&protected.text, &spanish),
            spanish,
            spans: protected.spans,
            rough: true,
            ..self.blank_row(job, snap, now)
        })
    }

    fn store_failure(&self, job: &RenderJob, snap: &Snapshot, why: &str, now: i64) {
        let row = self.blank_row(job, snap, now);
        let row = Row {
            ready: false,
            reason: Some(why.to_owned()),
            ..row
        };
        let _ = self.db.write(|tx| schema::put(tx, &row));
    }

    fn blank_row(&self, job: &RenderJob, snap: &Snapshot, now: i64) -> Row {
        Row {
            id: 0,
            profile: job.profile.clone(),
            kind: job.kind.as_str().to_owned(),
            mode: job.mode,
            sha: job.sha.clone(),
            version: snap.version,
            band: snap.band.as_str().to_owned(),
            ready: true,
            spanish: String::new(),
            words: Vec::new(),
            spans: Vec::new(),
            kept: Vec::new(),
            fixes: Vec::new(),
            grammar: Vec::new(),
            check: None,
            reason: None,
            chat_id: job.chat_id.clone(),
            message_id: job.message_id,
            created_at: now,
            rough: false,
        }
    }

    /// One call to the translator for a piece of a message.
    fn ask_render(
        &self,
        job: &RenderJob,
        snap: &Snapshot,
        route: &Value,
        aim: Aim,
        text: &str,
        feedback: Option<&Value>,
    ) -> Result<(String, Vec<Glossed>), String> {
        let mut v = json!({
            "task": "render",
            "mode": helper_mode(job.mode),
            "text": text,
            "band": snap.band.as_str(),
            "bandWords": snap.band_words,
            "dialectRules": snap.dialect.rules(),
            "coveragePct": (aim.coverage * 100.0).round() as u32,
            "grammar": snap.grammar,
            "nextGrammar": snap.next_grammar,
            "known": snap.known,
            "targets": snap
                .targets
                .iter()
                .map(|t| json!({ "lemma": t.lemma, "gloss": t.gloss }))
                .collect::<Vec<_>>(),
        });
        if let Some(f) = feedback {
            v["feedback"] = f.clone();
        }
        merge_route(&mut v, route);
        let answer = self.translator.run(&v)?;
        self.answered(route);
        let spanish = answer
            .get("spanish")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("The translator gave no Spanish.")?
            .to_owned();
        let words: Vec<Glossed> = answer
            .get("words")
            .and_then(|w| serde_json::from_value(w.clone()).ok())
            .unwrap_or_default();
        Ok((spanish, words))
    }

    /// A reply or his English message put into Spanish: one try, and one more when
    /// its placeholders were broken. Never one for easier words: asked for those, a model swaps
    /// the meaning for them ("the parcel" became "the thing"), so a hard but true text stays.
    fn render_text(
        &self,
        job: &RenderJob,
        snap: &Snapshot,
        route: &Value,
        first_time: bool,
        now: i64,
    ) -> Result<Row, Done> {
        let protected = protect(&job.text);
        let en_words = plan::word_count(&protected.text).max(1);
        let aim = Aim {
            coverage: snap.coverage,
            max_new: snap.max_new(en_words),
        };
        let allow_missing = job.mode == EsMode::Summary;
        let pieces: Vec<String> = if job.mode == EsMode::Summary {
            vec![plan::clip(&protected.text, plan::SUMMARY_SOURCE_CHARS)]
        } else if protected.text.chars().count() > plan::CHUNK_CHARS {
            plan::chunks(&protected.text, plan::CHUNK_CHARS)
        } else {
            vec![protected.text.clone()]
        };

        struct Attempt {
            spanish: String,
            glossed: Vec<Glossed>,
            analysis: Analysis,
        }
        let mut attempts: Vec<(Verdict, Attempt)> = Vec::new();
        let mut feedback: Option<Value> = None;
        for _ in 0..2 {
            let mut spanish: Vec<String> = Vec::new();
            let mut glossed: Vec<Glossed> = Vec::new();
            let mut failure: Option<String> = None;
            for piece in &pieces {
                match self.ask_render(job, snap, route, aim, piece, feedback.as_ref()) {
                    Ok((s, g)) => {
                        spanish.push(s);
                        glossed.extend(g);
                    }
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
            if let Some(e) = failure {
                if attempts.is_empty() {
                    return Err(Done::Paused(EsRenderState::Failed, e));
                }
                break;
            }
            let spanish = spanish.join("\n\n");
            let analysis = self
                .learner
                .analyse(&job.profile, &spanish, &protected.text, &glossed, now)
                .map_err(|e| Done::Paused(EsRenderState::Failed, e))?;
            let placeholders_ok = protect::restore(&spanish, &protected.spans, allow_missing)
                .is_ok()
                && !check::adds_markup(&spanish, &protected.text);
            let ratio = (job.mode != EsMode::Summary)
                .then(|| plan::word_count(&spanish) as f32 / en_words as f32);
            let verdict = check::judge(
                Facts {
                    placeholders_ok,
                    known: analysis.known_share,
                    new: analysis.new_lemmas.len() as u32,
                    length_ratio: ratio,
                },
                aim,
            );
            attempts.push((
                verdict,
                Attempt {
                    spanish,
                    glossed,
                    analysis,
                },
            ));
            if placeholders_ok || pieces.len() > 1 {
                break;
            }
            // It is told what went wrong, so it is not asked the same again.
            feedback = Some(json!({ "placeholders": true }));
        }
        let verdicts: Vec<Verdict> = attempts.iter().map(|(v, _)| *v).collect();
        let Some(i) = check::choose(&verdicts) else {
            return Err(Done::Failed(LOST.into()));
        };
        let (verdict, kept_attempt) = attempts.swap_remove(i);
        self.learner
            .note_targets(&job.profile, &snap.targets, &kept_attempt.analysis, now);
        if job.kind == Kind::Own && job.lang == Lang::Mixed && first_time {
            self.score_mixed(job, &kept_attempt.analysis, now);
        }
        let kept = kept_words(&protected.text, &kept_attempt.spanish);
        Ok(Row {
            spanish: kept_attempt.spanish,
            words: kept_attempt.glossed,
            spans: protected.spans,
            kept,
            check: Some(EsCheck {
                known: verdict.known,
                new: verdict.new,
                attempts: verdicts.len() as u32,
                passed: verdict.passed,
            }),
            ..self.blank_row(job, snap, now)
        })
    }

    /// His message mixed Spanish and English: the Spanish words of it that the rendering also
    /// uses count as written correctly. Nothing else of it is scored.
    fn score_mixed(&self, job: &RenderJob, analysis: &Analysis, now: i64) {
        let Ok(lex) = self.learner.lexicon() else {
            return;
        };
        let used: HashSet<&str> = analysis.tokens.iter().map(|t| t.lemma.as_str()).collect();
        let mut ok: Vec<String> = Vec::new();
        for t in tokenize(&job.text) {
            if lex.knows(t.text) && !lex.is_english_common(t.text) {
                let lemma = lex.lemmatize(t.text).lemma;
                if used.contains(lemma.as_str()) && !ok.contains(&lemma) {
                    ok.push(lemma);
                }
            }
        }
        if ok.is_empty() {
            return;
        }
        let w = Writing {
            chat_id: job.chat_id.clone(),
            message_id: job.message_id,
            ok,
            wrong: Vec::new(),
            grammar: Vec::new(),
            words: 0,
            sentences: 0,
            source: job.source,
        };
        if let Err(e) = self.learner.record_writing(&job.profile, &w, now) {
            log::warn!("his Spanish could not be scored: {e}");
        }
    }

    /// His own Spanish: fix the accents and the mistakes, and score what he wrote.
    fn check_text(
        &self,
        job: &RenderJob,
        snap: &Snapshot,
        route: &Value,
        first_time: bool,
        now: i64,
    ) -> Result<Row, Done> {
        let protected = protect(&job.text);
        let mut v = json!({ "task": "check", "text": protected.text });
        merge_route(&mut v, route);
        let answer = self
            .translator
            .run(&v)
            .map_err(|e| Done::Paused(EsRenderState::Failed, e))?;
        let fixed = answer
            .get("fixed")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Done::Paused(
                    EsRenderState::Failed,
                    "The translator gave no answer.".into(),
                )
            })?
            .to_owned();
        if protect::restore(&fixed, &protected.spans, false).is_err() {
            return Err(Done::Failed(LOST.into()));
        }
        #[derive(serde::Deserialize)]
        struct Checked {
            written: String,
            lemma: String,
            ok: bool,
            #[serde(default)]
            correct: String,
        }
        let checked: Vec<Checked> = answer
            .get("words")
            .and_then(|w| serde_json::from_value(w.clone()).ok())
            .unwrap_or_default();
        let grammar: Vec<String> = answer
            .get("grammar")
            .and_then(|g| serde_json::from_value(g.clone()).ok())
            .unwrap_or_default();
        let mut ok: Vec<String> = Vec::new();
        let mut wrong: Vec<String> = Vec::new();
        let mut fixes: Vec<EsFix> = Vec::new();
        let mut glossed: Vec<Glossed> = Vec::new();
        for w in &checked {
            // A word that differs from the right one only by accents counts as right.
            let right = w.ok || w.correct.trim().is_empty() || fold(&w.written) == fold(&w.correct);
            let lemma = w.lemma.trim().to_lowercase();
            if right {
                if !lemma.is_empty() && !ok.contains(&lemma) {
                    ok.push(lemma.clone());
                }
            } else {
                let l = self.learner.lemmatize(w.correct.trim()).lemma;
                if !wrong.contains(&l) {
                    wrong.push(l);
                }
                fixes.push(EsFix {
                    written: w.written.clone(),
                    fixed: w.correct.trim().to_owned(),
                });
            }
            glossed.push(Glossed {
                surface: if right {
                    w.written.clone()
                } else {
                    w.correct.trim().to_owned()
                },
                lemma,
                gloss: None,
            });
        }
        if first_time {
            let words = tokenize(&protected.text).len() as u32;
            let sentences = protected
                .text
                .split(['.', '!', '?', '…', '\n'])
                .filter(|s| !tokenize(s).is_empty())
                .count() as u32;
            let w = Writing {
                chat_id: job.chat_id.clone(),
                message_id: job.message_id,
                ok,
                wrong,
                grammar: grammar.clone(),
                words,
                sentences: sentences.max(1),
                source: job.source,
            };
            if let Err(e) = self.learner.record_writing(&job.profile, &w, now) {
                log::warn!("his Spanish could not be scored: {e}");
            }
        }
        Ok(Row {
            spanish: fixed,
            words: glossed,
            spans: protected.spans,
            fixes,
            grammar,
            ..self.blank_row(job, snap, now)
        })
    }

    // ---- The phone ----

    fn hub_person_of(&self, conn: &Connection, profile: &str) -> Option<Option<String>> {
        let p = helm_profiles::store::get(conn, profile).ok().flatten()?;
        match p.hub_person_id {
            Some(id) => Some(Some(id)),
            None => p.is_home.then_some(None),
        }
    }

    /// The layer's answer for a person changed: tell the phone.
    fn state_changed(&self, profile: &str) {
        self.fetch_offline(profile);
        let Some(out) = self.phone_out() else { return };
        let now = helm_core::now_ms();
        let hub = self
            .db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(self.hub_person_of(tx, profile)))
            .ok()
            .flatten();
        let Some(hub) = hub else { return };
        let a = self.active(profile, None, now);
        let _ = out.state(hub.as_deref(), a.active && a.phone, a.until);
    }

    pub(crate) fn profile_of(&self, hub_person: Option<&str>) -> String {
        self.db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(self.learner.person_profile(tx, hub_person)))
            .unwrap_or_default()
    }

    pub(crate) fn phone_state_now(&self, hub_person: Option<&str>) {
        let Some(out) = self.phone_out() else { return };
        let profile = self.profile_of(hub_person);
        let now = helm_core::now_ms();
        let a = self.active(&profile, None, now);
        let shown = a.active && a.phone;
        if !out.state(hub_person, shown, a.until) || !shown {
            return;
        }
        // The line was down: send what the phone has not had.
        let unsent = self
            .db
            .snapshot(|tx| schema::phone_unsent(tx, &profile, PHONE_RESEND))
            .unwrap_or_default();
        for (phone_id, p) in unsent {
            let row = self
                .db
                .snapshot(|tx| schema::find_ready(tx, &profile, &p.kind, &p.sha))
                .ok()
                .flatten();
            if let Some(row) = row {
                self.deliver_phone(&profile, hub_person, &phone_id, &row);
            }
        }
    }

    pub(crate) fn note_phone_message(
        &self,
        hub_person: Option<&str>,
        phone_id: &str,
        kind: Kind,
        chat_id: Option<&str>,
        message_id: Option<i64>,
        text: &str,
    ) {
        if self.phone_out().is_none() || phone_id.is_empty() {
            return;
        }
        let profile = self.profile_of(hub_person);
        let now = helm_core::now_ms();
        let a = self.active(&profile, chat_id, now);
        if !(a.active && a.phone) {
            return;
        }
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let lang = match kind {
            Kind::Own => self.learner.detect_language(text),
            Kind::Reply => Lang::English,
        };
        let long_replies = self
            .db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(settings::load(tx, &profile).long_replies))
            .unwrap_or(LongReplies::Summary);
        let Some(plan) = plan::plan(kind, text, lang, long_replies, false) else {
            return;
        };
        // A chat that is not here cannot hold the row; the phone message still has its own.
        let chat_here = chat_id.filter(|c| self.chat_exists(c));
        let noted = self.db.write(|tx| {
            schema::phone_note(
                tx,
                &profile,
                phone_id,
                kind.as_str(),
                &plan.sha,
                chat_here,
                message_id,
            )
        });
        if let Err(e) = noted {
            log::warn!("a phone message could not be noted: {e}");
            return;
        }
        let mut job = RenderJob {
            profile: profile.clone(),
            kind,
            mode: plan.mode,
            text: plan.text.clone(),
            sha: plan.sha.clone(),
            lang,
            again: false,
            rerender: false,
            asked: true,
            tries: 0,
            chat_id: chat_here.map(str::to_owned),
            message_id,
            source: Source::Phone,
            targets: Vec::new(),
            phones: vec![(hub_person.map(str::to_owned), phone_id.to_owned())],
        };
        if let (Some(c), Some(m)) = (chat_here, message_id) {
            job.targets.push((c.to_owned(), m));
        }
        let class = if job.mode == EsMode::OwnSpanish {
            Class::Check
        } else {
            Class::Phone
        };
        self.enqueue(job, class, now);
    }

    fn chat_exists(&self, chat_id: &str) -> bool {
        self.db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM chats WHERE id = ?1)",
                    [chat_id],
                    |r| r.get::<_, bool>(0),
                )
            })
            .unwrap_or(false)
    }

    /// Send the phone a rendering, once.
    fn deliver_phone(&self, profile: &str, hub: Option<&str>, phone_id: &str, row: &Row) {
        let Some(out) = self.phone_out() else { return };
        let noted = self
            .db
            .snapshot(|tx| schema::phone_get(tx, profile, phone_id))
            .ok()
            .flatten();
        if noted.is_some_and(|n| n.sent_version == Some(row.version)) {
            return;
        }
        let now = helm_core::now_ms();
        let Some(frame) = self.phone_frame(profile, row, now) else {
            return;
        };
        // A rough one is not the last word: the better one is still to be sent.
        if out.rendering(hub, phone_id, &frame) && !row.rough {
            let _ = self
                .db
                .write(|tx| schema::phone_sent(tx, profile, phone_id, row.version));
        }
    }

    fn phone_frame(&self, profile: &str, row: &Row, now: i64) -> Option<Value> {
        let analysis = self.analyse_row(profile, row, now).ok()?;
        let spanish =
            protect::restore(&row.spanish, &row.spans, row.mode == EsMode::Summary).ok()?;
        let spanish: String = spanish.chars().take(PHONE_MAX_CHARS).collect();
        let words: Vec<Value> = words_of(&analysis)
            .into_iter()
            .take(PHONE_MAX_WORDS)
            .map(|w| json!({ "s": w.surface, "l": w.lemma, "g": w.gloss, "w": w.strength }))
            .collect();
        Some(json!({
            "mode": row.mode.as_str(),
            "spanish": spanish,
            "words": words,
            "fixes": row.fixes.iter().map(|f| json!({ "written": f.written, "fixed": f.fixed })).collect::<Vec<_>>(),
            "version": row.version,
        }))
    }

    /// What the phone reports: for each message it showed, whether it was seen, which words were
    /// tapped and which parts selected.
    pub(crate) fn phone_events(&self, hub_person: Option<&str>, events: &[Value]) {
        let profile = self.profile_of(hub_person);
        for ev in events.iter().take(50) {
            let Some(id) = ev.get("id").and_then(Value::as_str) else {
                continue;
            };
            let strings = |name: &str, cap: usize| -> Vec<String> {
                ev.get(name)
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .take(cap)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let seen = ev.get("seen").and_then(Value::as_bool).unwrap_or(false);
            let (taps, spans) = (strings("taps", 50), strings("spans", 20));
            let found = self
                .db
                .snapshot(|tx| {
                    let Some(p) = schema::phone_get(tx, &profile, id)? else {
                        return Ok(None);
                    };
                    let row = schema::find_ready(tx, &profile, &p.kind, &p.sha)?;
                    Ok::<_, rusqlite::Error>(row.map(|r| (p, r)))
                })
                .ok()
                .flatten();
            let Some((p, row)) = found else { continue };
            if let Err(e) = self.record_for_row(
                &profile,
                &row,
                p.chat_id.clone(),
                p.message_id,
                seen,
                &taps,
                &spans,
                Source::Phone,
            ) {
                log::warn!("a phone event could not be recorded: {e}");
            }
        }
    }

    pub(crate) fn phone_span(&self, hub_person: Option<&str>, request: &str, text: &str, to: &str) {
        let profile = self.profile_of(hub_person);
        let target = Some((hub_person.map(str::to_owned), request.to_owned()));
        if let Err(e) = self.span(&profile, text, to, None, target) {
            self.deliver_span(
                hub_person,
                request,
                &EsSpanAnswer {
                    id: 0,
                    state: EsRenderState::Failed,
                    text: None,
                    reason: Some(e),
                    rough: false,
                    improving: false,
                },
            );
        }
    }

    // ---- What the reader types ----

    /// What the reader typed in Spanish, put into English for the agent by the chat's own model. The
    /// text itself is not touched: it stays what they typed. Waits for the model, so never call it
    /// under a lock.
    pub fn to_english(&self, profile: &str, chat_id: &str, text: &str) -> EsEnglish {
        let as_it_is = EsEnglish::default();
        // A picture chat draws from any language, and a chat that is not here is not this one's to read.
        let reads = self
            .chat_model(chat_id)
            .is_some_and(|(p, _)| p.as_deref() != Some(PICTURE_PROVIDER));
        if !reads
            || !self
                .active(profile, Some(chat_id), helm_core::now_ms())
                .active
        {
            return as_it_is;
        }
        // A command in front is for the program, not for the reader's Spanish.
        let text = text.trim();
        let (command, said) = match text.split_once(char::is_whitespace) {
            Some((c, rest)) if c.starts_with('/') => text.split_at(text.len() - rest.len()),
            _ if text.starts_with('/') => return as_it_is,
            _ => ("", text),
        };
        let lang = self.learner.detect_language(said);
        let protected = protect(said);
        if !self.learner.meant_as_spanish(&protected.text) {
            return as_it_is;
        }
        let answer = |english: String, rough| {
            let same = english.trim() == said.trim();
            EsEnglish {
                english: (!same).then(|| format!("{command}{english}")),
                rough: rough && !same,
                failed: false,
            }
        };
        let asked = self.chat_route(profile, Some(chat_id)).and_then(|route| {
            if !is_claude(&route) && self.standing(&route, true) == Standing::Gone {
                return Err(NO_LOCAL_MODEL.into());
            }
            let mut job = json!({ "task": "english", "text": protected.text });
            merge_route(&mut job, &route);
            job["timeoutMs"] = json!(TYPED.0);
            job["wholeMs"] = json!(TYPED.1);
            let answer = self.translator.run(&job)?;
            self.answered(&route);
            let english = answer["text"].as_str().unwrap_or("").trim();
            if english.is_empty() {
                return Err("there was no English".into());
            }
            protect::restore(english, &protected.spans, false)
                .map_err(|_| "a part of the message was lost".to_owned())
        });
        match asked {
            Ok(english) => answer(english, false),
            Err(e) => {
                log::warn!("what the reader typed could not be put into English: {e}");
                // The offline translator reads a mix of two languages as one, and spoils it.
                (lang == Lang::Spanish)
                    .then(|| self.offline_for(profile))
                    .flatten()
                    .and_then(|o| Self::offline_text(o, said, "en"))
                    .map(|english| answer(english, true))
                    .unwrap_or(EsEnglish {
                        failed: true,
                        ..as_it_is
                    })
            }
        }
    }

    // ---- The word card ----

    /// What the asked-about words mean in one sentence: the stored entries when every word is there,
    /// so a hover is then instant, else `pending`. Words with no entry are asked of the offline
    /// translator, and those without a model's own of the model of the chat. Never waits for either.
    pub fn word_meaning(
        &self,
        profile: &str,
        sentence: &str,
        words: &[String],
        english: Option<&str>,
        chat_id: Option<&str>,
    ) -> Result<EsWordMeaning, String> {
        let text = sentence.trim();
        if text.is_empty() || words.is_empty() {
            return Err("There is no sentence and words to ask about.".into());
        }
        if text.chars().count() > MAX_SENTENCE_CHARS {
            return Err("That sentence is too long to ask about.".into());
        }
        let now = helm_core::now_ms();
        let sha = plan::sha_of(text);
        let card = word_key(&sha);
        let stored = self.stored_units(&sha);
        let unanswered = unanswered_words(words, &stored);
        let missing = missing_words(words, &stored);
        let can_ask = |how: How| {
            let key = how.key(&card);
            !self.queue.has(&key) && self.paused(&key, now).is_none()
        };
        let push = |how: How, words: Vec<String>| {
            self.push_word(WordJob {
                how,
                profile: profile.to_owned(),
                sha: sha.clone(),
                sentence: text.to_owned(),
                english: english.map(str::to_owned),
                words,
                chat_id: chat_id.map(str::to_owned),
            });
        };
        if !unanswered.is_empty() && can_ask(How::Quick) && self.offline_for(profile).is_some() {
            push(How::Quick, unanswered.clone());
        }
        if !missing.is_empty() && can_ask(How::Better) {
            push(How::Better, missing.clone());
        }
        let improving = !missing.is_empty() && self.improving(&card, now);
        let refused = self.paused(&How::Better.key(&card), now);
        let (state, reason) = match refused {
            _ if unanswered.is_empty() => (EsRenderState::Ready, None),
            Some((state, why)) if !improving && !self.queue.has(&How::Quick.key(&card)) => {
                (state, Some(why))
            }
            _ => (EsRenderState::Pending, None),
        };
        Ok(EsWordMeaning {
            sha,
            state,
            reason,
            units: stored,
            improving,
        })
    }

    /// "Try again" on a card: drop the pauses a refusal left, so the sentence is asked about again.
    pub fn unpause_word(&self, card: &str) {
        self.unpause(&How::Quick.key(card));
        self.unpause(&How::Better.key(card));
    }

    fn stored_units(&self, sha: &str) -> Vec<EsWordUnit> {
        self.db
            .snapshot(|tx| schema::word_find(tx, sha))
            .ok()
            .flatten()
            .map(|(r, _)| serde_json::from_str(&r).unwrap_or_default())
            .unwrap_or_default()
    }

    fn push_word(&self, job: WordJob) {
        let (key, class) = (job.how.key(&word_key(&job.sha)), job.how.class(Class::Word));
        self.push(key, class, Work::Word(job), helm_core::now_ms());
    }

    fn emit_word(&self, sha: &str) {
        self.events.emit(
            AppEvent::new("spanish")
                .with("what", "word")
                .with("sha", sha),
        );
    }

    fn run_word(&self, job: WordJob) {
        let card = word_key(&job.sha);
        let key = job.how.key(&card);
        // What is still to be answered: another job may have been here since this one was queued.
        let left = || {
            let stored = self.stored_units(&job.sha);
            if job.how == How::Quick {
                unanswered_words(&job.words, &stored)
            } else {
                missing_words(&job.words, &stored)
            }
        };
        let words = left();
        // Prepared answers are made for nobody in particular: not once the view was switched off.
        let off = || {
            job.how == How::Prepared
                && job
                    .chat_id
                    .as_deref()
                    .is_some_and(|c| !self.still_on(&job.profile, std::iter::once(c)))
        };
        if words.is_empty() || off() {
            if job.how == How::Better {
                self.emit_word(&job.sha);
            }
            return;
        }
        let mut ask = json!({
            "task": "word",
            "text": job.sentence,
            "sentence": job.sentence,
            "words": words,
        });
        if let Some(en) = &job.english {
            ask["english"] = json!(en);
        }
        let made = self.answer_card(
            job.how,
            &job.profile,
            job.chat_id.as_deref(),
            &ask,
            &|v| {
                let units: Vec<EsWordUnit> = serde_json::from_value(v["words"].clone()).ok()?;
                (!units.is_empty()).then_some(units)
            },
            &|o| {
                let units = rough_units(o, &job.sentence, &words);
                (!units.is_empty()).then_some(units)
            },
            &|| unanswered_words(&words, &self.stored_units(&job.sha)).is_empty(),
        );
        let (state, why) = match made {
            Ok((units, _)) => {
                self.keep_units(&job, units);
                (EsRenderState::Failed, NO_ANSWER.to_owned())
            }
            // A prepared answer nobody waits for leaves no refusal behind.
            Err(_) if job.how == How::Prepared => return,
            Err((state, why)) => (state, self.refusal(&job.profile, &why)),
        };
        // An open card asks again each time it looks: what did not come is left alone for a while.
        // Said before the card is told, or it would be asked for once more at once.
        if left().is_empty() {
            self.unpause(&key);
        } else if job.how != How::Prepared {
            self.pause(&key, state, &why, helm_core::now_ms(), PAUSE_MS);
        }
        self.emit_word(&job.sha);
    }

    /// Store word answers, read and written in one go: another job may hold entries of this
    /// sentence. A quick one never takes the place of another.
    fn keep_units(&self, job: &WordJob, units: Vec<EsWordUnit>) {
        let _ = self.db.write(|tx| {
            let mut all: Vec<EsWordUnit> = schema::word_find(tx, &job.sha)?
                .map(|(r, _)| serde_json::from_str(&r).unwrap_or_default())
                .unwrap_or_default();
            for u in units {
                match all.iter_mut().find(|s| same_word(&s.key, &u.key)) {
                    Some(s) if s.rough && !u.rough => *s = u,
                    Some(_) => {}
                    None => all.push(u),
                }
            }
            let kept = serde_json::to_string(&all).unwrap_or_default();
            schema::word_put(
                tx,
                &job.sha,
                &kept,
                job.chat_id.as_deref(),
                helm_core::now_ms(),
            )
        });
    }

    /// The marked words of a finished translation get their in-sentence answers prepared, one call
    /// per sentence, behind everything else in the line: a hover is then instant. A sentence already stored is not
    /// asked about again.
    fn prepare_words(
        &self,
        profile: &str,
        chat_id: Option<&str>,
        row: &Row,
        english: Option<&str>,
        now: i64,
    ) {
        let analysis = match self.analyse_row(profile, row, now) {
            Ok(a) => a,
            Err(_) => return,
        };
        let words = words_of(&analysis);
        if words.is_empty() {
            return;
        }
        let mut made = 0;
        for sentence in split_sentences(&row.spanish) {
            if made >= MAX_PREPARED_SENTENCES {
                return;
            }
            let tokens: Vec<String> = tokenize(&sentence)
                .iter()
                .map(|t| t.text.to_lowercase())
                .collect();
            let asked: Vec<String> = words
                .iter()
                .filter(|w| tokens.contains(&w.key))
                .map(|w| w.surface.clone())
                .collect();
            if asked.is_empty() {
                continue;
            }
            let sha = plan::sha_of(&sentence);
            let missing = missing_words(&asked, &self.stored_units(&sha));
            if missing.is_empty() {
                continue;
            }
            made += 1;
            self.push_word(WordJob {
                how: How::Prepared,
                profile: profile.to_owned(),
                sha,
                sentence,
                english: english.map(str::to_owned),
                words: missing,
                chat_id: chat_id.map(str::to_owned),
            });
        }
    }

    // ---- The lesson ("Learn more") ----

    /// The lesson about a selection: the stored one at once when it is ready, `pending` while it
    /// is being made, and a `spanish` event (what `lesson`) says when each part of it arrives.
    /// Never waits on a model: the dialog is open and waiting on it, so it goes ahead of the
    /// queued message translations. `again` is "Make it again": the stored lesson is left behind
    /// and it is all made anew.
    pub fn lesson(
        &self,
        profile: &str,
        selection: &str,
        sentence: Option<&str>,
        english: Option<&str>,
        again: bool,
        chat_id: Option<&str>,
    ) -> Result<EsLessonAnswer, String> {
        let selection = selection.trim();
        let n = selection.chars().count();
        if n == 0 || n > lesson::MAX_SELECTION_CHARS {
            return Err(format!(
                "A selection is 1 to {} characters.",
                lesson::MAX_SELECTION_CHARS
            ));
        }
        let sentence = sentence.map(str::trim).filter(|s| !s.is_empty());
        if let Some(s) = sentence {
            if s.chars().count() > MAX_SENTENCE_CHARS {
                return Err("That sentence is too long to ask about.".into());
            }
        }
        let english = english.map(str::trim).filter(|s| !s.is_empty());
        let now = helm_core::now_ms();
        let text_sha = plan::sha_of(selection);
        let sentence_sha = plan::sha_of(sentence.unwrap_or(""));
        let found = self
            .db
            .snapshot(|tx| schema::lesson_find(tx, profile, &text_sha, &sentence_sha))
            .map_err(|e| e.to_string())?;
        if let Some(r) = &found {
            // A ready lesson is answered at once; a refusal is kept for a while, and "Make it
            // again" is the way past it.
            if r.state == "ready" && !again {
                return self.lesson_answer(r);
            }
            if r.state == "failed" && !again && now - r.updated_at < FAILED_RETRY_MS {
                return self.lesson_answer(r);
            }
        }
        let key = lesson_key(&text_sha, &sentence_sha);
        // A pending row whose job never came back (the line was lost with the app) is asked again
        // after a while; one in the line or running is answered with what it is.
        let running = self.queue.has(&key);
        let lost = found.as_ref().is_some_and(|r| {
            r.state == "pending" && !running && now - r.updated_at > SPAN_STALE_MS
        });
        let in_flight = found
            .as_ref()
            .is_some_and(|r| matches!(r.state.as_str(), "pending" | "waiting"))
            && !again
            && !lost;
        if let (Some(r), true) = (&found, in_flight) {
            return self.lesson_answer(r);
        }
        self.db
            .write(|tx| {
                schema::lesson_start(
                    tx,
                    profile,
                    &text_sha,
                    &sentence_sha,
                    selection,
                    sentence,
                    english,
                    chat_id,
                    now,
                )
            })
            .map_err(|e| e.to_string())?;
        self.push(
            key,
            Class::Lesson,
            Work::Lesson(LessonJob {
                profile: profile.to_owned(),
                selection: selection.to_owned(),
                sentence: sentence.map(str::to_owned),
                english: english.map(str::to_owned),
                again,
                chat_id: chat_id.map(str::to_owned),
            }),
            now,
        );
        let row = self
            .db
            .snapshot(|tx| schema::lesson_find(tx, profile, &text_sha, &sentence_sha))
            .map_err(|e| e.to_string())?
            .ok_or("The lesson could not be started.")?;
        self.lesson_answer(&row)
    }

    /// The reader's vote on one section of a lesson: up or down, changed at most once per
    /// section, stored with everything an agent needs to read it later.
    pub fn vote(
        &self,
        profile: &str,
        lesson_id: i64,
        section: i64,
        up: bool,
        reasons: &[String],
        note: Option<&str>,
    ) -> Result<(), String> {
        const REASONS: [&str; 3] = ["wrong", "confusing", "too_long"];
        if section < 0 {
            return Err("There is no such section.".into());
        }
        if reasons.iter().any(|r| !REASONS.contains(&r.as_str())) {
            return Err("A reason is wrong, confusing or too long.".into());
        }
        if let Some(n) = note {
            if n.chars().count() > 200 {
                return Err("Your words are at most 200 characters.".into());
            }
        }
        let row = self
            .db
            .snapshot(|tx| schema::lesson_find_id(tx, lesson_id, profile))
            .map_err(|e| e.to_string())?
            .ok_or("There is no such lesson.")?;
        let Some(section_data) = row.sections.get(section as usize) else {
            return Err("There is no such section.".into());
        };
        let stored = serde_json::to_string(section_data).map_err(|e| e.to_string())?;
        let now = helm_core::now_ms();
        self.db
            .write(|tx| {
                schema::vote_put(
                    tx,
                    profile,
                    lesson_id,
                    section,
                    up,
                    reasons,
                    note,
                    &row.selection,
                    row.sentence.as_deref(),
                    &stored,
                    row.model.as_deref(),
                    row.guide_version.as_deref(),
                    now,
                )
            })
            .map_err(|e| e.to_string())
    }

    fn lesson_answer(&self, row: &schema::LessonRow) -> Result<EsLessonAnswer, String> {
        let votes = self
            .db
            .snapshot(|tx| schema::lesson_votes(tx, row.id))
            .map_err(|e| e.to_string())?;
        Ok(EsLessonAnswer {
            id: row.id,
            state: match row.state.as_str() {
                "ready" => EsRenderState::Ready,
                "failed" => EsRenderState::Failed,
                "waiting" => EsRenderState::Waiting,
                _ => EsRenderState::Pending,
            },
            reason: row.reason.clone(),
            selection: row.selection.clone(),
            sentence: row.sentence.clone(),
            parts: row.parts.clone(),
            parts_total: row.parts.len(),
            sections: row.sections.clone(),
            // Only those on the sections as they read now.
            votes: votes
                .into_iter()
                .filter(|(s, voted, _)| {
                    row.sections
                        .get(*s as usize)
                        .and_then(|now| serde_json::to_string(now).ok())
                        .is_some_and(|now| now == *voted)
                })
                .map(|(s, _, up)| EsLessonVote { section: s, up })
                .collect(),
            model: row.model.clone(),
            guide_version: row.guide_version.clone(),
            created_at: row.created_at,
        })
    }

    fn emit_lesson(&self, id: i64, sha: &str, stage: &str) {
        self.events.emit(
            AppEvent::new("spanish")
                .with("what", "lesson")
                .with("id", id)
                .with("sha", sha)
                .with("stage", stage),
        );
    }

    fn run_lesson(&self, job: LessonJob) {
        let text_sha = plan::sha_of(&job.selection);
        let sentence_sha = plan::sha_of(job.sentence.as_deref().unwrap_or(""));
        let key = lesson_key(&text_sha, &sentence_sha);
        let Some(row) = self
            .db
            .snapshot(|tx| schema::lesson_find(tx, &job.profile, &text_sha, &sentence_sha))
            .ok()
            .flatten()
        else {
            return;
        };
        // "Make it again" while an older job was running: the row is reset here, so nothing of
        // the older one is kept.
        if job.again {
            let _ = self.db.write(|tx| {
                schema::lesson_start(
                    tx,
                    &job.profile,
                    &text_sha,
                    &sentence_sha,
                    &job.selection,
                    job.sentence.as_deref(),
                    job.english.as_deref(),
                    job.chat_id.as_deref(),
                    helm_core::now_ms(),
                )
            });
        }
        let stored = self
            .db
            .snapshot(|tx| schema::lesson_find(tx, &job.profile, &text_sha, &sentence_sha))
            .ok()
            .flatten()
            .unwrap_or(row);
        let done = !stored.parts.is_empty()
            && stored.sections.len() >= stored.parts.len().min(lesson::MAX_PARTS)
            && stored.state == "ready";
        if done && !job.again {
            self.emit_lesson(stored.id, &text_sha, "done");
            return;
        }
        let outcome: Result<(), (EsRenderState, String)> = (|| {
            let now = helm_core::now_ms();
            let preferred = self
                .db
                .snapshot(|tx| {
                    Ok::<_, rusqlite::Error>(settings::load(tx, &job.profile).lesson_model)
                })
                .unwrap_or_default();
            let route = self
                .translator
                .route(preferred.as_deref())
                .map_err(|e| (EsRenderState::Waiting, e))?;
            let snap = self
                .snapshot(&job.profile, now)
                .map_err(|e| (EsRenderState::Failed, e))?;
            let extra = self
                .guidance_dir()
                .as_ref()
                .and_then(|d| lesson::extra_guidance(d));
            let guide_version = lesson::guide_version_with(extra.as_ref().map(|(_, v)| v.as_str()));
            let model = route
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();

            // 1. The parts (chips): a quick call without thinking, unless they are already there.
            let parts = if !job.again && !stored.parts.is_empty() {
                stored.parts.clone()
            } else if let Some(parts) = lesson::own_parts(&job.selection) {
                parts
            } else {
                let mut v = json!({ "task": "lesson_parts", "text": job.selection });
                if let Some(s) = &job.sentence {
                    v["sentence"] = json!(s);
                }
                if let Some(e) = &job.english {
                    v["english"] = json!(e);
                }
                merge_route(&mut v, &route);
                // With no answer in time, or none that fits, the selection is explained whole.
                self.translator
                    .run(&v)
                    .ok()
                    .and_then(|answer| lesson::parse_parts(&answer, &job.selection))
                    .unwrap_or_else(|| vec![lesson::whole(&job.selection)])
            };
            let _ = self
                .db
                .write(|tx| schema::lesson_parts(tx, stored.id, &parts, helm_core::now_ms()));
            self.emit_lesson(stored.id, &text_sha, "chips");

            // 2. The sections: a call each with thinking, shown in order as each arrives. A
            //    section that fails is left out; the lesson stands on the rest.
            let limit = if parts.len() == 1 {
                lesson::SECTION_MAX_WORDS_ONE
            } else {
                lesson::SECTION_MAX_WORDS_MORE
            };
            let done_heads: Vec<String> =
                stored.sections.iter().map(|s| s.heading.clone()).collect();
            let todo: Vec<_> = parts
                .iter()
                .take(lesson::MAX_PARTS)
                .filter(|p| !done_heads.contains(&p.text))
                .collect();
            let mut first_err: Option<(EsRenderState, String)> = None;
            let mut made = 0;
            // Two sections at a time while the server has room, else one. They are stored in the
            // order of the parts, so the one being read never moves.
            std::thread::scope(|scope| {
                let (job, snap, route) = (&job, &snap, &route);
                let extra = extra.as_ref();
                let mut running = std::collections::VecDeque::new();
                let mut todo = todo.into_iter().peekable();
                loop {
                    let mut started = 0;
                    while running.len() < SECTIONS_AT_ONCE && todo.peek().is_some() {
                        // A second goes only into room to spare: two idle slots while the ask
                        // started just now has not reached the server yet, else one.
                        let need = if started > 0 { 2 } else { 1 };
                        if !running.is_empty()
                            && self.translator.free_slots(route).unwrap_or(0) < need
                        {
                            break;
                        }
                        let Some(part) = todo.next() else { break };
                        running.push_back(scope.spawn(move || {
                            let grammar = lesson::guide_for(&part.text, job.sentence.as_deref());
                            self.make_section(job, snap, route, part, limit, &grammar, extra)
                        }));
                        started += 1;
                    }
                    let Some(next) = running.pop_front() else {
                        break;
                    };
                    match next.join() {
                        Ok(Ok(section)) => {
                            let _ = self.db.write(|tx| {
                                schema::lesson_section(tx, stored.id, &section, helm_core::now_ms())
                            });
                            self.emit_lesson(stored.id, &text_sha, "section");
                            made += 1;
                        }
                        Ok(Err(e)) => {
                            first_err.get_or_insert(e);
                        }
                        Err(_) => log::warn!("a lesson section failed unexpectedly"),
                    }
                }
            });
            if made == 0 && stored.sections.is_empty() {
                return Err(first_err.unwrap_or((
                    EsRenderState::Failed,
                    "The local model had nothing to say about this.".into(),
                )));
            }
            let _ = self.db.write(|tx| {
                schema::lesson_finish(
                    tx,
                    stored.id,
                    "ready",
                    None,
                    Some(&model),
                    Some(&guide_version),
                    helm_core::now_ms(),
                )
            });
            self.unpause(&key);
            Ok(())
        })();
        match outcome {
            Ok(()) => self.emit_lesson(stored.id, &text_sha, "done"),
            Err((state, why)) => {
                let _ = self.db.write(|tx| {
                    schema::lesson_finish(
                        tx,
                        stored.id,
                        state_name(&state),
                        Some(&why),
                        None,
                        None,
                        helm_core::now_ms(),
                    )
                });
                self.emit_lesson(stored.id, &text_sha, "failed");
            }
        }
    }

    /// One section of a lesson: one call with thinking, and one more only when the answer is
    /// missing something or more than one block of it is wrong. Length never asks again: the
    /// section is cut down here. The blocks that pass the checks are what the interface draws.
    #[allow(clippy::too_many_arguments)]
    fn make_section(
        &self,
        job: &LessonJob,
        snap: &Snapshot,
        route: &Value,
        part: &super::types::EsLessonPart,
        limit: usize,
        grammar: &str,
        extra: Option<&(String, String)>,
    ) -> Result<EsLessonSection, (EsRenderState, String)> {
        use super::types::EsLessonBlock;
        let meaning = |b: &EsLessonBlock| matches!(b, EsLessonBlock::Meaning { .. });
        let examples = |b: &EsLessonBlock| matches!(b, EsLessonBlock::Examples { .. });
        let dictionary = lesson::dictionary_lines(&part.text);
        let mut guide = grammar.to_owned();
        if let Some((text, _)) = extra {
            let text: String = text.chars().take(2_000).collect();
            guide = format!("{guide}\n\nExtra guidance from the reader's own notes:\n{text}");
        }
        let start = Instant::now();
        let idle = self.translator.free_slots(route);
        let log = |again: &str| {
            log::info!(
                "lesson section: {} s, asked again: {again}, idle server slots at the start: {idle:?}",
                start.elapsed().as_secs()
            );
        };
        let mut feedback: Option<Value> = None;
        let mut again = String::from("no");
        // What the first answer had that was good, should the second come without it.
        let mut first: Option<(Value, Vec<EsLessonBlock>, Option<String>)> = None;
        let mut last: Option<(EsRenderState, String)> = None;
        for round in 0..2 {
            let mut v = json!({
                "task": "lesson_section",
                "text": part.text,
                "part": part.text,
                "selection": job.selection,
                "dictionary": dictionary,
                "grammar": guide,
                "band": snap.band.as_str(),
                "dialectRules": snap.dialect.rules(),
                "maxWords": limit,
            });
            if let Some(s) = &job.sentence {
                v["sentence"] = json!(s);
            }
            if let Some(e) = &job.english {
                v["english"] = json!(e);
            }
            if let Some(f) = &feedback {
                v["feedback"] = f.clone();
            }
            merge_route(&mut v, route);
            let answer = match self.translator.run(&v) {
                Ok(a) => a,
                // The model is not there or went silent: a second try will not be better.
                Err(e) => {
                    last = Some((EsRenderState::Waiting, e));
                    break;
                }
            };
            let mut check = lesson::parse_section(&answer, &part.text);
            lesson::keep_person(&mut check, job.english.as_deref());
            lesson::keep_to_text(&mut check, &job.selection, job.sentence.as_deref());
            let en = answer
                .get("en")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.chars().count() <= 120)
                .map(str::to_owned);
            if answer["strict"] == json!(true) {
                again = "the form of the answer".to_owned();
            }
            if round == 0 && check.needs_another() {
                let mut why = check.dropped.clone();
                if !check.blocks.iter().any(meaning) {
                    why.push("There is no good meaning block.".to_owned());
                }
                if !check.blocks.iter().any(examples) {
                    why.push("There is no good examples block.".to_owned());
                }
                again = why.join(" ");
                feedback = Some(json!({ "dropped": why }));
                first = Some((answer, check.blocks, en));
                continue;
            }
            let mut blocks = check.blocks;
            let before = first.take();
            if let Some((_, kept, _)) = &before {
                if !blocks.iter().any(meaning) {
                    if let Some(m) = kept.iter().find(|b| meaning(b)) {
                        blocks.insert(0, m.clone());
                    }
                }
                if !blocks.iter().any(examples) {
                    blocks.extend(kept.iter().find(|b| examples(b)).cloned());
                }
            }
            if !blocks.iter().any(examples) {
                blocks.extend(
                    lesson::nearest_example(&answer, &part.text)
                        .or_else(|| lesson::nearest_example(&before.as_ref()?.0, &part.text)),
                );
            }
            log(&again);
            if blocks.is_empty() {
                return Err((
                    EsRenderState::Failed,
                    "The lesson could not explain this part.".into(),
                ));
            }
            return Ok(EsLessonSection {
                heading: part.text.clone(),
                en: en.or_else(|| before.and_then(|b| b.2)),
                blocks: lesson::trim_too_long(blocks, limit),
            });
        }
        log(&again);
        // The second ask did not come back: what the first one had is still worth showing.
        if let Some((answer, mut blocks, en)) = first {
            if !blocks.iter().any(examples) {
                blocks.extend(lesson::nearest_example(&answer, &part.text));
            }
            if !blocks.is_empty() {
                return Ok(EsLessonSection {
                    heading: part.text.clone(),
                    en,
                    blocks: lesson::trim_too_long(blocks, limit),
                });
            }
        }
        Err(last.unwrap_or((
            EsRenderState::Failed,
            "The lesson section could not be made.".into(),
        )))
    }
}

/// Which jobs a worker takes.
type Takes = fn(Class) -> bool;

/// The most lesson sections asked for at once.
const SECTIONS_AT_ONCE: usize = 2;

/// The line key of a lesson.
pub(crate) fn lesson_key(text_sha: &str, sentence_sha: &str) -> String {
    format!("l|{text_sha}|{sentence_sha}")
}

fn state_name(state: &EsRenderState) -> &'static str {
    match state {
        EsRenderState::Failed => "failed",
        EsRenderState::Waiting => "waiting",
        _ => "pending",
    }
}

/// The line key of a sentence's word answers.
pub(crate) fn word_key(sha: &str) -> String {
    format!("w|{sha}")
}

/// The longest sentence the card will ask about.
pub const MAX_SENTENCE_CHARS: usize = 2_000;
/// The most sentences of one translation get prepared answers.
const MAX_PREPARED_SENTENCES: usize = 6;

/// Cut a Spanish text into its sentences: a stop mark followed by a space or the end of the text.
/// Not inside code or a placeholder, not after an abbreviation ("etc.", "Sr."), and not a list
/// marker ("1." at the start of a line), which are not sentence ends.
pub fn split_sentences(text: &str) -> Vec<String> {
    const ABBREV: [&str; 10] = [
        "etc", "sr", "sra", "dr", "dra", "ej", "ejem", "aprox", "art", "núm",
    ];
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut start = 0usize;
    let mut line_start = 0usize;
    let mut in_code = false;
    let mut in_ph = false;
    let mut word = String::new();
    for i in 0..chars.len() {
        let c = chars[i];
        if c == '\n' {
            line_start = i + 1;
            word.clear();
        }
        if c == '`' {
            in_code = !in_code;
        } else if c == '⟦' {
            in_ph = true;
        } else if c == '⟧' {
            in_ph = false;
        } else if c.is_alphabetic() {
            word.push(c);
            continue;
        } else if c.is_whitespace() || matches!(c, '-' | '(' | '"' | '—' | ',') {
            word.clear();
        }
        if !matches!(c, '.' | '!' | '?' | '…') || in_code || in_ph {
            continue;
        }
        let end = match chars.get(i + 1) {
            None => true,
            Some(n) => n.is_whitespace(),
        };
        if !end {
            continue;
        }
        // A list marker ("1." at the start of a line) is not a sentence end.
        let between: String = chars[line_start.min(i)..i].iter().collect();
        let bare = between.trim();
        if !bare.is_empty() && bare.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        // An abbreviation is not a sentence end either.
        if ABBREV.contains(&word.to_lowercase().as_str()) {
            continue;
        }
        let piece: String = chars[start..=i].iter().collect();
        let trimmed = piece.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_owned());
        }
        start = i + 1;
        while start < chars.len() && chars[start].is_whitespace() {
            start += 1;
        }
        line_start = start;
        word.clear();
    }
    let tail: String = chars[start.min(chars.len())..].iter().collect();
    let tail = tail.trim();
    if !tail.is_empty() {
        out.push(tail.to_owned());
    }
    out
}

/// The words of a rendering the reader may hover: those below the known line, each once.
fn words_of(a: &Analysis) -> Vec<EsWord> {
    let mut out: Vec<EsWord> = Vec::new();
    for t in a.tokens.iter().filter(|t| t.counted && t.weak) {
        if out.iter().any(|w| w.key == t.key) {
            continue;
        }
        out.push(EsWord {
            surface: t.surface.clone(),
            key: t.key.clone(),
            lemma: t.lemma.clone(),
            gloss: t.gloss.clone(),
            strength: t.strength,
            weak: t.weak,
            is_new: t.new,
            variant: t.variant.clone(),
        });
    }
    out
}

/// The words the model has not answered for yet: with none stored, or only a rough answer.
fn missing_words(words: &[String], stored: &[EsWordUnit]) -> Vec<String> {
    words
        .iter()
        .map(|w| w.trim().to_owned())
        .filter(|w| !w.is_empty() && !stored.iter().any(|u| !u.rough && same_word(&u.key, w)))
        .collect()
}

/// The words with no answer at all.
fn unanswered_words(words: &[String], stored: &[EsWordUnit]) -> Vec<String> {
    words
        .iter()
        .map(|w| w.trim().to_owned())
        .filter(|w| !w.is_empty() && !stored.iter().any(|u| same_word(&u.key, w)))
        .collect()
}

/// What the offline translator makes of the words a card asks about: each followed through the
/// sentence into its English.
fn rough_units(o: &dyn Offline, sentence: &str, words: &[String]) -> Vec<EsWordUnit> {
    let said = |v: &Value, k: &str| {
        let t = v.get(k).and_then(Value::as_str)?.trim();
        (!t.is_empty()).then(|| t.to_owned())
    };
    words
        .iter()
        .take(MAX_ROUGH_WORDS)
        .filter_map(|w| {
            let v = o.translate(sentence, "en", Some(w)).ok()?;
            Some(EsWordUnit {
                key: w.clone(),
                unit: w.clone(),
                meaning: said(&v, "meaning")?,
                own: None,
                other: Vec::new(),
                en: said(&v, "marked").or_else(|| said(&v, "text")),
                rough: true,
            })
        })
        .collect()
}

/// The words of the English that also stand in the Spanish.
fn kept_words(english: &str, spanish: &str) -> Vec<String> {
    let in_spanish: HashSet<String> = tokenize(spanish)
        .iter()
        .map(|t| t.text.to_lowercase())
        .collect();
    let mut kept: Vec<String> = Vec::new();
    for t in tokenize(english) {
        let w = t.text.to_lowercase();
        if in_spanish.contains(&w) && !kept.contains(&w) {
            kept.push(w);
        }
    }
    kept
}

/// Put the model's route (model, address, key, window sizes) on a job.
fn merge_route(job: &mut Value, route: &Value) {
    if let (Some(j), Some(r)) = (job.as_object_mut(), route.as_object()) {
        for (k, v) in r {
            j.insert(k.clone(), v.clone());
        }
    }
}
