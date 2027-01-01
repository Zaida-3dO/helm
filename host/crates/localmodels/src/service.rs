//! The local model service: the servers' settings and keys, the catalogue, and what happens
//! before and after each turn of a local chat.
//!
//! **Nothing here runs on its own.** Helm reaches a server only when asked: a catalogue refresh
//! (the picker or Settings opened), a Test, a local chat's send, an unload of local models, a
//! chat about to open from a place with a model list (which of those models is loaded, read
//! without loading or starting anything: see the `routine` module), or that chat's queue check — a server that answers one
//! request at a time is asked about its waiting requests only while a request of ours is open
//! against it, and not more than every few seconds. There is no start-up probe and no timer, with one exception: when Helm starts with
//! local models unloaded (the lock below is stored), it unloads them once more, because a restart
//! task may have relaunched a server at boot ([`LocalService::resume`]). A Strata server whose
//! settings allow it is *launched* at one of those same moments (never for a source list's
//! read), and only when a check finds it not answering — see [`starter`]. A llama.cpp server Helm manages (its settings name a program
//! and a model file) is launched only for a turn, never for a refresh or a Test: its model takes
//! minutes and most of the card to load, and must not start because a picker opened. Beyond that,
//! the memory check unloads idle models when a model does not fit (a llama.cpp server Helm started
//! is stopped for that, through the process it recorded; one it did not start is left running),
//! and nothing else unloads or stops a server but the user's unload.
//!
//! **No turn names a model its server does not list.** On Strata and llama.cpp a model is loaded
//! by the first request that names it, so a name the server does not list now could make it fetch
//! one from the internet. Before such a turn the server's list is read, and a model missing from
//! it is refused with a sentence before any request names it.
//!
//! **The graphics-card lock** ([`crate::lock`]). While it is on, every load path refuses with one
//! sentence: a worker's start ([`LocalModels::server`]), every turn ([`LocalModels::prepare`]),
//! the launch of a Strata that is down, a refresh or Test (they answer from the cache and contact
//! nobody), the queue check and the keep-alive after a turn. Waits already under way (a server
//! starting, memory coming free) give up as soon as the lock lands. Unloading
//! ([`LocalService::unload`]) sets the lock *first*, then pauses the restart task, stops the busy
//! local chats and unloads every configured server, Strata's process included.
//!
//! **Before a turn** ([`LocalService::prepare`]): if the model is already loaded, go. If not, the
//! free graphics memory is read; when the model will not fit, idle models on the *other* servers
//! are unloaded (idle meaning no Helm chat on that model is mid-turn); when only models that are
//! mid-reply stand in the way, no turn starts and the message stays in the draft. Ollama also gets
//! a Helm variant of the model with the chosen context window, loaded with the chosen keep-alive;
//! nothing is changed on Ollama for any other use. For a model the graphics-card service looks
//! after ([`crate::card`]) none of this applies: the turn asks the service and goes ahead.
//!
//! **Scripts** ([`crate::scripts`]). A model may have a script that runs when a turn needs the
//! model loaded (not when it already is), ahead of the rest of the check above, and one that runs
//! when the last chat working on the model finishes a turn. Both get the chat's id. A script that
//! fails or runs out of time puts a sentence on the chat's loading line and changes nothing else:
//! the check above still runs as if there were no script.

use crate::card::{Card, CardNow, Job, LeaseState, Turns};
use crate::games::{self, Action, ProcessNames, Watch};
use crate::gpu::Gpu;
use crate::launched::{self, Ended};
use crate::llama;
use crate::lock::{self as gpulock, LockState};
use crate::names;
use crate::net::{self, Conn, Http};
use crate::routine;
use crate::scripts::{self, ScriptRunner};
use crate::servers::{self as srv, CallError};
use crate::settings::{self, LocalSettings, Server, ToolsSetup};
use crate::starter::{ServerStarter, Stopped};
use crate::task::RestartTask;
use crate::types::{
    LocalModelsState, LockKind, LockView, ModelNameView, Range, ServerView, TestResult,
};
use helm_chats::local::{CardHeld, LocalModels, LocalServer, LocalTurn, QueueInfo};
use helm_chats::types::{ChatSource, LocalModelInfo, LocalServerKind};
use helm_core::credentials::CredentialStore;
use helm_core::db::Database;
use helm_core::plan_limits::Who;
use helm_ipc::{AppEvent, EventSink};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, TryLockError};
use std::time::{Duration, Instant};

/// The test override: in debug builds only, `HELM_TEST_LOCAL_SERVERS` is `off` (no server is ever
/// contacted) or a loopback address every configured server uses instead.
pub const TEST_ENV: &str = "HELM_TEST_LOCAL_SERVERS";

/// A key a server that wants none is given: Claude Code needs some token, and it must never fall
/// back to the user's own sign-in.
pub const KEYLESS: &str = "local";

const GB: u64 = 1024 * 1024 * 1024;

/// The event that tells the page the lock, or an unload's progress, changed.
pub const LOCK_EVENT: &str = "local_lock";

/// What an unload says when local models are already unloaded.
pub const ALREADY_UNLOADED: &str = "Local models are already unloaded.";

/// How an unload stops the local chats that are busy; the app fills it in once chats can be
/// stopped.
pub trait ChatControl: Send + Sync {
    /// Stop the chat and, once it has stopped, add `note` to its transcript. Returns at once.
    fn stop(&self, chat_id: &str, note: &str);
    /// How long a stop may take before the chat's worker is closed.
    fn stop_limit(&self) -> Duration;
    /// What the chat's turn waits for on the graphics card, or `None` once it waits no more.
    /// Returns at once.
    fn card_wait(&self, chat_id: &str, why: Option<&str>);
    /// A GPU hold has ended: hand over to their chats the messages that waited for it. Returns
    /// at once; the work runs where chats run.
    fn dispatch_held(&self);
}

/// What the last unload or turn back on did, and how many are still running.
#[derive(Default)]
struct Progress {
    pending: u32,
    report: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Override {
    Off,
    Url(String),
}

/// The override a value of [`TEST_ENV`] stands for. Release builds (`debug` false) ignore it.
pub fn override_from(raw: Option<&str>, debug: bool) -> Option<Override> {
    let raw = raw?.trim();
    if !debug || raw.is_empty() {
        return None;
    }
    if raw.eq_ignore_ascii_case("off") {
        return Some(Override::Off);
    }
    match settings::check_base_url(raw) {
        Ok(u) => Some(Override::Url(u)),
        Err(e) => {
            log::error!(
                "{TEST_ENV} is not a loopback address ({e}); no local server will be contacted"
            );
            Some(Override::Off)
        }
    }
}

/// The override in effect.
pub fn test_override() -> Option<Override> {
    override_from(
        std::env::var(TEST_ENV).ok().as_deref(),
        cfg!(debug_assertions),
    )
}

/// The address to use for `s`: the override, or the saved address checked again.
pub fn base_for(s: &Server, ov: Option<Override>) -> Result<String, String> {
    match ov {
        Some(Override::Off) => Ok(net::OFF.to_owned()),
        Some(Override::Url(u)) => Ok(u),
        None => settings::check_base_url(&s.base_url),
    }
}

/// The address to use for `s` now.
pub fn effective_base(s: &Server) -> Result<String, String> {
    base_for(s, test_override())
}

// ---- what was last seen ---------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Seen {
    servers: BTreeMap<String, SeenServer>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SeenServer {
    reachable: bool,
    note: Option<String>,
    models: Vec<SeenModel>,
    /// When the server last answered a check (a refresh, or the check before a turn), in ms since
    /// the epoch. What it said about loaded models is only believed while this is recent; a cache
    /// written before this was kept has none, and its loaded models count as unknown.
    #[serde(default)]
    checked_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SeenModel {
    model: String,
    context_tokens: Option<u64>,
    /// The longest context the model was trained for, when its server says (llama.cpp's
    /// `n_ctx_train`, Ollama's own window for the model).
    #[serde(default)]
    train_max: Option<u64>,
    size_bytes: Option<u64>,
    loaded: Option<bool>,
    /// False when the server says the model cannot chat (it only makes embeddings). A cache
    /// written before this was known reads as able.
    #[serde(default = "able")]
    can_chat: bool,
    /// Whether the server said the model can look at pictures. Absent while it has not said (a
    /// cache written before this was known, a server that does not report it, one not yet asked).
    #[serde(default)]
    vision: Option<bool>,
}

fn able() -> bool {
    true
}

/// What an answer that says nothing about the models leaves behind: the list last seen stays,
/// greyed, so the picker still shows them and nothing reads as gone on a server that has not
/// said. Whether it answered is the caller's; the models are never dropped here.
fn kept_models(prev: Option<&SeenServer>, reachable: bool, note: Option<String>) -> SeenServer {
    SeenServer {
        reachable,
        checked_at: None,
        note,
        models: prev
            .map(|p| {
                p.models
                    .iter()
                    .map(|m| SeenModel {
                        loaded: None,
                        ..m.clone()
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Where `model` is on a server's last-seen list. An Ollama variant (`-helm-<n>k`) counts as its
/// base model (`variants` also finds the variant's own entry). A llama.cpp server runs one model
/// per process: when its list holds just that one, it is the chat's model whatever name the chat
/// knows it by.
fn seen_model(
    kind: LocalServerKind,
    models: &[SeenModel],
    model: &str,
    variants: bool,
) -> Option<usize> {
    let exact = models.iter().position(|m| match kind {
        LocalServerKind::Ollama if variants => {
            srv::norm(&m.model) == srv::norm(srv::variant_base(model))
        }
        _ => m.model == model,
    });
    match (exact, kind) {
        (Some(at), _) => Some(at),
        (None, LocalServerKind::Llamacpp) if models.len() == 1 => Some(0),
        (None, _) => None,
    }
}

/// Whether a chat on `model` can send it pictures, from what the server's last-seen list says
/// (see [`Service::pictures`]).
/// A llama.cpp server that has not said counts as able only when its launch words load a vision
/// projector (`projector`), until it says otherwise.
fn picture_answer(
    kind: LocalServerKind,
    models: &[SeenModel],
    model: &str,
    projector: bool,
) -> Option<bool> {
    let said = seen_model(kind, models, model, true).and_then(|at| models[at].vision);
    match (said, kind) {
        (Some(v), _) => Some(v),
        (None, LocalServerKind::Llamacpp) => Some(projector),
        (None, _) => None,
    }
}

/// How long what a server said about its loaded models is believed: the picker asks again when
/// it is opened, and a turn's check refreshes it.
const LOADED_FRESH_MS: i64 = 120_000;

/// How old a server's last check may be before a model switch asks it again for the target's
/// limits.
const LIMITS_FRESH_MS: i64 = 60_000;

/// The largest context a chat may carry into `model`: the user's own figure, else the larger of
/// the training maximum and the window the server runs with, else unknown.
fn ceiling_of(set: Option<u64>, train_max: Option<u64>, window: Option<u64>) -> Option<u64> {
    set.or(match (train_max, window) {
        (Some(t), Some(w)) => Some(t.max(w)),
        (t, w) => t.or(w),
    })
}

/// What the check before a turn learned about its model. `None` leaves a value as it was.
#[derive(Clone, Copy, Debug, Default)]
struct TurnSaid {
    vision: Option<bool>,
    window: Option<u64>,
    train_max: Option<u64>,
}

/// How long the service waits for memory to come free after an unload, and how often it looks;
/// how long a started Strata gets to answer its health check, and how often it is asked; and how
/// long a started llama.cpp server gets to load its model and say it is ready.
#[derive(Clone, Copy, Debug)]
pub struct Timings {
    pub memory_wait: Duration,
    pub memory_poll: Duration,
    pub start_wait: Duration,
    pub start_poll: Duration,
    pub load_wait: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            memory_wait: Duration::from_secs(8),
            memory_poll: Duration::from_millis(500),
            start_wait: Duration::from_secs(90),
            start_poll: Duration::from_secs(2),
            load_wait: Duration::from_secs(180),
        }
    }
}

pub struct LocalService {
    db: Arc<Database>,
    creds: CredentialStore,
    events: Arc<dyn EventSink>,
    http: Http,
    gpu: Arc<dyn Gpu>,
    /// The service that shares out the graphics card, where there is one, and what is asked of it.
    card: Option<Arc<Card>>,
    card_turns: Turns,
    /// The whole card, held while local models are switched off.
    card_kept: Mutex<Option<Job>>,
    timings: Timings,
    cache_file: PathBuf,
    seen: Mutex<Option<Seen>>,
    /// Memory each model took when last seen loaded, by base name.
    vram: Mutex<HashMap<String, u64>>,
    /// What `show` said of a model, by server, name and size, so it is asked once.
    native: Mutex<HashMap<String, Option<srv::Shown>>>,
    /// One model is made ready at a time, so two chats cannot both count on the same free memory.
    loading: Mutex<()>,
    /// None means this service never launches a server: a stand-in can be installed for tests.
    starter: Option<Arc<dyn ServerStarter>>,
    /// One server is started at a time; anyone else who needs it waits on this and then finds it
    /// already answering.
    starting: Mutex<()>,
    /// Whether speech-to-text is set up on this PC (dictation, or the phone's voice line). The
    /// speech reserve is kept only then; without it no reserve is kept.
    speech_in_use: Mutex<Option<SpeechProbe>>,
    /// The graphics-card lock as stored; every load path reads this copy.
    gpu_lock: Arc<Mutex<LockState>>,
    /// The note a chat set that the card is in use (see `hold`).
    pub(crate) hold: crate::hold::HoldCell,
    /// Held for reading by a request that loads a model or launches a server, from its lock check
    /// to the end of that request. An unload takes it once for writing after the lock is set, so
    /// no load that passed its check earlier is still on its way when the unloading starts.
    gate: Arc<RwLock<()>>,
    /// One unload or turn back on at a time.
    work: Mutex<()>,
    progress: Mutex<Progress>,
    /// Ends and starts the user's restart task. None: Helm never touches one.
    task: Option<Arc<dyn RestartTask>>,
    /// Stops busy local chats on an unload; attached once chats can be stopped.
    chats: Mutex<Option<Arc<dyn ChatControl>>>,
    /// What the game watch remembers.
    watch: Mutex<Watch>,
    /// Runs a model's scripts. None: no script is ever run (tests install a stand-in).
    scripts: Option<Arc<dyn ScriptRunner>>,
    /// What the last run of a model's script said, by `<server>/<model>`.
    script_notes: Arc<Mutex<BTreeMap<String, String>>>,
}

/// Tells the service whether speech-to-text is set up, so the speech reserve is worth keeping.
pub type SpeechProbe = Arc<dyn Fn() -> bool + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn read(g: &RwLock<()>) -> RwLockReadGuard<'_, ()> {
    g.read().unwrap_or_else(|e| e.into_inner())
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

impl LocalService {
    pub fn new(
        db: Arc<Database>,
        creds: CredentialStore,
        events: Arc<dyn EventSink>,
        gpu: Arc<dyn Gpu>,
        cache_file: PathBuf,
    ) -> Self {
        let stored = db.snapshot(gpulock::load).unwrap_or_else(|e| {
            log::warn!("the local model lock could not be read: {e}");
            LockState::On
        });
        // A hold the last run left behind comes back with it, past its time or not: the watch
        // thread's first tidy removes what has ended, and readers ignore it meanwhile either way.
        let held = db.snapshot(crate::hold::load).unwrap_or_else(|e| {
            log::warn!("the local model hold could not be read: {e}");
            None
        });
        let svc = Self {
            db,
            creds,
            events,
            http: Http::default(),
            gpu,
            card: None,
            card_turns: Turns::default(),
            card_kept: Mutex::new(None),
            timings: Timings::default(),
            cache_file,
            seen: Mutex::new(None),
            vram: Mutex::new(HashMap::new()),
            native: Mutex::new(HashMap::new()),
            loading: Mutex::new(()),
            starter: None,
            starting: Mutex::new(()),
            speech_in_use: Mutex::new(None),
            gpu_lock: Arc::new(Mutex::new(stored)),
            hold: Default::default(),
            gate: Arc::new(RwLock::new(())),
            work: Mutex::new(()),
            progress: Mutex::new(Progress::default()),
            task: None,
            chats: Mutex::new(None),
            watch: Mutex::new(Watch::default()),
            scripts: None,
            script_notes: Arc::new(Mutex::new(BTreeMap::new())),
        };
        if let Some(h) = held {
            svc.hold.set(h);
        }
        svc
    }

    /// Say how to tell whether speech-to-text is set up. Until this is called, and whenever it
    /// answers no, the speech reserve is 0: a PC that never dictates gives up no memory for it.
    pub fn set_speech_probe(&self, probe: SpeechProbe) {
        *lock(&self.speech_in_use) = Some(probe);
    }

    /// The memory kept free for speech now: the saved reserve once speech-to-text is set up,
    /// else nothing.
    fn speech_reserve(&self, st: &LocalSettings) -> u64 {
        let probe = lock(&self.speech_in_use).clone();
        if probe.is_some_and(|p| p()) {
            u64::from(st.speech_reserve_gb) * GB
        } else {
            0
        }
    }

    pub fn with_timings(mut self, t: Timings) -> Self {
        self.timings = t;
        self
    }

    /// Ask this graphics-card service, when it answers, before anything is put on the card.
    pub fn with_card(mut self, card: Card) -> Self {
        self.card = Some(Arc::new(card));
        self
    }

    /// Lets this service launch a Strata or llama.cpp server that its settings allow and a check
    /// found down. Without this, a down server simply stays down.
    pub fn with_starter(mut self, starter: Arc<dyn ServerStarter>) -> Self {
        self.starter = Some(starter);
        self
    }

    /// Lets an unload end the user's restart task, and a turn back on start it.
    /// Let the service run a model's scripts with `runner`.
    pub fn with_scripts(mut self, runner: Arc<dyn ScriptRunner>) -> Self {
        self.scripts = Some(runner);
        self
    }

    pub fn with_task(mut self, task: Arc<dyn RestartTask>) -> Self {
        self.task = Some(task);
        self
    }

    /// Lets an unload stop the local chats that are busy.
    pub fn attach_chats(&self, chats: Arc<dyn ChatControl>) {
        *lock(&self.chats) = Some(chats);
    }

    pub fn db(&self) -> &Arc<Database> {
        &self.db
    }

    pub fn settings(&self) -> LocalSettings {
        self.db.snapshot(settings::load).unwrap_or_default()
    }

    fn emit(&self) {
        self.events.emit(AppEvent::new("local_models"));
    }

    // ---- keys -------------------------------------------------------------------------------

    fn key_name(id: &str) -> String {
        format!("local-{id}")
    }

    fn key_identity(id: &str) -> String {
        format!("local-model:{id}")
    }

    fn key_for(&self, id: &str) -> Option<String> {
        let bytes = self
            .creds
            .read(&Self::key_name(id), &Self::key_identity(id))
            .ok()?;
        String::from_utf8(bytes).ok().filter(|k| !k.is_empty())
    }

    pub fn has_key(&self, id: &str) -> bool {
        self.key_for(id).is_some()
    }

    pub fn set_key(&self, id: &str, key: &str) -> Result<(), String> {
        if !self.settings().servers.iter().any(|s| s.id == id) {
            return Err("That server is not set up.".into());
        }
        let key = key.trim();
        if key.is_empty() || key.len() > 4096 || key.chars().any(char::is_control) {
            return Err("The key must be one line of text, up to 4096 characters.".into());
        }
        self.creds
            .write(&Self::key_name(id), &Self::key_identity(id), key.as_bytes())
            .map_err(|e| format!("The key could not be stored: {e}"))?;
        self.emit();
        Ok(())
    }

    pub fn forget_key(&self, id: &str) -> Result<(), String> {
        self.creds
            .forget(&Self::key_name(id))
            .map_err(|e| format!("The key could not be removed: {e}"))?;
        self.emit();
        Ok(())
    }

    // ---- settings view and saves --------------------------------------------------------------

    pub fn view(&self) -> LocalModelsState {
        let s = self.settings();
        let seen = self.seen();
        let range = |lo, hi, default| Range {
            min: lo,
            max: hi,
            default,
        };
        // Whether each listed model can chat, by id.
        let chat: BTreeMap<String, bool> = s
            .servers
            .iter()
            .filter(|x| x.enabled)
            .flat_map(|x| {
                seen.servers
                    .get(&x.id)
                    .into_iter()
                    .flat_map(|l| &l.models)
                    .map(move |m| (helm_chats::local::id(&x.id, &m.model), m.can_chat))
            })
            .collect();
        LocalModelsState {
            servers: s
                .servers
                .iter()
                .map(|x| {
                    let last = seen.servers.get(&x.id);
                    ServerView {
                        id: x.id.clone(),
                        name: x.name.clone(),
                        kind: x.kind,
                        base_url: x.base_url.clone(),
                        enabled: x.enabled,
                        model: x.model.clone(),
                        auto_start: x.auto_start,
                        folder: x.folder.clone(),
                        preset: x.preset.clone(),
                        chat_cap: x.chat_cap,
                        program: x.program.clone(),
                        model_file: x.model_file.clone(),
                        draft_file: x.draft_file.clone(),
                        args: x.args.clone(),
                        need_gb: x.need_gb,
                        has_key: self.has_key(&x.id),
                        reachable: last.map(|l| l.reachable),
                        note: last.and_then(|l| l.note.clone()),
                    }
                })
                .collect(),
            // The factory default of the global `localChatCap` preference; unset servers follow it.
            chat_cap_range: range(0, settings::MAX_CHAT_CAP, 3),
            ollama_context: s.ollama_context,
            ollama_context_range: range(
                settings::MIN_CONTEXT,
                settings::MAX_CONTEXT,
                settings::DEFAULT_CONTEXT,
            ),
            keep_alive_minutes: s.keep_alive_minutes,
            keep_alive_range: range(
                settings::MIN_KEEP_ALIVE,
                settings::MAX_KEEP_ALIVE,
                settings::DEFAULT_KEEP_ALIVE,
            ),
            strata_need_gb: s.strata_need_gb,
            strata_need_range: range(
                settings::MIN_STRATA_GB,
                settings::MAX_STRATA_GB,
                settings::DEFAULT_STRATA_GB,
            ),
            tools: s.tools,
            compare_with: s.compare_with,
            games: s.games.clone(),
            game_lift_minutes: s.game_lift_minutes,
            game_lift_range: range(
                settings::MIN_GAME_LIFT,
                settings::MAX_GAME_LIFT,
                settings::DEFAULT_GAME_LIFT,
            ),
            model_names: self
                .listed(&s, &seen)
                .into_iter()
                .map(|(server, model, id, default_name)| {
                    let can_chat = *chat.get(&id).unwrap_or(&true);
                    let scripts = helm_chats::local::split(&id)
                        .and_then(|(sv, m)| s.scripts_for(sv, m).cloned().map(|x| (sv, m, x)));
                    let shown = s.aliases.get(&id).unwrap_or(&default_name);
                    ModelNameView {
                        hidden_by: hidden_by(&s, &id, &model, shown, can_chat).map(str::to_owned),
                        hidden: hidden_by(&s, &id, &model, shown, can_chat).is_some(),
                        before_script: scripts
                            .as_ref()
                            .map(|x| x.2.before.clone())
                            .unwrap_or_default(),
                        after_script: scripts
                            .as_ref()
                            .map(|x| x.2.after.clone())
                            .unwrap_or_default(),
                        script_note: scripts.as_ref().and_then(|(sv, m, _)| {
                            lock(&self.script_notes).get(&script_key(sv, m)).cloned()
                        }),
                        alias: s.aliases.get(&id).cloned(),
                        comfort_tokens: s.comfort.get(&id).copied(),
                        step_up: s.step_up.get(&id).cloned(),
                        ceiling_tokens: s.ceilings.get(&id).copied(),
                        best_for: s.best_for.get(&id).cloned(),
                        default_best_for: names::default_best_for(&model)
                            .unwrap_or_default()
                            .to_owned(),
                        id,
                        model,
                        server,
                        default_name,
                    }
                })
                .collect(),
            alias_max: settings::MAX_ALIAS as u32,
            best_for_max: settings::MAX_BEST_FOR as u32,
            hidden: s.hidden.clone(),
            source_models: s.source_models.clone(),
            source_max: settings::MAX_SOURCE_MODELS as u32,
            script_max: settings::MAX_SCRIPT as u32,
            // Clearing a model's comfort size is not a number the field can hold; 0 in the state
            // just marks "no default": the app falls back to 70% of the window.
            comfort_range: range(
                settings::MIN_COMFORT as u32,
                settings::MAX_COMFORT as u32,
                0,
            ),
            // The same for a largest context: 0 marks "go by what the server says".
            ceiling_range: range(
                settings::MIN_CEILING as u32,
                settings::MAX_CEILING as u32,
                0,
            ),
            restart_task: s.restart_task.clone(),
            pause_file: s.pause_file.clone(),
        }
    }

    /// Apply a save. Servers removed here lose their key; the catalogue forgets them.
    pub fn save(&self, changes: &settings::Changes) -> Result<LocalModelsState, String> {
        let before = self.settings();
        let after = self
            .db
            .write(|tx| {
                let cur = settings::load(tx)?;
                match settings::apply_changes(&cur, changes) {
                    Ok(next) => settings::store(tx, &next).map(|_| Ok(next)),
                    Err(e) => Ok(Err(e)),
                }
            })
            .map_err(|e| format!("The settings could not be saved: {e}"))??;
        for gone in before
            .servers
            .iter()
            .filter(|b| !after.servers.iter().any(|a| a.id == b.id))
        {
            let _ = self.creds.forget(&Self::key_name(&gone.id));
        }
        self.forget_unlisted(&after);
        self.emit();
        Ok(self.view())
    }

    fn forget_unlisted(&self, s: &LocalSettings) {
        let mut guard = lock(&self.seen);
        if let Some(seen) = guard.as_mut() {
            seen.servers
                .retain(|id, _| s.servers.iter().any(|x| &x.id == id));
            self.write_cache(seen);
        }
    }

    // ---- the cache of what was last seen ------------------------------------------------------

    fn seen(&self) -> Seen {
        let mut g = lock(&self.seen);
        g.get_or_insert_with(|| {
            helm_core::privfs::read_capped(&self.cache_file, 1024 * 1024)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default()
        })
        .clone()
    }

    fn write_cache(&self, seen: &Seen) {
        let Some(dir) = self.cache_file.parent() else {
            return;
        };
        let write = || -> std::io::Result<()> {
            helm_core::privfs::create_private_dir_all(dir)?;
            let bytes = serde_json::to_vec(seen).map_err(std::io::Error::other)?;
            helm_core::privfs::write_atomic(&self.cache_file, &bytes)
        };
        if let Err(e) = write() {
            log::warn!("the local model list could not be cached: {e}");
        }
    }

    fn remember(&self, results: Vec<(String, SeenServer)>) {
        let mut g = lock(&self.seen);
        let seen = g.get_or_insert_with(Seen::default);
        for (id, r) in results {
            seen.servers.insert(id, r);
        }
        self.write_cache(seen);
    }

    /// Remember what a server just said about pictures for one of its models, for the next
    /// message sent to it. See [`Self::note_turn`].
    fn note_vision(&self, server_id: &str, model: &str, vision: Option<bool>) {
        self.note_turn(
            server_id,
            model,
            TurnSaid {
                vision,
                ..TurnSaid::default()
            },
        );
    }

    /// Remember what a server just said about one of its models (pictures, its window, its
    /// training maximum), for the next message sent to it and the next launch of its worker.
    /// Only a model already on the last-seen list is updated (a turn never adds a catalogue
    /// entry), and nothing is written when nothing is new. A `None` means the server said
    /// nothing, which changes nothing.
    fn note_turn(&self, server_id: &str, model: &str, said: TurnSaid) {
        if said.vision.is_none() && said.window.is_none() && said.train_max.is_none() {
            return;
        }
        let Some(kind) = self
            .settings()
            .servers
            .iter()
            .find(|s| s.id == server_id)
            .map(|s| s.kind)
        else {
            return;
        };
        // Load the cache first, so a turn that comes before any refresh still finds the entry.
        self.seen();
        let mut g = lock(&self.seen);
        let Some(seen) = g.as_mut() else { return };
        let Some(list) = seen.servers.get_mut(server_id) else {
            return;
        };
        let Some(at) = seen_model(kind, &list.models, model, false) else {
            return;
        };
        let m = &mut list.models[at];
        let before = (m.vision, m.context_tokens, m.train_max);
        m.vision = said.vision.or(m.vision);
        m.context_tokens = said.window.or(m.context_tokens);
        m.train_max = said.train_max.or(m.train_max);
        if (m.vision, m.context_tokens, m.train_max) != before {
            self.write_cache(seen);
        }
    }

    /// The models of `server_id` no longer loaded: all of them (`model` is `None`, the server
    /// was stopped or emptied), or the one named (an Ollama name, its variants counted as it).
    /// Written at once, so the picker never shows a model loaded that was just unloaded.
    fn mark_unloaded(&self, server_id: &str, model: Option<&str>) {
        self.seen();
        let mut g = lock(&self.seen);
        let Some(seen) = g.as_mut() else { return };
        let Some(list) = seen.servers.get_mut(server_id) else {
            return;
        };
        let mut changed = false;
        for m in list.models.iter_mut().filter(|m| {
            model.is_none_or(|n| srv::norm(srv::variant_base(n)) == srv::norm(&m.model))
        }) {
            if m.loaded != Some(false) {
                m.loaded = Some(false);
                changed = true;
            }
        }
        if changed {
            self.write_cache(seen);
        }
    }

    /// A turn's check found the server answering and the turn's model ready (or about to load
    /// at the first request): the server counts as checked now, the model as loaded, and on a
    /// server that holds one model at a time every other model as not loaded.
    fn note_ready(&self, server: &Server, model: &str) {
        self.seen();
        let mut g = lock(&self.seen);
        let Some(seen) = g.as_mut() else { return };
        let Some(list) = seen.servers.get_mut(&server.id) else {
            return;
        };
        list.reachable = true;
        list.note = None;
        list.checked_at = Some(helm_core::now_ms());
        let at = seen_model(server.kind, &list.models, model, true);
        let one_at_a_time = server.kind != LocalServerKind::Ollama;
        for (i, m) in list.models.iter_mut().enumerate() {
            if Some(i) == at {
                m.loaded = Some(true);
            } else if one_at_a_time {
                m.loaded = Some(false);
            }
        }
        self.write_cache(seen);
    }

    /// Whether a chat on this model can send it pictures, from what its server last said: no
    /// server is asked. A llama.cpp server that has not said it can counts as unable, unless its
    /// launch words load a vision projector: its model is often started without one, and a picture
    /// sent to one that has none fails every request. Another kind of server that has said nothing is unknown, and a picture goes to it
    /// as it always did.
    fn pictures(&self, server_id: &str, model: &str) -> Option<bool> {
        let st = self.settings();
        let s = st.servers.iter().find(|s| s.id == server_id)?;
        let seen = self.seen();
        let models = seen
            .servers
            .get(&s.id)
            .map(|l| l.models.as_slice())
            .unwrap_or_default();
        picture_answer(s.kind, models, model, llama::loads_projector(s))
    }

    /// The window a worker for `model` on `s` is launched with, from what Helm already knows (no
    /// server is asked): Ollama's from the variant's name or the setting, another server's from
    /// its last-seen list (one llama.cpp process serves one model, whatever name the chat knows
    /// it by).
    fn cached_window(&self, st: &LocalSettings, s: &Server, model: &str) -> Option<u64> {
        match s.kind {
            LocalServerKind::Ollama => Some(u64::from(
                srv::variant_context(model).unwrap_or(st.ollama_context),
            )),
            LocalServerKind::Strata | LocalServerKind::Llamacpp => {
                let seen = self.seen();
                let list = seen.servers.get(&s.id)?;
                let at = seen_model(s.kind, &list.models, model, false)?;
                list.models[at].context_tokens
            }
        }
    }

    /// The largest context a chat may carry into `model` on `server_id` (see [`ceiling_of`]).
    /// The server is asked again first when its last check is over a minute old (that server
    /// only, never started for it); with local models unloaded, what was last seen stands.
    pub fn ceiling(&self, server_id: &str, model: &str) -> Option<u64> {
        let st = self.settings();
        let s = st.servers.iter().find(|s| s.id == server_id)?;
        let set = st
            .ceilings
            .get(&helm_chats::local::id(server_id, model))
            .copied();
        if set.is_some() {
            return set;
        }
        let stale = self
            .seen()
            .servers
            .get(server_id)
            .and_then(|l| l.checked_at)
            .is_none_or(|t| helm_core::now_ms() - t > LIMITS_FRESH_MS);
        if stale {
            self.refresh_one(&st, s);
        }
        let seen = self.seen();
        let entry = seen
            .servers
            .get(server_id)
            .and_then(|l| seen_model(s.kind, &l.models, model, true).map(|at| &l.models[at]));
        let window = entry
            .and_then(|m| m.context_tokens)
            .or_else(|| self.cached_window(&st, s, model));
        ceiling_of(None, entry.and_then(|m| m.train_max), window)
    }

    /// Ask one server what it has now and remember it, as a refresh does for every server. It
    /// never starts the server. Nothing is asked of a server that is switched off, or while
    /// local models are unloaded.
    pub fn refresh_one(&self, st: &LocalSettings, s: &Server) {
        if !s.enabled || self.locked() {
            return;
        }
        let prev = self.seen().servers.get(&s.id).cloned();
        let r = self.fetch(st, s, prev, false);
        self.remember(vec![(s.id.clone(), r)]);
        self.emit();
    }

    // ---- connections ------------------------------------------------------------------------

    fn conn(&self, s: &Server) -> Result<Conn, String> {
        Ok(Conn {
            base: effective_base(s)?,
            key: self.key_for(&s.id),
        })
    }

    /// The server's connection, or the sentence to show when it can't be reached.
    fn conn_or_say(&self, s: &Server) -> Result<Conn, String> {
        self.conn(s)
            .map_err(|e| format!("{} can't be used: {e}", s.name))
    }

    // ---- starting a server that is down -------------------------------------------------------

    /// Whether this service may launch `s`: a Strata whose settings allow it, or a llama.cpp
    /// server set to start with its program and model file named; a starter installed, no lock on
    /// the card, and no test override — with one in effect the run points at fakes and the real
    /// starter must never spawn.
    fn can_start(&self, s: &Server) -> bool {
        let allowed = match s.kind {
            LocalServerKind::Strata => s.auto_start,
            LocalServerKind::Llamacpp => llama::managed(s),
            LocalServerKind::Ollama => false,
        };
        allowed && self.starter.is_some() && !self.locked() && test_override().is_none()
    }

    /// Whether `s` answers now: any HTTP answer counts as up (a key refusal included, which the
    /// caller then reports as its own problem), except a llama.cpp server's 503, which means its
    /// process is up and its model still loading.
    fn answering(&self, s: &Server, conn: &Conn) -> Up {
        match s.kind {
            LocalServerKind::Llamacpp => match srv::llama_health(&self.http, conn) {
                Ok(srv::Health::Ready | srv::Health::Empty) => Up::Yes,
                Ok(srv::Health::Loading) => Up::Loading,
                Err(CallError::Unreachable(_)) => Up::No,
                Err(_) => Up::Yes,
            },
            _ => match srv::strata_loaded(&self.http, conn) {
                Ok(_) => Up::Yes,
                Err(CallError::Unreachable(_)) => Up::No,
                Err(_) => Up::Yes,
            },
        }
    }

    /// Ask a Strata if it is up, starting it first when it is set up for that and is not there.
    /// `note` is what a waiting turn's progress line gets: a start is slow, and silence is not
    /// the answer for the chat that is watching.
    fn strata_probe(
        &self,
        s: &Server,
        conn: &Conn,
        note: &dyn Fn(&str),
    ) -> Result<Vec<String>, String> {
        match srv::strata_loaded(&self.http, conn) {
            Ok(l) => Ok(l),
            Err(CallError::Unreachable(_)) if self.can_start(s) => {
                self.start_up(s, note).and_then(|()| {
                    srv::strata_loaded(&self.http, conn).map_err(|e| e.say(&s.name, &s.base_url))
                })
            }
            Err(e) => Err(e.say(&s.name, &s.base_url)),
        }
    }

    /// Launch the server and wait for it to answer (a llama.cpp server: to say its model is
    /// ready). One start at a time: anyone else waiting here finds the server answering (or fails
    /// the same way) rather than launching a second one. A llama.cpp server found still loading is
    /// waited for, not launched again. A llama.cpp process Helm launches is recorded at once, so an
    /// unload that lands during the wait can stop it.
    fn start_up(&self, s: &Server, note: &dyn Fn(&str)) -> Result<(), String> {
        let _single = lock(&self.starting);
        let conn = self.conn(s)?;
        let llama = s.kind == LocalServerKind::Llamacpp;
        let loading_line = || {
            let st = self.settings();
            let name = llama::expected_model(s)
                .map(|m| self.shown_name(&st, &s.id, &m))
                .unwrap_or_else(|| s.name.clone());
            loading_text(&name, None)
        };
        let mut said_loading = false;
        let mut child = match self.answering(s, &conn) {
            Up::Yes => return Ok(()),
            Up::Loading => {
                note(&loading_line());
                said_loading = true;
                None
            }
            Up::No => {
                if !self.can_start(s) {
                    return Err(format!(
                        "{} did not answer at {}. Is it running?",
                        s.name, s.base_url
                    ));
                }
                let starter = self
                    .starter
                    .as_ref()
                    .ok_or("Helm cannot start servers: none is set up.")?;
                // Every start passes its check first: a Strata whose preset would download a
                // model or its engine is not started, whoever asked (a refresh, Test or a turn).
                starter.preflight(s)?;
                note(&format!("Starting {}…", s.name));
                let _loading = read(&self.gate);
                self.refuse_if_locked()?;
                let started = starter
                    .start(s, self.key_for(&s.id).as_deref())
                    .map_err(|e| format!("{} could not be started: {e}", s.name))?;
                if let Some(rec) = &started.launched {
                    if let Err(e) = self.db.write(|tx| launched::record(tx, &s.id, rec)) {
                        log::warn!("could not record the process of {}: {e}", s.name);
                    }
                }
                started.child
            }
        };
        let wait = if llama {
            self.timings.load_wait
        } else {
            self.timings.start_wait
        };
        let deadline = Instant::now() + wait;
        loop {
            std::thread::sleep(self.timings.start_poll);
            // Unloaded while this start waited: stop waiting. The unload stops what was launched.
            self.refuse_if_locked()?;
            match self.answering(s, &conn) {
                Up::Yes => return Ok(()),
                Up::Loading if !said_loading => {
                    note(&loading_line());
                    said_loading = true;
                }
                Up::Loading | Up::No => {}
            }
            // A launcher that died at once (a bad preset, an install that is not there) should not
            // make the user wait the whole wait to hear about it. A llama.cpp server is the
            // process itself, so any end of it is a failure.
            if let Some(ch) = child.as_mut() {
                if let Ok(Some(status)) = ch.try_wait() {
                    if llama || !status.success() {
                        let how = match status.code() {
                            Some(c) => format!("exited with code {c}"),
                            None => "did not finish normally".to_owned(),
                        };
                        let what = if llama { "its program" } else { "the launcher" };
                        return Err(format!("{} could not be started: {what} {how}.", s.name));
                    }
                }
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "{} was started but was not ready within {} seconds.",
                    s.name,
                    wait.as_secs()
                ));
            }
        }
    }

    /// Stop the llama.cpp process Helm recorded starting for `s`, after checking it is still
    /// that one; the record goes once the process is gone. `None` when there is no record.
    fn stop_recorded(&self, s: &Server) -> Option<Result<Ended, String>> {
        let rec = self
            .db
            .snapshot(|tx| launched::get(tx, &s.id))
            .ok()
            .flatten()?;
        let Some(stopper) = self.stopper() else {
            return Some(Err("Helm can't stop servers in this run".into()));
        };
        let out = stopper.stop_launched(s, &rec);
        if out.is_ok() {
            if let Err(e) = self.db.write(|tx| launched::forget(tx, &s.id)) {
                log::warn!("could not remove the process record of {}: {e}", s.name);
            }
            // Its process held its model: nothing of it is loaded now.
            self.mark_unloaded(&s.id, None);
        }
        Some(out)
    }

    // ---- the catalogue ----------------------------------------------------------------------

    /// Ask every enabled server what it has, remember the answers and say so. Servers are asked
    /// side by side with short timeouts; one that does not answer shows as unreachable and keeps
    /// the models last seen on it.
    pub fn refresh(&self) -> Vec<LocalModelInfo> {
        let st = self.settings();
        if self.locked() {
            // Nobody is asked while local models are unloaded: the cached list, marked down.
            return self.rows(&st, &self.seen());
        }
        let before = self.seen();
        let results: Vec<(String, SeenServer)> = std::thread::scope(|sc| {
            let handles: Vec<_> = st
                .servers
                .iter()
                .filter(|s| s.enabled)
                .map(|s| {
                    let prev = before.servers.get(&s.id).cloned();
                    (s.id.clone(), sc.spawn(|| self.fetch(&st, s, prev, true)))
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|(id, h)| h.join().ok().map(|r| (id, r)))
                .collect()
        });
        self.remember(results);
        self.emit();
        self.rows(&st, &self.seen())
    }

    /// Ask one server what it has. With `may_start`, a Strata set to start when needed is started
    /// to answer (a full refresh); without, a server that is down is reported down.
    fn fetch(
        &self,
        st: &LocalSettings,
        s: &Server,
        prev: Option<SeenServer>,
        may_start: bool,
    ) -> SeenServer {
        SeenServer {
            checked_at: Some(helm_core::now_ms()),
            ..self.ask(st, s, prev, may_start)
        }
    }

    fn ask(
        &self,
        st: &LocalSettings,
        s: &Server,
        prev: Option<SeenServer>,
        may_start: bool,
    ) -> SeenServer {
        let kept =
            |reachable: bool, note: Option<String>| kept_models(prev.as_ref(), reachable, note);
        let down = |why: String| kept(false, Some(why));
        let conn = match self.conn_or_say(s) {
            Ok(c) => c,
            Err(e) => return down(e),
        };
        // What a model was last said to do with pictures, kept when this answer says nothing.
        let said_before = |model: &str| {
            prev.as_ref()
                .and_then(|p| p.models.iter().find(|m| m.model == model))
                .and_then(|m| m.vision)
        };
        match s.kind {
            LocalServerKind::Ollama => {
                let tags = match srv::ollama_tags(&self.http, &conn) {
                    Ok(t) => t,
                    Err(e) => return down(e.say(&s.name, &s.base_url)),
                };
                let resident = srv::ollama_ps(&self.http, &conn).ok();
                if let Some(ps) = &resident {
                    self.note_memory(ps);
                }
                let base: Vec<&srv::Installed> =
                    tags.iter().filter(|t| !srv::is_variant(&t.name)).collect();
                let natives = self.natives(s, &conn, &base);
                let models = base
                    .iter()
                    .zip(natives)
                    .map(|(t, shown)| SeenModel {
                        model: t.name.clone(),
                        // The window Helm will ask for: its setting, held to what the model supports.
                        context_tokens: Some(match shown.and_then(|x| x.context) {
                            Some(n) => n.min(u64::from(st.ollama_context)),
                            None => u64::from(st.ollama_context),
                        }),
                        // What the model itself supports, past the window Helm asks for.
                        train_max: shown.and_then(|x| x.context),
                        can_chat: shown.is_none_or(|x| x.can_chat),
                        vision: shown
                            .and_then(|x| x.vision)
                            .or_else(|| said_before(&t.name)),
                        size_bytes: (t.size > 0).then_some(t.size),
                        loaded: resident.as_ref().map(|ps| {
                            ps.iter().any(|r| {
                                srv::norm(srv::variant_base(&r.name)) == srv::norm(&t.name)
                            })
                        }),
                    })
                    .collect();
                SeenServer {
                    reachable: true,
                    checked_at: None,
                    note: None,
                    models,
                }
            }
            LocalServerKind::Strata => {
                let probed = if may_start {
                    self.strata_probe(s, &conn, &|_| {})
                } else {
                    srv::strata_loaded(&self.http, &conn).map_err(|e| e.say(&s.name, &s.base_url))
                };
                let loaded = match probed {
                    Ok(l) => l,
                    Err(e) => return down(e),
                };
                // A Strata answers an empty list until its load is done, and a list it cannot
                // give at all says the same. Neither is a claim that it holds nothing, so the
                // models last seen stand rather than being dropped: a model does not read as
                // gone because the server has not said yet. Only a server that gave no list at
                // all is told to be given a model name.
                let asked = srv::strata_models(&self.http, &conn);
                let silent = asked.is_none();
                let listed = asked
                    .filter(|l| !l.is_empty())
                    .or_else(|| s.model.clone().map(|m| vec![srv::Listed::named(m)]));
                let Some(listed) = listed else {
                    return kept(
                        true,
                        silent.then(|| {
                            format!(
                                "{} did not list its models. Give it a model name in Settings > Local models.",
                                s.name
                            )
                        }),
                    );
                };
                // A model that does not name its own window takes the server's, which `/health`
                // reports as `max_context`. Without it the worker would run the chat with no
                // known ceiling and the server would hit the wall instead of compacting in time.
                // The same answer says whether the server has a picture reader, for a model
                // whose list entry does not say what it takes in.
                let health = if listed
                    .iter()
                    .any(|m| m.context.is_none() || m.vision.is_none())
                {
                    srv::strata_health(&self.http, &conn)
                } else {
                    None
                };
                let (window, images) = (
                    health.and_then(|h| h.context),
                    health.and_then(|h| h.images),
                );
                let models = listed
                    .into_iter()
                    .map(|m| SeenModel {
                        loaded: Some(loaded.iter().any(|l| l == "*" || l == &m.id)),
                        context_tokens: m.context.or(window),
                        train_max: m.train_max,
                        can_chat: m.can_chat,
                        vision: m.vision.or(images).or_else(|| said_before(&m.id)),
                        model: m.id,
                        size_bytes: None,
                    })
                    .collect();
                SeenServer {
                    reachable: true,
                    checked_at: None,
                    note: None,
                    models,
                }
            }
            LocalServerKind::Llamacpp => self.fetch_llama(s, &conn, prev.as_ref(), down),
        }
    }

    /// A refresh of a llama.cpp server. It never starts one: a server that is down and that Helm
    /// starts when needed shows the model it would serve, as startable; one Helm only talks to
    /// keeps the models last seen, greyed.
    fn fetch_llama(
        &self,
        s: &Server,
        conn: &Conn,
        prev: Option<&SeenServer>,
        down: impl Fn(String) -> SeenServer,
    ) -> SeenServer {
        let health = match srv::llama_health(&self.http, conn) {
            Ok(h) => h,
            Err(CallError::Unreachable(_)) if llama::managed(s) => {
                let Some(model) = llama::expected_model(s) else {
                    return down(format!("{} is not running.", s.name));
                };
                let last = prev.and_then(|p| p.models.iter().find(|m| m.model == model));
                let known = last.and_then(|m| m.context_tokens);
                // What it said about pictures and its training maximum last time it ran still
                // holds while it is down.
                let (vision, train_max) =
                    (last.and_then(|m| m.vision), last.and_then(|m| m.train_max));
                return SeenServer {
                    reachable: false,
                    checked_at: None,
                    note: Some(format!(
                        "{} is not running. Helm starts it when a chat needs it.",
                        s.name
                    )),
                    models: vec![SeenModel {
                        // The window it will start with is the one its launch words set now: the
                        // last one seen may be from before those words changed.
                        context_tokens: llama::context_from_args(s).or(known),
                        train_max,
                        model,
                        size_bytes: None,
                        loaded: Some(false),
                        can_chat: true,
                        vision,
                    }],
                };
            }
            Err(e) => return down(e.say(&s.name, &s.base_url)),
        };
        // As with Strata: a list of no models says nothing about what the server holds, so the
        // models last seen stand rather than being dropped.
        let listed = srv::llama_models(&self.http, conn)
            .filter(|l| !l.is_empty())
            .or_else(|| llama::expected_model(s).map(|m| vec![srv::Listed::named(m)]));
        let Some(listed) = listed else {
            return kept_models(
                prev,
                true,
                Some(format!(
                    "{} did not list its models. Give it a model name in Settings > Local models.",
                    s.name
                )),
            );
        };
        let props = srv::llama_props(&self.http, conn);
        let window = props
            .and_then(|p| p.context)
            .or_else(|| llama::context_from_args(s));
        SeenServer {
            reachable: true,
            checked_at: None,
            note: None,
            models: listed
                .into_iter()
                .map(|m| SeenModel {
                    // One model per process: what it lists is what it holds.
                    loaded: Some(health == srv::Health::Ready),
                    context_tokens: m.context.or(window),
                    train_max: m.train_max,
                    can_chat: m.can_chat,
                    vision: m.vision.or(props.and_then(|p| p.vision)).or_else(|| {
                        prev.and_then(|p| p.models.iter().find(|x| x.model == m.id))
                            .and_then(|x| x.vision)
                    }),
                    model: m.id,
                    size_bytes: None,
                })
                .collect(),
        }
    }

    /// What each installed model's `show` says (its own window, whether it can chat), asked a few
    /// at a time and remembered.
    fn natives(
        &self,
        s: &Server,
        conn: &Conn,
        models: &[&srv::Installed],
    ) -> Vec<Option<srv::Shown>> {
        let key = |m: &srv::Installed| format!("{}\u{0}{}\u{0}{}", s.id, m.name, m.size);
        let mut out: Vec<Option<Option<srv::Shown>>> = models
            .iter()
            .map(|m| lock(&self.native).get(&key(m)).copied())
            .collect();
        let missing: Vec<usize> = (0..models.len()).filter(|i| out[*i].is_none()).collect();
        for chunk in missing.chunks(8) {
            let found: Vec<(usize, Option<srv::Shown>)> = std::thread::scope(|sc| {
                chunk
                    .iter()
                    .map(|&i| {
                        (
                            i,
                            sc.spawn(move || srv::ollama_show(&self.http, conn, &models[i].name)),
                        )
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|(i, h)| (i, h.join().ok().flatten()))
                    .collect()
            });
            for (i, v) in found {
                lock(&self.native).insert(key(models[i]), v);
                out[i] = Some(v);
            }
        }
        out.into_iter().map(|o| o.flatten()).collect()
    }

    fn note_memory(&self, ps: &[srv::Resident]) {
        let mut v = lock(&self.vram);
        for r in ps.iter().filter(|r| r.size_vram > 0) {
            v.insert(
                srv::norm(srv::variant_base(&r.name)).to_owned(),
                r.size_vram,
            );
        }
    }

    /// The models the enabled servers last listed, as (server name, model, id, default name).
    /// Default names that clash take their next distinguishing word, across servers.
    fn listed(&self, st: &LocalSettings, seen: &Seen) -> Vec<(String, String, String, String)> {
        let mut out: Vec<(String, String, String)> = Vec::new();
        for s in st.servers.iter().filter(|s| s.enabled) {
            for m in seen.servers.get(&s.id).into_iter().flat_map(|l| &l.models) {
                out.push((
                    s.name.clone(),
                    m.model.clone(),
                    helm_chats::local::id(&s.id, &m.model),
                ));
            }
        }
        let defaults =
            names::default_aliases(&out.iter().map(|o| o.1.as_str()).collect::<Vec<_>>());
        out.into_iter()
            .zip(defaults)
            .map(|((server, model, id), d)| (server, model, id, d))
            .collect()
    }

    /// What the picker calls `model` of this server, which is also what a sentence calls it: the
    /// name the person gave it, else its short one.
    fn shown_name(&self, st: &LocalSettings, server_id: &str, model: &str) -> String {
        let model = srv::variant_base(model);
        let id = helm_chats::local::id(server_id, model);
        if let Some(name) = st.aliases.get(&id) {
            return name.clone();
        }
        self.listed(st, &self.seen())
            .into_iter()
            .find(|m| m.2 == id)
            .map_or_else(|| names::default_alias(model), |m| m.3)
    }

    /// The picker's rows. While local models are unloaded every row shows as down and unloaded.
    fn rows(&self, st: &LocalSettings, seen: &Seen) -> Vec<LocalModelInfo> {
        let locked = self.locked();
        let now = helm_core::now_ms();
        let defaults: BTreeMap<String, String> = self
            .listed(st, seen)
            .into_iter()
            .map(|(_, _, id, d)| (id, d))
            .collect();
        st.servers
            .iter()
            .filter(|s| s.enabled)
            .flat_map(|s| {
                let last = seen.servers.get(&s.id);
                let reachable = !locked && last.is_some_and(|l| l.reachable);
                // "Loaded" is believed only from a recent answer of a server that answered: an
                // old one (a cache from an earlier run, a model unloaded behind Helm's back since)
                // counts as unknown until the server is asked again.
                let fresh = reachable
                    && last
                        .and_then(|l| l.checked_at)
                        .is_some_and(|t| now - t <= LOADED_FRESH_MS);
                let (aliases, defaults) = (&st.aliases, &defaults);
                last.into_iter()
                    .flat_map(move |l| l.models.iter())
                    .map(move |m| {
                        let id = helm_chats::local::id(&s.id, &m.model);
                        let name = aliases
                            .get(&id)
                            .or_else(|| defaults.get(&id))
                            .cloned()
                            .unwrap_or_else(|| m.model.clone());
                        let best_for = best_for_line(st, &id, &m.model);
                        LocalModelInfo {
                            hidden: hidden_by(st, &id, &m.model, &name, m.can_chat).is_some(),
                            best_for,
                            id: id.clone(),
                            name,
                            model: m.model.clone(),
                            server: s.name.clone(),
                            kind: s.kind,
                            // What the server last said (window) and what the user set beside
                            // this row (comfort size, suggested step-up).
                            context_tokens: m.context_tokens,
                            comfort_tokens: st.comfort.get(&id).copied(),
                            step_up: st.step_up.get(&id).cloned(),
                            size_bytes: m.size_bytes,
                            loaded: match (locked, m.loaded) {
                                (true, _) => Some(false),
                                (false, Some(true)) if !fresh => None,
                                (false, l) => l,
                            },
                            reachable,
                            // A Strata or llama.cpp server that did not answer but starts when used:
                            // the picker can offer it.
                            startable: !reachable && self.can_start(s),
                        }
                    })
            })
            .collect()
    }

    /// The servers that are set up but switched off: the picker names each in one greyed row.
    fn off(&self) -> Vec<helm_chats::types::OffServer> {
        self.settings()
            .servers
            .iter()
            .filter(|s| !s.enabled)
            .map(|s| helm_chats::types::OffServer {
                id: s.id.clone(),
                name: s.name.clone(),
            })
            .collect()
    }

    /// Sentences worth showing under the model list: servers that answered but have something to
    /// say (for example they did not list their models). While local models are unloaded, the
    /// lock's sentence comes first.
    pub fn notes(&self) -> Vec<String> {
        self.refusal()
            .into_iter()
            .chain(self.server_notes())
            .collect()
    }

    /// The same without the lock's sentence, for the model picker, which marks the lock itself.
    pub fn server_notes(&self) -> Vec<String> {
        let st = self.settings();
        let seen = self.seen();
        st.servers
            .iter()
            .filter(|s| s.enabled)
            .filter_map(|s| {
                seen.servers
                    .get(&s.id)
                    .filter(|l| l.reachable)
                    .and_then(|l| l.note.clone())
            })
            .collect()
    }

    // ---- Test -------------------------------------------------------------------------------

    /// Is the server there? One request, short timeout; reports a sentence either way.
    pub fn test(&self, server_id: &str) -> Result<TestResult, String> {
        let st = self.settings();
        let s = st
            .servers
            .iter()
            .find(|s| s.id == server_id)
            .ok_or("That server is not set up.")?;
        if let Some(message) = self.refusal() {
            return Ok(TestResult {
                ok: false,
                message,
                models: None,
            });
        }
        let result = match self.conn_or_say(s) {
            Err(e) => Err(e),
            Ok(conn) => match s.kind {
                LocalServerKind::Ollama => srv::ollama_tags(&self.http, &conn)
                    .map(|t| {
                        let n = t.iter().filter(|m| !srv::is_variant(&m.name)).count() as u32;
                        (
                            format!(
                                "{} answered: {n} model{} installed.",
                                s.name,
                                if n == 1 { "" } else { "s" }
                            ),
                            Some(n),
                        )
                    })
                    .map_err(|e| e.say(&s.name, &s.base_url)),
                LocalServerKind::Strata => self.strata_probe(s, &conn, &|_| {}).map(|l| {
                    let msg = match l.iter().find(|x| x.as_str() != "*") {
                        Some(m) => format!("{} answered: {m} is loaded.", s.name),
                        None if l.is_empty() => {
                            format!("{} answered: nothing is loaded.", s.name)
                        }
                        None => format!("{} answered: a model is loaded.", s.name),
                    };
                    (msg, None)
                }),
                LocalServerKind::Llamacpp => self.test_llama(s, &conn),
            },
        };
        // A llama.cpp server that is down but that Helm starts when needed passes its Test
        // without being started: it is still not answering.
        let idle =
            s.kind == LocalServerKind::Llamacpp && result.as_ref().is_ok_and(|(_, n)| n.is_none());
        let (ok, message, models) = match result {
            Ok((m, n)) => (true, m, n),
            Err(m) => (false, m, None),
        };
        let reachable = ok && !idle;
        let last = self.seen().servers.get(&s.id).cloned().unwrap_or_default();
        self.remember(vec![(
            s.id.clone(),
            SeenServer {
                reachable,
                note: (!reachable).then(|| message.clone()),
                models: last.models,
                // A Test does not ask what is loaded: what was last said about that keeps its
                // own time.
                checked_at: last.checked_at,
            },
        )]);
        self.emit();
        Ok(TestResult {
            ok,
            message,
            models,
        })
    }

    /// A llama.cpp server's Test. It never starts the server: when it is down and Helm starts it
    /// when needed, the program and model files are checked instead. When it answers: what it
    /// serves, and whether it speaks the messages route a chat needs.
    fn test_llama(&self, s: &Server, conn: &Conn) -> Result<(String, Option<u32>), String> {
        match srv::llama_health(&self.http, conn) {
            Err(CallError::Unreachable(_)) if llama::managed(s) => {
                let missing = [
                    ("program", &s.program),
                    ("model file", &s.model_file),
                    ("draft model file", &s.draft_file),
                ]
                .into_iter()
                .find_map(|(what, p)| {
                    p.as_deref()
                        .filter(|p| !std::path::Path::new(p).is_file())
                        .map(|p| (what, p))
                });
                match missing {
                    Some((what, p)) => Err(format!(
                        "{} is not running, and its {what} was not found at {p}.",
                        s.name
                    )),
                    None => Ok((
                        format!(
                            "{} is not running. Its program and model file are there: Helm starts it when a chat needs it.",
                            s.name
                        ),
                        None,
                    )),
                }
            }
            Err(e) => Err(e.say(&s.name, &s.base_url)),
            Ok(srv::Health::Loading) => Ok((
                format!("{} answered: it is still loading its model.", s.name),
                Some(0),
            )),
            Ok(srv::Health::Empty) => Ok((
                format!("{} answered: its model loads when a chat needs it.", s.name),
                srv::llama_models(&self.http, conn).map(|l| l.len() as u32),
            )),
            Ok(srv::Health::Ready) => {
                let listed = srv::llama_models(&self.http, conn).unwrap_or_default();
                let names: Vec<&str> = listed.iter().map(|m| m.id.as_str()).collect();
                let probe = names
                    .first()
                    .map(|m| (*m).to_owned())
                    .or_else(|| llama::expected_model(s))
                    .unwrap_or_else(|| "model".to_owned());
                let serving = if names.is_empty() {
                    format!("{} answered but did not list its model.", s.name)
                } else {
                    format!("{} answered: it serves {}.", s.name, names.join(", "))
                };
                let route = match srv::llama_speaks_messages(&self.http, conn, &probe) {
                    Some(true) => "",
                    Some(false) => " It does not answer Anthropic-style /v1/messages requests, so chats can't run on it: a newer llama.cpp build has them.",
                    None => " Helm could not tell whether it answers /v1/messages requests, which chats need.",
                };
                // Whether it loaded a vision projector: a chat on a model that cannot see sends
                // a picture as a file path, so the Test says so rather than leave it a surprise.
                let vision = srv::llama_props(&self.http, conn).and_then(|p| p.vision);
                for name in &names {
                    self.note_vision(&s.id, name, vision);
                }
                let pictures = match vision {
                    Some(false) => " It has no vision projector, so a picture sent to a chat on it goes as a file path, not as an image.",
                    _ => "",
                };
                Ok((
                    format!("{serving}{route}{pictures}"),
                    Some(names.len() as u32),
                ))
            }
        }
    }

    // ---- before and after a turn --------------------------------------------------------------

    fn busy_on(&self, server_id: &str, except_chat: &str) -> Vec<(String, String)> {
        self.working_on(server_id, except_chat)
            .into_iter()
            .map(|(_, title, model)| (title, model))
            .collect()
    }

    /// The chats other than `except_chat` working on `server_id` right now (starting, answering or
    /// stopping, and not waiting in the queue): id, title and model.
    fn working_on(&self, server_id: &str, except_chat: &str) -> Vec<(String, String, String)> {
        self.db
            .snapshot(|tx| {
                let mut st = tx.prepare(
                    "SELECT c.id, c.title, c.model FROM chats c
                     LEFT JOIN chat_activity a ON a.chat_id = c.id
                     WHERE c.provider = ?1 AND c.archived = 0 AND c.id <> ?2
                       AND c.status IN ('starting', 'running', 'stopping')
                       AND (a.state IS NULL OR json_extract(a.state, '$.kind') <> 'queued')",
                )?;
                let rows = st.query_map([server_id, except_chat], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default()
    }

    /// The chat that has the graphics card while a turn on `server_id` would want it: a chat other
    /// than `chat_id` working on another enabled server. One local text model holds the card at a
    /// time, so a model on `server_id` could only load once that turn ends (the memory check
    /// would wait for it and then refuse). Quick: no server is asked.
    fn card_taken(&self, chat_id: &str, server_id: &str) -> Option<helm_chats::local::CardBusy> {
        // Where a service shares out the card, a turn goes ahead and waits there.
        if self.locked() || self.card.as_ref().is_some_and(|c| c.answered()) {
            return None;
        }
        let st = self.settings();
        if !st.servers.iter().any(|s| s.id == server_id && s.enabled) {
            return None;
        }
        let (other, (id, title, model)) = st
            .servers
            .iter()
            .filter(|o| o.enabled && o.id != server_id)
            .find_map(|o| {
                self.working_on(&o.id, chat_id)
                    .into_iter()
                    .next()
                    .map(|w| (o, w))
            })?;
        let name = self.shown_name(&st, &other.id, &model);
        Some(helm_chats::local::CardBusy {
            title: if title.trim().is_empty() {
                id.clone()
            } else {
                title
            },
            chat_id: id,
            model: name,
        })
    }

    /// Whether a chat other than `chat_id` is working on `model` of `server` right now (on a
    /// Strata server, which holds one model at a time, any chat on it counts).
    fn others_working_on(&self, server: &Server, model: &str, chat_id: &str) -> bool {
        self.busy_on(&server.id, chat_id)
            .iter()
            .any(|(_, m)| match server.kind {
                LocalServerKind::Ollama => srv::norm(m) == srv::norm(model),
                LocalServerKind::Strata | LocalServerKind::Llamacpp => true,
            })
    }

    /// Unload the idle models on every enabled server except `except` (all of them when it is
    /// `None`). A model a chat is answering in (not counting `chat_id`) is left alone and named
    /// instead. Returns how many unloads went through, and the first model left alone.
    fn unload_idle(
        &self,
        st: &LocalSettings,
        except: Option<&str>,
        chat_id: &str,
    ) -> (u32, Option<(String, String)>) {
        let mut asked = 0;
        let mut blocker: Option<(String, String)> = None;
        for other in st
            .servers
            .iter()
            .filter(|o| o.enabled && Some(o.id.as_str()) != except)
        {
            let Ok(conn) = self.conn(other) else { continue };
            if other.kind == LocalServerKind::Llamacpp {
                // Its process holds its model: only one Helm started can be stopped to free it.
                if matches!(
                    srv::llama_health(&self.http, &conn),
                    Err(CallError::Unreachable(_)) | Ok(srv::Health::Empty)
                ) {
                    continue;
                }
                if let Some((title, _)) = self.busy_on(&other.id, chat_id).first() {
                    blocker.get_or_insert((other.name.clone(), title.clone()));
                    continue;
                }
                match self.stop_recorded(other) {
                    Some(Ok(Ended::Stopped)) => asked += 1,
                    Some(Ok(Ended::NotRunning)) => {}
                    Some(Err(e)) => log::warn!("could not stop {}: {e}", other.name),
                    None => log::info!(
                        "{} holds graphics memory but was left running: Helm did not start it",
                        other.name
                    ),
                }
                continue;
            }
            let loaded: Vec<String> = match other.kind {
                LocalServerKind::Ollama => match srv::ollama_ps(&self.http, &conn) {
                    Ok(ps) => {
                        self.note_memory(&ps);
                        ps.into_iter().map(|r| r.name).collect()
                    }
                    Err(_) => continue,
                },
                LocalServerKind::Strata | LocalServerKind::Llamacpp => {
                    match srv::strata_loaded(&self.http, &conn) {
                        Ok(l) => l,
                        Err(_) => continue,
                    }
                }
            };
            let busy = self.busy_on(&other.id, chat_id);
            for name in loaded {
                let working = busy.iter().find(|(_, m)| match other.kind {
                    LocalServerKind::Ollama => srv::norm(m) == srv::norm(srv::variant_base(&name)),
                    // Strata holds one model at a time: any chat on it is using it.
                    LocalServerKind::Strata | LocalServerKind::Llamacpp => true,
                });
                if let Some((title, _)) = working {
                    blocker.get_or_insert((other.name.clone(), title.clone()));
                    continue;
                }
                let done = match other.kind {
                    LocalServerKind::Ollama => srv::ollama_unload(&self.http, &conn, &name),
                    LocalServerKind::Strata | LocalServerKind::Llamacpp => {
                        srv::strata_unload(&self.http, &conn)
                    }
                };
                match done {
                    Ok(()) => {
                        asked += 1;
                        let one = (other.kind == LocalServerKind::Ollama).then_some(name.as_str());
                        self.mark_unloaded(&other.id, one);
                    }
                    Err(e) => log::warn!(
                        "could not unload {name} on {}: {}",
                        other.name,
                        e.say(&other.name, &other.base_url)
                    ),
                }
            }
        }
        (asked, blocker)
    }

    /// Make the card ready for `need` bytes of a model about to load: one local text model holds
    /// the card at a time, so the idle models on every other server are unloaded whatever the
    /// free memory says. A model that is mid-reply keeps the card until its chat finishes: the
    /// load waits for it a while (asking again each time the card is read) and is then refused,
    /// never started beside it. Once the others are gone, the wait for memory aims to leave the
    /// speech reserve free as well when the model did not fit before, so speech-to-text still
    /// fits beside it; the reserve on its own never unloads a model. `Err` when a model that is
    /// mid-reply is what stands in the way, or when local models were unloaded meanwhile.
    fn make_room(
        &self,
        st: &LocalSettings,
        server: &Server,
        display: &str,
        need: u64,
        chat_id: &str,
    ) -> Result<(), String> {
        let fits = self.gpu.free_bytes().is_none_or(|f| need <= f);
        let (mut unloaded, mut blocker) = self.unload_idle(st, Some(server.id.as_str()), chat_id);
        let deadline = Instant::now() + self.timings.memory_wait;
        while let Some((other, title)) = &blocker {
            self.refuse_if_locked()?;
            if Instant::now() >= deadline {
                return Err(format!(
                    "{display} can't load while {other} is answering in {title}. Send again when it finishes."
                ));
            }
            std::thread::sleep(self.timings.memory_poll);
            let (more, still) = self.unload_idle(st, Some(server.id.as_str()), chat_id);
            unloaded += more;
            blocker = still;
        }
        // A server hands its memory back a moment after an unload. The reserve is only waited
        // for when something was unloaded to make room for a model that did not fit: otherwise
        // waiting could not change it, or the model has its room already.
        let goal = if unloaded > 0 && !fits {
            need + self.speech_reserve(st)
        } else {
            need
        };
        let deadline = Instant::now() + self.timings.memory_wait;
        loop {
            self.refuse_if_locked()?;
            if self.gpu.free_bytes().is_none_or(|f| goal <= f) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                // Nothing more Helm can free, or the model fits without the reserve: let the
                // server try, as it would without Helm.
                return Ok(());
            }
            std::thread::sleep(self.timings.memory_poll);
        }
    }

    /// The model's own script, before Helm checks memory for it. `Some(sentence)` when it failed.
    fn run_before(
        &self,
        st: &LocalSettings,
        server: &Server,
        model: &str,
        chat_id: &str,
    ) -> Option<String> {
        let runner = self.scripts.as_deref()?;
        let script = st
            .scripts_for(&server.id, model)
            .map(|s| s.before.trim())
            .filter(|s| !s.is_empty())?;
        run_model_script(
            runner,
            &self.script_notes,
            Phase::Before,
            server,
            (model, &self.shown_name(st, &server.id, model)),
            chat_id,
            script,
        )
    }

    /// Run the model's "before" script, if it has one, telling the chat while it runs and when
    /// it fails. Only a turn that needs the model loaded runs it, ahead of Helm's own memory
    /// check (which still runs after): a model that is already loaded has had its script, and a
    /// script that holds something open for the model (a lease on graphics memory) is not asked
    /// again. `Some(sentence)` when it failed.
    fn before_turn(
        &self,
        st: &LocalSettings,
        server: &Server,
        model: &str,
        chat_id: &str,
        progress: &dyn Fn(&str),
    ) -> Option<String> {
        self.scripts.as_ref()?;
        st.scripts_for(&server.id, model)
            .filter(|s| !s.before.trim().is_empty())?;
        let name = self.shown_name(st, &server.id, model);
        progress(&format!("Running the script for {name}…"));
        let failed = self.run_before(st, server, model, chat_id);
        if let Some(f) = &failed {
            progress(f);
        }
        failed
    }

    /// A turn on a model the graphics-card service looks after. It is asked for the model and
    /// answers at once; the worker's first request waits there until the model is loaded. `None`:
    /// no such service, or not its model.
    fn prepare_on_card(
        &self,
        server: &Server,
        turn: &LocalTurn,
        progress: &dyn Fn(&str),
    ) -> Option<Result<String, String>> {
        let card = self.card.as_ref()?;
        let now = card.now()?;
        let model = now.chat_model(server.kind, &turn.model)?;
        let title = self.chat_title(&turn.chat_id).unwrap_or_default();
        let chats = lock(&self.chats).clone();
        let lease = match self
            .card_turns
            .begin(card, &self.db, chats, turn, &title, model)
        {
            Ok(l) => l,
            Err(e) => {
                log::warn!(
                    "the graphics-card service took no turn for {}: {e}",
                    model.id
                );
                return None;
            }
        };
        self.note_turn(
            &server.id,
            &turn.model,
            TurnSaid {
                vision: model.vision,
                window: model.context_tokens,
                train_max: None,
            },
        );
        if let Some(why) = lease.waiting_for() {
            if lease.state == LeaseState::Failed {
                self.card_turns.finished(card, &turn.chat_id);
                return Some(Err(why));
            }
            progress(&why);
        }
        Some(Ok(turn.model.clone()))
    }

    /// The servers whose models the graphics-card service looks after.
    fn on_card<'a>(&self, st: &'a LocalSettings, now: &CardNow) -> Vec<(&'a Server, String, u64)> {
        let seen = self.chat_models_seen(st);
        st.servers
            .iter()
            .filter_map(|s| {
                let model = seen
                    .get(&s.id)?
                    .iter()
                    .find_map(|m| Some((m, now.chat_model(s.kind, m)?)))?;
                Some((s, model.0.clone(), model.1.min_mib))
            })
            .collect()
    }

    fn prepare_ollama(
        &self,
        st: &LocalSettings,
        server: &Server,
        conn: &Conn,
        turn: &LocalTurn,
        progress: &dyn Fn(&str),
    ) -> Result<String, String> {
        let who = |e: CallError| e.say(&server.name, &server.base_url);
        let tags = srv::ollama_tags(&self.http, conn).map_err(who)?;
        let base = tags
            .iter()
            .find(|t| srv::norm(&t.name) == srv::norm(&turn.model))
            .ok_or_else(|| {
                format!(
                    "{} is not installed on {} any more. Pick another model, or pull it again.",
                    turn.model, server.name
                )
            })?;
        // The worker keeps asking for the variant it was launched with; a new worker takes the
        // variant for the context size set now. A launched variant of another model (the chat's
        // model was just changed and its worker is still closing) is not the one to prepare.
        let target = match &turn.launched {
            Some(l) if srv::norm(srv::variant_base(l)) == srv::norm(&turn.model) => l.clone(),
            _ => srv::variant_name(&turn.model, st.ollama_context),
        };
        let ctx = srv::variant_context(&target).unwrap_or(st.ollama_context);
        let made = !tags
            .iter()
            .any(|t| srv::norm(&t.name) == srv::norm(&target));
        if made {
            srv::ollama_create(&self.http, conn, &target, &base.name, ctx).map_err(who)?;
        }
        // The ledger of variants Helm made, so a later step can list the stale ones and hide or
        // delete them. A ledger fault never fails the turn.
        if let Err(e) = self.db.write(|tx| {
            crate::variants::note_variant(tx, &server.id, &target, &base.name, ctx, made)
        }) {
            log::warn!("could not record the variant {target} in the ledger: {e}");
        }
        let resident = srv::ollama_ps(&self.http, conn).map_err(who)?;
        self.note_memory(&resident);
        let loaded = resident
            .iter()
            .any(|r| srv::norm(&r.name) == srv::norm(&target));
        let _one_at_a_time;
        if !loaded {
            let script_failed = self.before_turn(st, server, &turn.model, &turn.chat_id, progress);
            _one_at_a_time = lock(&self.loading);
            progress(&loading_text(
                &self.shown_name(st, &server.id, &turn.model),
                script_failed,
            ));
            let need = lock(&self.vram)
                .get(srv::norm(&turn.model))
                .copied()
                .unwrap_or(base.size / 10 * 12);
            let name = self.shown_name(st, &server.id, &turn.model);
            self.make_room(st, server, &name, need, &turn.chat_id)?;
        }
        // Loads the variant (or only restarts its keep-alive timer when it is already there).
        {
            let _loading = read(&self.gate);
            self.refuse_if_locked()?;
            srv::ollama_load(&self.http, conn, &target, st.keep_alive_minutes).map_err(who)?;
        }
        // Helm's older variants of this model go, unless a running worker still uses one.
        for old in tags.iter().filter(|t| {
            srv::is_variant(&t.name)
                && srv::norm(srv::variant_base(&t.name)) == srv::norm(&turn.model)
                && srv::norm(&t.name) != srv::norm(&target)
                && !turn
                    .in_use
                    .iter()
                    .any(|u| srv::norm(u) == srv::norm(&t.name))
        }) {
            match srv::ollama_delete(&self.http, conn, &old.name) {
                Ok(()) => {
                    if let Err(e) = self
                        .db
                        .write(|tx| crate::variants::forget_variant(tx, &server.id, &old.name))
                    {
                        log::warn!("could not remove {} from the variant ledger: {e}", old.name);
                    }
                }
                Err(e) => log::warn!(
                    "could not remove the older variant {}: {}",
                    old.name,
                    who(e)
                ),
            }
        }
        Ok(target)
    }

    fn prepare_strata(
        &self,
        st: &LocalSettings,
        server: &Server,
        conn: &Conn,
        turn: &LocalTurn,
        progress: &dyn Fn(&str),
    ) -> Result<String, String> {
        // A Strata that is down is started only for a model it is known to serve: on its
        // last-seen list, or (with no list seen) the model its settings name. Any other is
        // refused before anything is launched.
        if self.can_start(server)
            && matches!(
                srv::strata_loaded(&self.http, conn),
                Err(CallError::Unreachable(_))
            )
        {
            let seen = self.seen_list(&server.id);
            if !srv::lists(seen.as_deref(), &turn.model, server.model.as_deref()) {
                return Err(not_served(
                    server,
                    &turn.model,
                    seen.as_deref(),
                    server.model.as_deref(),
                ));
            }
        }
        let loaded = self.strata_probe(server, conn, progress)?;
        // The first request that names a model makes Strata load it, and fetch it when it is not
        // on the machine: a model the server does not list now is never named.
        let listed = srv::strata_models(&self.http, conn);
        if !srv::lists(listed.as_deref(), &turn.model, server.model.as_deref()) {
            return Err(not_served(
                server,
                &turn.model,
                listed.as_deref(),
                server.model.as_deref(),
            ));
        }
        // Its answer to this turn's check is the freshest word on pictures and on the window: the
        // list entry, or else the server's health line. A chat's worker is launched with that
        // window, so a server restarted with another since the last refresh is followed.
        let entry = listed
            .as_deref()
            .and_then(|l| l.iter().find(|m| m.id == turn.model));
        let health = entry
            .is_none_or(|m| m.vision.is_none() || m.context.is_none())
            .then(|| srv::strata_health(&self.http, conn))
            .flatten();
        self.note_turn(
            &server.id,
            &turn.model,
            TurnSaid {
                vision: entry
                    .and_then(|m| m.vision)
                    .or(health.and_then(|h| h.images)),
                window: entry
                    .and_then(|m| m.context)
                    .or(health.and_then(|h| h.context)),
                train_max: entry.and_then(|m| m.train_max),
            },
        );
        if !loaded.iter().any(|l| l == "*" || l == &turn.model) {
            let script_failed = self.before_turn(st, server, &turn.model, &turn.chat_id, progress);
            let _one_at_a_time = lock(&self.loading);
            // The model loads when the first request reaches the server; this line stays up until
            // its first words arrive.
            progress(&loading_text(
                &self.shown_name(st, &server.id, &turn.model),
                script_failed,
            ));
            let need = u64::from(st.strata_need_gb) * GB;
            let name = self.shown_name(st, &server.id, &turn.model);
            self.make_room(st, server, &name, need, &turn.chat_id)?;
        }
        // The model loads when the worker's first request reaches the server: one last look.
        self.refuse_if_locked()?;
        Ok(turn.model.clone())
    }

    /// A turn on a llama.cpp server. When it is down and Helm starts it: the model must be the
    /// one it would serve, the model's script runs, memory is freed for it, and it is started and
    /// waited for through its loading. Then the model must be on its list.
    fn prepare_llamacpp(
        &self,
        st: &LocalSettings,
        server: &Server,
        conn: &Conn,
        turn: &LocalTurn,
        progress: &dyn Fn(&str),
    ) -> Result<String, String> {
        let expected = llama::expected_model(server);
        match srv::llama_health(&self.http, conn) {
            Ok(srv::Health::Ready) => {}
            // The first request loads the model, as on a Strata.
            Ok(srv::Health::Empty) => {
                let script_failed =
                    self.before_turn(st, server, &turn.model, &turn.chat_id, progress);
                let _one_at_a_time = lock(&self.loading);
                progress(&loading_text(&turn.model, script_failed));
                let need = llama::need_bytes(server, st.strata_need_gb);
                self.make_room(st, server, &turn.model, need, &turn.chat_id)?;
            }
            Ok(srv::Health::Loading) => self.start_up(server, progress)?,
            Err(CallError::Unreachable(_)) if self.can_start(server) => {
                // A model it would not serve is refused before minutes of loading start.
                if expected.as_deref() != Some(turn.model.as_str()) {
                    let would = expected.map(|m| vec![srv::Listed::named(m)]);
                    return Err(not_served(server, &turn.model, would.as_deref(), None));
                }
                // A script that fails has already said so on the chat's line; the start goes on.
                let _ = self.before_turn(st, server, &turn.model, &turn.chat_id, progress);
                let _one_at_a_time = lock(&self.loading);
                let need = llama::need_bytes(server, st.strata_need_gb);
                let name = self.shown_name(st, &server.id, &turn.model);
                self.make_room(st, server, &name, need, &turn.chat_id)?;
                self.start_up(server, progress)?;
            }
            Err(e) => return Err(e.say(&server.name, &server.base_url)),
        }
        let listed = srv::llama_models(&self.http, conn);
        if !srv::lists(listed.as_deref(), &turn.model, expected.as_deref()) {
            return Err(not_served(
                server,
                &turn.model,
                listed.as_deref(),
                expected.as_deref(),
            ));
        }
        // It is up and serving this model: whether it loaded a vision projector decides if this
        // turn's message may carry pictures, and the window it set aside is what the chat's
        // worker must compact within, so ask afresh (the server may have been restarted with or
        // without a projector, or with another window, since the last refresh).
        let props = srv::llama_props(&self.http, conn);
        let entry = listed
            .as_deref()
            .and_then(|l| l.iter().find(|m| m.id == turn.model).or(l.first()));
        self.note_turn(
            &server.id,
            &turn.model,
            TurnSaid {
                vision: props.and_then(|p| p.vision),
                window: entry
                    .and_then(|m| m.context)
                    .or(props.and_then(|p| p.context)),
                train_max: entry.and_then(|m| m.train_max),
            },
        );
        self.refuse_if_locked()?;
        Ok(turn.model.clone())
    }
}

/// Whether a server answers now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Up {
    Yes,
    /// A llama.cpp server whose process is up and whose model is still loading.
    Loading,
    No,
}

/// The sentence a turn gets when its model is not one the server serves now.
fn not_served(
    server: &Server,
    model: &str,
    listed: Option<&[srv::Listed]>,
    fallback: Option<&str>,
) -> String {
    let ids: Vec<&str> = std::iter::once(model)
        .chain(match listed {
            Some(l) => l
                .iter()
                .filter(|m| m.can_chat)
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            None => fallback.into_iter().collect(),
        })
        .collect();
    // Named together, so two that would read the same are told apart.
    let names = names::default_aliases(&ids);
    let (model, names) = (&names[0], &names[1..]);
    let fix = match server.kind {
        LocalServerKind::Llamacpp => "or change the server's model file",
        _ => "or check the server",
    };
    match names {
        [] => format!(
            "{} did not list its models, so Helm will not ask it for {model}. Give it a model name in Settings > Local models.",
            server.name
        ),
        [one] => format!(
            "{model} is not what {} is serving (it serves {one}). Pick {one}, {fix} in Settings > Local models.",
            server.name
        ),
        many => format!(
            "{model} is not on {}'s list (it serves {}). Pick one of those, {fix} in Settings > Local models.",
            server.name,
            many.join(", ")
        ),
    }
}

// ---- the graphics-card lock -----------------------------------------------------------------

impl LocalService {
    /// The lock now. Other parts of Helm read this before they offer a local model.
    pub fn lock_state(&self) -> LockState {
        lock(&self.gpu_lock).clone()
    }

    fn locked(&self) -> bool {
        lock(&self.gpu_lock).is_locked()
    }

    /// The sentence a load gets while local models are unloaded.
    fn refusal(&self) -> Option<String> {
        let state = self.lock_state();
        if !state.is_locked() {
            return None;
        }
        state.refusal(self.settings().game_lift_minutes)
    }

    fn refuse_if_locked(&self) -> Result<(), String> {
        match self.refusal() {
            Some(text) => Err(text),
            None => Ok(()),
        }
    }

    /// Embed `texts` with `model` on the Ollama server `server_id`: one vector per text, in order.
    /// Refused with the lock's sentence while the card is reserved; an unreachable server, a
    /// model it does not have, or an answer of the wrong shape is a plain sentence. The call
    /// holds the same gate a model load does, so an unload never runs under it.
    pub fn embed(
        &self,
        server_id: &str,
        model: &str,
        texts: &[String],
    ) -> Result<Vec<Vec<f32>>, String> {
        let _loading = read(&self.gate);
        self.refuse_if_locked()?;
        let st = self.settings();
        let s = st
            .servers
            .iter()
            .find(|s| s.id == server_id && s.enabled)
            .ok_or("That embedding server is not set up.")?;
        if s.kind != LocalServerKind::Ollama {
            return Err(format!("{} cannot embed text.", s.name));
        }
        let conn = self.conn_or_say(s)?;
        let vectors = srv::ollama_embed(&self.http, &conn, model, texts).map_err(|e| match e {
            CallError::Status(404, _) => {
                format!("{} does not have the model {model}.", s.name)
            }
            other => other.say(&s.name, &s.base_url),
        })?;
        if vectors.len() != texts.len() {
            return Err(format!("{} sent back the wrong number of vectors.", s.name));
        }
        Ok(vectors)
    }

    /// Whether a chat on a local model is answering a turn now. Background work such as indexing
    /// waits while one is.
    pub fn local_chat_busy(&self) -> bool {
        self.db
            .snapshot(|tx| {
                tx.query_row(
                    &format!(
                        "SELECT EXISTS (SELECT 1 FROM chats
                         WHERE {} AND archived = 0
                           AND status IN ('starting', 'running', 'stopping'))",
                        helm_chats::local::uses_card_sql("provider")
                    ),
                    [],
                    |r| r.get::<_, bool>(0),
                )
            })
            .unwrap_or(false)
    }

    /// The lock as Settings and the model picker show it.
    pub fn lock_view(&self) -> LockView {
        let st = self.settings();
        let state = self.lock_state();
        // The button is for a server that is on and has shown at least one model: the stored
        // catalogue says so, without asking any server.
        let seen = self.seen();
        let any_local = st.servers.iter().any(|s| {
            s.enabled
                && seen
                    .servers
                    .get(&s.id)
                    .is_some_and(|v| !v.models.is_empty())
        });
        let hold = self.hold_now();
        let p = lock(&self.progress);
        LockView {
            state: match state {
                LockState::On => LockKind::On,
                LockState::Manual { .. } => LockKind::Manual,
                LockState::Game { .. } => LockKind::Game,
            },
            since: state.since(),
            game: state.game().map(str::to_owned),
            working: p.pending > 0,
            loading: [&self.loading, &self.starting]
                .iter()
                .any(|m| matches!(m.try_lock(), Err(std::sync::TryLockError::WouldBlock))),
            report: p.report.clone(),
            any_local,
            lift_minutes: st.game_lift_minutes,
            restart_task: st.restart_task.clone(),
            hold_reason: hold.as_ref().map(|h| h.reason.clone()),
            hold_until: hold.as_ref().map(|h| h.until),
            hold_by: hold.and_then(|h| self.chat_title(&h.owner?)),
        }
    }

    /// A chat's title, when it has one.
    fn chat_title(&self, id: &str) -> Option<String> {
        self.db
            .snapshot(|tx| {
                tx.query_row("SELECT title FROM chats WHERE id = ?1", [id], |r| {
                    r.get::<_, Option<String>>(0)
                })
            })
            .ok()
            .flatten()
            .filter(|t| !t.trim().is_empty())
    }

    pub(crate) fn emit_lock(&self) {
        self.events.emit(AppEvent::new(LOCK_EVENT));
        // The picker's rows change with the lock.
        self.emit();
    }

    /// Whether the chat that set a hold is gone or archived (a `None` owner — a hold the person
    /// set from the app — never counts as gone). Read-only: what it finds, [`Self::hold_tick`]
    /// clears soon after.
    fn owner_gone(&self, owner: Option<&str>) -> bool {
        let Some(o) = owner else { return false };
        // A failed read counts as "owner alive": a snapshot that could not run must not delete
        // a valid hold. And an archived owner is gone only if no roll-over chain of successors
        // leads back to a live chat — a roll-over archives the owner but the chat lives on in
        // its successor, which still holds the card.
        !self
            .db
            .snapshot(|tx| {
                tx.query_row(
                    "WITH RECURSIVE chain(id, archived, next) AS (
                        SELECT id, archived, next_session_id FROM chats WHERE id = ?1
                        UNION ALL
                        SELECT c.id, c.archived, c.next_session_id
                          FROM chats c JOIN chain h ON c.id = h.next
                         WHERE h.archived != 0 AND h.next IS NOT NULL
                     )
                     SELECT EXISTS(SELECT 1 FROM chain WHERE archived = 0)",
                    [o],
                    |r| r.get::<_, bool>(0),
                )
            })
            .unwrap_or(true)
    }

    /// The hold in force right now: still inside its time and, if a chat set it, that chat is
    /// still alive. A hold found ended here is not written away — the watch thread's next tidy
    /// does that once, and hands over what waited for the card.
    fn hold_now(&self) -> Option<crate::hold::Hold> {
        let h = self.hold.current(helm_core::now_ms())?;
        (!self.owner_gone(h.owner.as_deref())).then_some(h)
    }

    /// The watch thread's tidy for the card note: a hold whose time has run out or whose owner
    /// ended or was archived is removed (memory and stored row), and whatever waited for the
    /// card goes to its chats. Nothing else here touches the hold, so one pass per poll is enough.
    pub(crate) fn hold_tick(&self, now: i64) {
        let Some(raw) = self.hold.peek() else { return };
        if raw.until > now && !self.owner_gone(raw.owner.as_deref()) {
            return;
        }
        self.hold.clear();
        if let Err(e) = self.db.write(|tx| crate::hold::store(tx, None)) {
            log::warn!("the ended GPU hold could not be removed from storage: {e}");
        }
        self.emit_lock();
        self.dispatch_held();
    }

    /// Tell the chats (when attached) to hand over messages that waited for the card.
    pub(crate) fn dispatch_held(&self) {
        if let Some(c) = lock(&self.chats).clone() {
            c.dispatch_held();
        }
    }

    fn begin_work(&self) {
        let mut p = lock(&self.progress);
        p.pending += 1;
        p.report.clear();
    }

    fn end_work(&self, report: Vec<String>) {
        {
            let mut p = lock(&self.progress);
            p.pending = p.pending.saturating_sub(1);
            if !report.is_empty() {
                p.report = report;
            }
        }
        self.emit_lock();
    }

    /// The task runner, when one may be used: never with the test override in effect.
    fn task_runner(&self) -> Option<Arc<dyn RestartTask>> {
        self.task.clone().filter(|_| test_override().is_none())
    }

    /// The server stopper, under the same rule.
    fn stopper(&self) -> Option<Arc<dyn ServerStarter>> {
        self.starter.clone().filter(|_| test_override().is_none())
    }

    /// Unload local models by hand: the lock is stored at once, so from here on every load is
    /// refused, and the rest runs off this thread. While a game holds the lock, this turns it
    /// into a manual one (the unloading is already done), so models stay off after the game
    /// closes. Refused when the lock is already manual.
    pub fn unload(self: &Arc<Self>) -> Result<LockView, String> {
        self.lock_if_on(
            LockState::Manual {
                since: helm_core::now_ms(),
            },
            true,
        )?;
        Ok(self.lock_view())
    }

    /// Store `next` if nothing is locked yet, then do the unloading on a thread of its own. With
    /// `upgrade`, a game lock is made manual instead (keeping its time) and nothing more is done.
    fn lock_if_on(self: &Arc<Self>, next: LockState, upgrade: bool) -> Result<(), String> {
        {
            let mut cur = lock(&self.gpu_lock);
            let held = cur.clone();
            if let (true, LockState::Game { since, .. }) = (upgrade, &held) {
                let manual = LockState::Manual { since: *since };
                self.db
                    .write(|tx| gpulock::store(tx, &manual))
                    .map_err(|e| format!("Local models could not be kept off: {e}"))?;
                *cur = manual;
                drop(cur);
                self.emit_lock();
                return Ok(());
            }
            if held.is_locked() {
                return Err(ALREADY_UNLOADED.into());
            }
            self.db
                .write(|tx| gpulock::store(tx, &next))
                .map_err(|e| format!("Local models could not be unloaded: {e}"))?;
            *cur = next;
        }
        self.begin_work();
        self.emit_lock();
        let me = self.clone();
        std::thread::spawn(move || me.enforce(true));
        Ok(())
    }

    /// The unloading itself: pause the restart task, stop the busy local chats (when
    /// `stop_chats`), unload every configured server. One sentence per step goes in the report.
    fn enforce(&self, stop_chats: bool) {
        let _one = lock(&self.work);
        // Ends the work this was started for, even if a step below panics.
        let mut work = EndWork {
            svc: self,
            report: Vec::new(),
        };
        if !self.locked() {
            // Turned back on before this got its turn: nothing to do.
            return;
        }
        // Wait out any load that passed its check before the lock landed.
        drop(self.gate.write().unwrap_or_else(|e| e.into_inner()));
        let st = self.settings();
        self.pause_restarts(&st, &mut work.report);
        if stop_chats {
            self.stop_local_chats(&st, &mut work.report);
        }
        self.unload_servers(&st, &mut work.report);
    }

    fn pause_restarts(&self, st: &LocalSettings, report: &mut Vec<String>) {
        if let Some(path) = &st.pause_file {
            report.push(match std::fs::write(path, gpulock::PAUSE_TEXT) {
                Ok(()) => "Wrote the pause file.".to_owned(),
                Err(e) => format!("The pause file could not be written: {e}."),
            });
        }
        if let Some(name) = &st.restart_task {
            report.push(match self.task_runner() {
                None => format!(
                    "The restart task \"{name}\" was left running: Helm can't pause tasks here."
                ),
                Some(t) => match t.end(name) {
                    Ok(()) => format!("Paused the restart task \"{name}\"."),
                    Err(e) => format!("The restart task \"{name}\" could not be paused: {e}."),
                },
            });
        }
    }

    /// The chats on a configured server that are starting, answering or stopping.
    fn busy_local(&self, st: &LocalSettings) -> Vec<String> {
        self.db
            .snapshot(|tx| {
                let mut q = tx.prepare(&format!(
                    "SELECT id, provider FROM chats
                         WHERE {} AND archived = 0
                           AND status IN ('starting', 'running', 'stopping')",
                    helm_chats::local::on_card_sql("provider")
                ))?;
                let rows =
                    q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, provider)| st.servers.iter().any(|s| &s.id == provider))
            .map(|(id, _)| id)
            .collect()
    }

    fn stop_local_chats(&self, st: &LocalSettings, report: &mut Vec<String>) {
        let busy = self.busy_local(st);
        if busy.is_empty() {
            return;
        }
        let Some(ctl) = lock(&self.chats).clone() else {
            report.push("Busy local-model chats could not be stopped from here.".into());
            return;
        };
        for id in &busy {
            ctl.stop(id, gpulock::STOPPED_TEXT);
        }
        let until = Instant::now() + ctl.stop_limit();
        while Instant::now() < until && !self.busy_local(st).is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        }
        report.push(format!(
            "Stopped {} local-model chat{}.",
            busy.len(),
            plural(busy.len())
        ));
    }

    /// Unload every configured server, switched on or not, and stop Strata's process.
    fn unload_servers(&self, st: &LocalSettings, report: &mut Vec<String>) {
        // The graphics-card service takes its own models off, and keeps them off for as long as
        // Helm holds the card.
        let mut kept_off = Vec::new();
        if let Some((card, now)) = self.card.as_ref().and_then(|c| Some((c, c.now()?))) {
            let what = match self.lock_state() {
                LockState::Game { .. } => "a game",
                _ => "something else",
            };
            match card.whole(what) {
                Ok((job, waits_for)) => {
                    *lock(&self.card_kept) = Some(job);
                    let done = waits_for.is_none();
                    report.extend(waits_for);
                    for (s, _, _) in self.on_card(st, &now) {
                        if done {
                            report.push(format!("{} was unloaded.", s.name));
                        }
                        self.mark_unloaded(&s.id, None);
                        kept_off.push(s.id.clone());
                    }
                }
                Err(why) => report.push(why),
            }
        }
        for s in st.servers.iter().filter(|s| !kept_off.contains(&s.id)) {
            let conn = match self.conn(s) {
                Ok(c) => c,
                Err(e) => {
                    report.push(format!("{} was left alone: {e}", s.name));
                    continue;
                }
            };
            match s.kind {
                LocalServerKind::Ollama => report.push(match srv::ollama_ps(&self.http, &conn) {
                    Err(CallError::Unreachable(_)) => format!("{} was not running.", s.name),
                    Err(e) => e.say(&s.name, &s.base_url),
                    Ok(ps) => {
                        // Every resident model goes, Helm's or not.
                        let mut n = 0;
                        for r in &ps {
                            match srv::ollama_unload(&self.http, &conn, &r.name) {
                                Ok(()) => {
                                    n += 1;
                                    self.mark_unloaded(&s.id, Some(&r.name));
                                }
                                Err(e) => log::warn!(
                                    "could not unload {} on {}: {}",
                                    r.name,
                                    s.name,
                                    e.say(&s.name, &s.base_url)
                                ),
                            }
                        }
                        match (n, ps.len()) {
                            (0, 0) => format!("{} had nothing loaded.", s.name),
                            (n, all) if n == all => {
                                format!("{} unloaded {n} model{}.", s.name, plural(n))
                            }
                            (n, all) => format!(
                                "{} unloaded {n} of its {all} models; the rest did not answer.",
                                s.name
                            ),
                        }
                    }
                }),
                LocalServerKind::Strata => {
                    let unloaded = srv::strata_unload(&self.http, &conn);
                    let stopped = self.stopper().map(|st| st.stop(s));
                    if unloaded.is_ok() || matches!(stopped, Some(Ok(_))) {
                        self.mark_unloaded(&s.id, None);
                    }
                    report.push(strata_sentence(s, unloaded, stopped));
                }
                LocalServerKind::Llamacpp => report.push(match self.stop_recorded(s) {
                    Some(Ok(Ended::Stopped)) => format!("{} was stopped.", s.name),
                    Some(Err(e)) => format!("{} could not be stopped: {e}.", s.name),
                    // No record, or a record of a process that is gone: Helm did not start
                    // whatever answers there now, so it is not Helm's to stop.
                    None | Some(Ok(Ended::NotRunning)) => {
                        match srv::llama_health(&self.http, &conn) {
                            Err(CallError::Unreachable(_)) => {
                                format!("{} was not running.", s.name)
                            }
                            Ok(srv::Health::Empty) => {
                                format!("{} had nothing loaded.", s.name)
                            }
                            _ => format!("{} was left running: Helm did not start it.", s.name),
                        }
                    }
                }),
            }
        }
    }

    /// Turn local models back on: wait for any unload still running, clear the lock, remove the
    /// pause file and start the restart task again. A turn back on during a game counts as an
    /// override for that game until it closes. Done here when nothing else is running, else on a
    /// thread of its own (the view then says `working`).
    pub fn reload(self: &Arc<Self>) -> LockView {
        let was = self.lock_state();
        if !was.is_locked() {
            return self.lock_view();
        }
        lock(&self.watch).override_running(&was);
        self.begin_work();
        let free = match self.work.try_lock() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        };
        match free {
            Some(_one) => self.lift(&was),
            None => {
                let me = self.clone();
                std::thread::spawn(move || {
                    let _one = lock(&me.work);
                    me.lift(&was);
                });
            }
        }
        self.lock_view()
    }

    /// Clear the lock if it is still `expected`, then let the restarter run again. The caller
    /// holds the work lock and has counted this in the progress.
    fn lift(&self, expected: &LockState) {
        {
            let mut cur = lock(&self.gpu_lock);
            if *cur != *expected {
                drop(cur);
                self.end_work(Vec::new());
                return;
            }
            if let Err(e) = self.db.write(|tx| gpulock::store(tx, &LockState::On)) {
                drop(cur);
                self.end_work(vec![format!(
                    "Local models could not be turned back on: {e}"
                )]);
                return;
            }
            *cur = LockState::On;
        }
        lock(&self.card_kept).take();
        let st = self.settings();
        let mut report = vec!["Local models are back on.".to_owned()];
        if let Some(path) = &st.pause_file {
            match std::fs::remove_file(path) {
                Ok(()) => report.push("Removed the pause file.".into()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => report.push(format!("The pause file could not be removed: {e}.")),
            }
        }
        if let Some(name) = &st.restart_task {
            report.push(match self.task_runner() {
                None => format!(
                    "The restart task \"{name}\" was not started: Helm can't run tasks here."
                ),
                Some(t) => match t.run(name) {
                    Ok(()) => format!("Started the restart task \"{name}\" again."),
                    Err(e) => format!("The restart task \"{name}\" could not be started: {e}."),
                },
            });
        }
        self.end_work(report);
    }

    /// At Helm's start. With a lock stored, the unloading runs once more (without stopping chats,
    /// which have not started): a restart task may have relaunched a server at boot. A game lock
    /// whose list has since been emptied is lifted instead. Contacts no server without a stored
    /// lock, and none under the test override.
    pub fn resume(&self) {
        let state = self.lock_state();
        if !state.is_locked() {
            return;
        }
        if matches!(state, LockState::Game { .. }) {
            if self.settings().games.is_empty() {
                self.begin_work();
                let _one = lock(&self.work);
                self.lift(&state);
                return;
            }
            // The game is given the usual delay from now, not from before Helm started.
            lock(&self.watch).last_seen = Some(helm_core::now_ms());
        }
        if test_override().is_some() {
            return;
        }
        self.begin_work();
        self.enforce(false);
    }

    /// One read of the process list: set a game lock when a listed game runs, lift it once the
    /// games have been gone long enough. Reads nothing while there is nothing to watch.
    pub fn game_tick(self: &Arc<Self>, procs: &dyn ProcessNames, now: i64) {
        let st = self.settings();
        let state = self.lock_state();
        let game_locked = matches!(state, LockState::Game { .. });
        if !game_locked && (st.games.is_empty() || st.servers.is_empty()) {
            return;
        }
        let seen = if st.games.is_empty() {
            Vec::new()
        } else {
            procs.names()
        };
        let action = games::next(
            &state,
            &mut lock(&self.watch),
            &seen,
            now,
            &st.games,
            st.game_lift_minutes,
        );
        match action {
            Action::Lock(game) => {
                // A lock that landed in the meantime wins; nothing to do then.
                let _ = self.lock_if_on(LockState::Game { since: now, game }, false);
            }
            Action::Lift => {
                self.begin_work();
                let _one = lock(&self.work);
                self.lift(&state);
            }
            Action::Nothing => {}
        }
    }

    /// Start the game watch on a thread of its own, after [`LocalService::resume`].
    pub fn start_watch(self: &Arc<Self>, procs: Arc<dyn ProcessNames>) {
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("local-models-watch".into())
            .spawn(move || {
                me.resume();
                // The first pass also tidies the card note a previous run left behind (an ended
                // or ownerless hold) and hands over whatever waited for it.
                me.hold_tick(helm_core::now_ms());
                loop {
                    me.game_tick(&*procs, helm_core::now_ms());
                    me.hold_tick(helm_core::now_ms());
                    std::thread::sleep(games::POLL);
                }
            });
        if let Err(e) = spawned {
            log::warn!("the game watch could not start: {e}");
        }
    }
}

/// Counts one piece of work as finished, with its report, when dropped.
struct EndWork<'a> {
    svc: &'a LocalService,
    report: Vec<String>,
}

impl Drop for EndWork<'_> {
    fn drop(&mut self) {
        self.svc.end_work(std::mem::take(&mut self.report));
    }
}

/// The line under a model in the picker: the one the user wrote, else its family's, else a plain
/// fact.
fn best_for_line(st: &LocalSettings, id: &str, model: &str) -> String {
    st.best_for
        .get(id)
        .map(String::as_str)
        .or_else(|| names::default_best_for(model))
        .unwrap_or(names::FALLBACK_BEST_FOR)
        .to_owned()
}

/// Why a model is kept out of the pickers: it is on the hide list (`list`), or its server says it
/// cannot chat (`cannot-chat`). `None` when it is shown.
fn hidden_by(
    st: &LocalSettings,
    id: &str,
    model: &str,
    shown: &str,
    can_chat: bool,
) -> Option<&'static str> {
    if st.hides(id, model, shown) {
        Some("list")
    } else if !can_chat {
        Some("cannot-chat")
    } else {
        None
    }
}

/// The line shown while a model loads, with the failure of its script in front when there was one.
fn loading_text(model: &str, script_failed: Option<String>) -> String {
    match script_failed {
        Some(f) => format!("{f} Loading {model}…"),
        None => format!("Loading {model}…"),
    }
}

/// Which of a model's two scripts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Before,
    After,
}

/// Where the last word on a model's script is kept.
fn script_key(server_id: &str, model: &str) -> String {
    format!("{server_id}/{}", settings::norm_name(model))
}

/// Run one script of a model and keep what came of it. `Some(sentence)` when it failed, for the
/// chat's loading line; the chat goes on either way.
fn run_model_script(
    runner: &dyn ScriptRunner,
    notes: &Mutex<BTreeMap<String, String>>,
    phase: Phase,
    server: &Server,
    // The id is for the script, the name for the sentence.
    (model, name): (&str, &str),
    chat_id: &str,
    script: &str,
) -> Option<String> {
    let env = [
        (
            "HELM_LOCAL_PHASE",
            if phase == Phase::Before {
                "before"
            } else {
                "after"
            }
            .to_owned(),
        ),
        ("HELM_LOCAL_SERVER", server.id.clone()),
        ("HELM_LOCAL_SERVER_URL", server.base_url.clone()),
        ("HELM_LOCAL_MODEL", model.to_owned()),
        ("HELM_LOCAL_CHAT", chat_id.to_owned()),
    ];
    let result = runner.run(script, &env, scripts::TIMEOUT);
    let (said, failed) = match (&result, phase) {
        (Ok(()), Phase::Before) => ("Its script ran before the first message.".to_owned(), None),
        (Ok(()), Phase::After) => ("Its script ran when the turn ended.".to_owned(), None),
        (Err(why), Phase::Before) => {
            let s = format!(
                "The script that runs before {name} loads did not finish ({why}). Helm checks memory on its own instead."
            );
            (s.clone(), Some(s))
        }
        (Err(why), Phase::After) => {
            let s =
                format!("The script that runs when a turn on {name} ends did not finish ({why}).");
            (s.clone(), Some(s))
        }
    };
    if let Some(f) = &failed {
        log::warn!("{f}");
    }
    lock(notes).insert(script_key(&server.id, model), said);
    failed
}

/// What happened to a Strata server on an unload, in one sentence.
fn strata_sentence(
    s: &Server,
    unloaded: Result<(), CallError>,
    stopped: Option<Result<Stopped, String>>,
) -> String {
    let name = &s.name;
    match (unloaded, stopped) {
        (Ok(()), Some(Ok(Stopped::Done))) => {
            format!("{name}'s model was unloaded and its server stopped.")
        }
        (Ok(()), Some(Ok(Stopped::NoInstall))) => format!(
            "{name}'s model was unloaded; its server keeps running (Helm could not find its install to stop it)."
        ),
        (Ok(()), Some(Err(e))) => {
            format!("{name}'s model was unloaded, but its server could not be stopped: {e}.")
        }
        (Ok(()), None) => format!("{name}'s model was unloaded."),
        (Err(CallError::Unreachable(_)), Some(Ok(Stopped::Done))) => {
            format!("{name} was not answering; its install was told to stop anyway.")
        }
        (Err(CallError::Unreachable(_)), _) => format!("{name} was not running."),
        (Err(e), Some(Ok(Stopped::Done))) => format!(
            "{} Its server was stopped.",
            e.say(name, &s.base_url)
        ),
        (Err(e), _) => e.say(name, &s.base_url),
    }
}

impl LocalModels for LocalService {
    fn label(&self, server_id: &str, model: &str) -> String {
        self.shown_name(&self.settings(), server_id, model)
    }

    fn gpu_hold(&self) -> Option<helm_chats::local::GpuHold> {
        self.hold_now().map(|h| helm_chats::local::GpuHold {
            reason: h.reason,
            until: h.until,
            owner: h.owner,
        })
    }

    fn knows(&self, server_id: &str) -> bool {
        self.settings().servers.iter().any(|s| s.id == server_id)
    }

    fn available(&self, server_id: &str) -> bool {
        self.settings()
            .servers
            .iter()
            .any(|s| s.id == server_id && s.enabled)
    }

    fn server(
        &self,
        server_id: &str,
        model: &str,
        chat_id: Option<&str>,
    ) -> Result<LocalServer, String> {
        self.refuse_if_locked()?;
        let st = self.settings();
        let s = st
            .servers
            .iter()
            .find(|s| s.id == server_id)
            .ok_or("That local model server is not set up any more. Pick another model or add it in Settings > Local models.")?;
        if !s.enabled {
            return Err(format!(
                "{} is switched off in Settings > Local models.",
                s.name
            ));
        }
        let conn = self.conn_or_say(s)?;
        if conn.base == net::OFF {
            return Err(format!(
                "{} can't be used: local model servers are switched off for this run.",
                s.name
            ));
        }
        let context = self.cached_window(&st, s, model);
        // A turn the graphics-card service knows about goes by the service's own address, which
        // adds the server's key itself.
        let (base_url, key) = match chat_id.and_then(|id| self.card_turns.address(id)) {
            Some(url) => (url, None),
            None => (conn.base, conn.key),
        };
        Ok(LocalServer {
            base_url,
            key: key.unwrap_or_else(|| KEYLESS.to_owned()),
            context_tokens: context,
            vision: self.pictures(&s.id, model),
            // Room for the answer without crowding the window out.
            max_output_tokens: context.map(|c| (c / 4).clamp(1024, 32_000)),
            lean: st.tools == ToolsSetup::Lean,
            paid: false,
        })
    }

    fn sees_pictures(&self, server_id: &str, model: &str) -> Option<bool> {
        self.pictures(server_id, model)
    }

    fn window(&self, server_id: &str, model: &str) -> Option<u64> {
        let st = self.settings();
        let s = st.servers.iter().find(|s| s.id == server_id)?;
        self.cached_window(&st, s, model)
    }

    fn ceiling(&self, server_id: &str, model: &str) -> Option<u64> {
        LocalService::ceiling(self, server_id, model)
    }

    fn refresh_server(&self, server_id: &str) {
        let st = self.settings();
        if let Some(s) = st.servers.iter().find(|s| s.id == server_id) {
            self.refresh_one(&st, s);
        }
    }

    fn prepare(&self, turn: &LocalTurn, progress: &dyn Fn(&str)) -> Result<String, String> {
        self.refuse_if_locked()?;
        let st = self.settings();
        let server = st
            .servers
            .iter()
            .find(|s| s.id == turn.server_id)
            .ok_or("That local model server is not set up any more. Pick another model or add it in Settings > Local models.")?;
        if !server.enabled {
            return Err(format!(
                "{} is switched off in Settings > Local models.",
                server.name
            ));
        }
        let conn = self.conn_or_say(server)?;
        if let Some(out) = self.prepare_on_card(server, turn, progress) {
            return out;
        }
        let out = match server.kind {
            LocalServerKind::Ollama => self.prepare_ollama(&st, server, &conn, turn, progress),
            LocalServerKind::Strata => self.prepare_strata(&st, server, &conn, turn, progress),
            LocalServerKind::Llamacpp => self.prepare_llamacpp(&st, server, &conn, turn, progress),
        };
        // What the check learned about the server counts as having asked it, and the turn's
        // model is the one loaded now (or loading at the worker's first request).
        if out.is_ok() {
            self.note_ready(server, &turn.model);
        }
        out
    }

    fn finished(&self, chat_id: &str, server_id: &str, model: &str) {
        let on_card = self
            .card
            .as_ref()
            .is_some_and(|card| self.card_turns.finished(card, chat_id));
        if on_card || self.locked() {
            return;
        }
        let st = self.settings();
        // The model's own "when finished" script, off this thread. It runs when the last chat
        // working on the model has finished, so one chat's end never takes away what another
        // chat's turn on the same model is still using.
        if let (Some(runner), Some(server)) = (
            self.scripts.clone(),
            st.servers.iter().find(|s| s.id == server_id && s.enabled),
        ) {
            let base = srv::variant_base(model);
            if let Some(script) = st
                .scripts_for(server_id, base)
                .map(|s| s.after.trim().to_owned())
                .filter(|s| !s.is_empty())
                .filter(|_| !self.others_working_on(server, base, chat_id))
            {
                let name = self.shown_name(&st, &server.id, base);
                let (server, base, notes, chat) = (
                    server.clone(),
                    base.to_owned(),
                    self.script_notes.clone(),
                    chat_id.to_owned(),
                );
                std::thread::spawn(move || {
                    run_model_script(
                        &*runner,
                        &notes,
                        Phase::After,
                        &server,
                        (&base, &name),
                        &chat,
                        &script,
                    );
                });
            }
        }
        let Some(s) = st
            .servers
            .iter()
            .find(|s| s.id == server_id && s.kind == LocalServerKind::Ollama)
            .cloned()
        else {
            return;
        };
        let Ok(conn) = self.conn(&s) else { return };
        let me = self.handle();
        let (model, minutes) = (model.to_owned(), st.keep_alive_minutes);
        // Claude Code's own requests leave Ollama's default timer behind; put Helm's back. Off this
        // thread, and only for a model that is still loaded (this never loads one).
        std::thread::spawn(move || {
            let Ok(ps) = srv::ollama_ps(&me.http, &conn) else {
                return;
            };
            if ps.iter().any(|r| srv::norm(&r.name) == srv::norm(&model)) {
                let _loading = read(&me.gate);
                if !lock(&me.gpu_lock).is_locked() {
                    let _ = srv::ollama_load(&me.http, &conn, &model, minutes);
                }
            }
        });
    }

    fn catalogue(&self, refresh: bool) -> Vec<LocalModelInfo> {
        if refresh {
            self.refresh()
        } else {
            self.rows(&self.settings(), &self.seen())
        }
    }

    fn checked_catalogue(&self) -> Vec<LocalModelInfo> {
        let st = self.settings();
        std::thread::scope(|sc| {
            for server in st.servers.iter().filter(|x| x.enabled) {
                let st = &st;
                sc.spawn(move || self.refresh_one(st, server));
            }
        });
        self.catalogue(false)
    }

    fn off_servers(&self) -> Vec<helm_chats::types::OffServer> {
        self.off()
    }

    fn queue(&self, server_id: &str) -> Option<QueueInfo> {
        // Only Strata and llama.cpp report their slots; Ollama serves several at once. A failed
        // or empty answer says nothing, and says nothing about reachability: this read never
        // marks a server reachable or unreachable either way.
        let st = self.settings();
        let s = st.servers.iter().find(|s| {
            s.id == server_id
                && matches!(s.kind, LocalServerKind::Strata | LocalServerKind::Llamacpp)
        })?;
        if !s.enabled || self.locked() {
            return None;
        }
        let conn = self.conn(s).ok()?;
        if conn.base == net::OFF {
            return None;
        }
        srv::strata_queue(&self.http, &conn)
    }

    fn answers(&self, server_id: &str) -> Option<bool> {
        let st = self.settings();
        let s = st.servers.iter().find(|s| s.id == server_id)?;
        if self.locked() || self.hold_now().is_some() {
            return None;
        }
        let conn = self.conn(s).ok()?;
        srv::answers(&self.http, &conn, s.kind)
    }

    fn unloaded(&self) -> bool {
        self.locked() || self.hold_now().is_some()
    }

    fn source_pick(&self, source: ChatSource, who: Who) -> Option<(String, Option<String>)> {
        let st = self.settings();
        self.pick(&st, st.source_models.get(source), who)
    }

    fn can_run(&self, model: &str) -> bool {
        let one = settings::SourceEntry {
            model: model.to_owned(),
            effort: None,
        };
        self.pick(&self.settings(), &[one], Who::Person).is_some()
    }

    fn small_job_model(&self, may_load: bool) -> Option<(String, String)> {
        if self.unloaded() {
            return None;
        }
        let st = self.settings();
        let seen = self.chat_models_seen(&st);
        let on: Vec<&Server> = st.servers.iter().filter(|s| s.enabled).collect();
        let holds = routine::read_holds(
            &self.http,
            on.iter()
                .map(|s| (s.id.clone(), s.kind, self.conn(s).ok()))
                .collect(),
        );
        let loaded = on.iter().find_map(|s| {
            if !may_load && !self.busy_on(&s.id, "").is_empty() {
                return None;
            }
            let model = routine::loaded(s.kind, holds.get(&s.id)?, seen.get(&s.id)?)?;
            Some((s.id.clone(), model))
        });
        if loaded.is_some() || !may_load || self.picture_in_progress() {
            return loaded;
        }
        // Nothing is loaded: the smallest one that fits in what is free now, of those the
        // graphics-card service looks after (the job's own request loads it), else of those Helm
        // starts itself.
        if let Some(now) = self.card.as_ref().and_then(|c| c.now()) {
            let smallest = self
                .on_card(&st, &now)
                .into_iter()
                .filter(|(s, _, need)| s.enabled && *need <= now.free_mib())
                .min_by_key(|(_, _, need)| *need);
            if let Some((s, model, _)) = smallest {
                return Some((s.id.clone(), model));
            }
        }
        let free = self
            .gpu
            .free_bytes()?
            .saturating_sub(self.speech_reserve(&st));
        let (_, server_id, model) = on
            .iter()
            .filter(|s| s.kind == LocalServerKind::Llamacpp && self.can_start(s))
            .filter_map(|s| {
                let need = llama::need_bytes(s, st.strata_need_gb);
                Some((need, s.id.clone(), llama::expected_model(s)?))
            })
            .filter(|(need, _, _)| *need <= free)
            .min_by_key(|(need, _, _)| *need)?;
        let turn = LocalTurn {
            chat_id: String::new(),
            server_id: server_id.clone(),
            model,
            launched: None,
            in_use: Vec::new(),
            lane: helm_chats::local::Lane::Work,
        };
        match self.prepare(&turn, &|_| {}) {
            Ok(model) => Some((server_id, model)),
            Err(e) => {
                log::info!("no local model could be loaded for a small job: {e}");
                None
            }
        }
    }

    fn source_list(&self, source: ChatSource) -> Vec<String> {
        self.settings()
            .source_models
            .get(source)
            .iter()
            .map(|e| e.model.clone())
            .collect()
    }

    fn automatic_source_models(&self) -> Vec<String> {
        let st = self.settings();
        let mut out: Vec<String> = Vec::new();
        for source in [
            ChatSource::Telegram,
            ChatSource::Speakers,
            ChatSource::Voice,
            ChatSource::Schedules,
        ] {
            for e in st.source_models.get(source) {
                if !out.iter().any(|x| x == &e.model) {
                    out.push(e.model.clone());
                }
            }
        }
        out
    }

    fn picture_in_progress(&self) -> bool {
        helm_chats::pictures::in_progress()
    }

    fn card_for_pictures(
        &self,
        chat_id: &str,
        count: u32,
        stop: &AtomicBool,
        note: &dyn Fn(&str),
    ) -> Result<Option<CardHeld>, String> {
        // Local models switched off: the card is Helm's already.
        if self.locked() {
            return Ok(None);
        }
        let Some((card, now)) = self.card.as_ref().and_then(|c| Some((c, c.now()?))) else {
            return Ok(None);
        };
        let title = self.chat_title(chat_id).unwrap_or_default();
        card.for_pictures(&now, chat_id, &title, count, stop, note)
            .transpose()
            .map(|job| job.map(|j| Box::new(j) as CardHeld))
    }

    fn make_room_for_pictures(&self, chat_id: &str, image_model: &str) -> Vec<String> {
        self.free_card_for_pictures(chat_id, image_model)
    }

    fn card_busy(&self, chat_id: &str, server_id: &str) -> Option<helm_chats::local::CardBusy> {
        self.card_taken(chat_id, server_id)
    }

    fn stand_in(&self, server_id: &str, model: &str, ask: bool) -> Option<String> {
        if self.unloaded() {
            return None;
        }
        let st = self.settings();
        let server = st.servers.iter().find(|s| s.id == server_id && s.enabled);
        if let Some(s) = server {
            if ask {
                self.refresh_one(&st, s);
            }
            if !self.missing(server_id, model) {
                return None;
            }
        }
        let seen = self.chat_models_seen(&st);
        let there: Vec<(&Server, &str)> = st
            .servers
            .iter()
            .filter(|s| s.enabled)
            .flat_map(|s| seen[&s.id].iter().map(move |m| (s, m.as_str())))
            .collect();
        let names: Vec<&str> = there.iter().map(|(_, m)| *m).collect();
        let id = |(s, m): &(&Server, &str)| helm_chats::local::id(&s.id, m);
        let heir = names::successor(model, &names)
            .and_then(|n| there.iter().find(|(_, m)| *m == n))
            .map(id);
        // The pick takes one that is loaded, else the first that can run.
        let any: Vec<settings::SourceEntry> = there
            .iter()
            .map(|t| settings::SourceEntry {
                model: id(t),
                effort: None,
            })
            .collect();
        heir.filter(|h| !ask || self.can_run(h)).or_else(|| {
            if ask {
                self.pick(&st, &any, Who::Person).map(|(m, _)| m)
            } else {
                any.first().map(|e| e.model.clone())
            }
        })
    }

    /// Whether `model` is known to be gone from `server_id`, and only against a list that server
    /// gave and lacks it. An empty list says nothing: a Strata that is still loading, or a server
    /// never asked, has not said the model is gone, and the check before a turn covers that case.
    fn missing(&self, server_id: &str, model: &str) -> bool {
        let Some(s) = self
            .settings()
            .servers
            .into_iter()
            .find(|s| s.id == server_id)
        else {
            return false;
        };
        let seen: Vec<String> = self
            .seen()
            .servers
            .get(server_id)
            .map(|l| l.models.iter().map(|m| m.model.clone()).collect())
            .unwrap_or_default();
        routine::missing(s.kind, &seen, model)
    }
}

impl LocalService {
    /// The entry of a model list a new chat opens on now (see [`routine::resolve`]).
    fn pick(
        &self,
        st: &LocalSettings,
        list: &[settings::SourceEntry],
        who: Who,
    ) -> Option<(String, Option<String>)> {
        let now = helm_core::now_ms();
        let plan = helm_core::plan_limits::read(&self.db, now);
        routine::resolve(
            self.unloaded(),
            list,
            &st.servers,
            &self.chat_models_seen(st),
            &|s| self.can_start(s),
            &|model| plan.may_start(who, Some(model), now).is_none(),
            &|targets| {
                let holds = routine::read_holds(
                    &self.http,
                    targets
                        .iter()
                        .map(|s| (s.id.clone(), s.kind, self.conn(s).ok()))
                        .collect(),
                );
                self.with_loading(targets, holds)
            },
        )
    }

    /// `holds`, with the model a chat is waiting on counted as loaded while no server holds one.
    /// A server names a model only once it is in memory. Until then a new chat would open on the
    /// first model of its list, and wait for this load, for the other chat's answer and for a
    /// second load; on the model already on its way it waits for the rest of one load.
    fn with_loading(
        &self,
        targets: &[&Server],
        mut holds: BTreeMap<String, routine::Holds>,
    ) -> BTreeMap<String, routine::Holds> {
        use routine::Holds;
        let holds_one = |h: &Holds| match h {
            Holds::Models(names) => !names.is_empty(),
            Holds::Serving => true,
            Holds::Down | Holds::Unknown => false,
        };
        if holds.values().any(holds_one) {
            return holds;
        }
        for s in targets {
            let loads = match holds.get(&s.id) {
                Some(Holds::Models(_)) => true,
                // Down, and Helm is starting it for that chat.
                Some(Holds::Down) => self.can_start(s),
                _ => false,
            };
            let on_its_way: Vec<String> = if loads {
                self.busy_on(&s.id, "")
                    .into_iter()
                    .map(|(_, m)| m)
                    .collect()
            } else {
                Vec::new()
            };
            if !on_its_way.is_empty() {
                holds.insert(s.id.clone(), Holds::Models(on_its_way));
            }
        }
        holds
    }

    /// Unload every idle local text model on the graphics card before a picture with
    /// `image_model`, through the same path a model switch uses to make room, and say what
    /// happened in one sentence per model, naming the image model and saying plainly when
    /// nothing is needed of the person. A model answering another chat stays and is named.
    /// Nothing is said when nothing is loaded, and nothing is asked of a server while local models
    /// are unloaded.
    fn free_card_for_pictures(&self, chat_id: &str, image_model: &str) -> Vec<String> {
        if self.locked() {
            return Vec::new();
        }
        let st = self.settings();
        let enabled: Vec<&Server> = st.servers.iter().filter(|s| s.enabled).collect();
        if enabled.is_empty() {
            return Vec::new();
        }
        let holds = routine::read_holds(
            &self.http,
            enabled
                .iter()
                .map(|s| (s.id.clone(), s.kind, self.conn(s).ok()))
                .collect(),
        );
        let rows = self.rows(&st, &self.seen());
        // Each loaded model: its server, the name the app gives it, and whether a chat is
        // answering in it now (that chat's title).
        let mut loaded: Vec<(String, Option<String>)> = Vec::new();
        for s in &enabled {
            let on_server = |model: Option<&str>| -> String {
                let prefix = format!("{}{}/", helm_chats::local::PREFIX, s.id);
                rows.iter()
                    .filter(|r| r.id.starts_with(&prefix))
                    .find(|r| {
                        model.is_none_or(|m| srv::norm(&r.model) == srv::norm(srv::variant_base(m)))
                    })
                    .map(|r| r.name.clone())
                    .or_else(|| model.map(str::to_owned))
                    .unwrap_or_else(|| s.name.clone())
            };
            let busy = self.busy_on(&s.id, chat_id);
            match holds.get(&s.id) {
                Some(routine::Holds::Models(names)) => {
                    for n in names {
                        let model = (n != "*").then_some(n.as_str());
                        let working = busy.iter().find(|(_, m)| match (s.kind, model) {
                            (LocalServerKind::Ollama, Some(n)) => {
                                srv::norm(m) == srv::norm(srv::variant_base(n))
                            }
                            _ => true,
                        });
                        loaded.push((on_server(model), working.map(|(t, _)| t.clone())));
                    }
                }
                Some(routine::Holds::Serving) => {
                    loaded.push((on_server(None), busy.first().map(|(t, _)| t.clone())));
                }
                _ => {}
            }
        }
        if loaded.is_empty() {
            return Vec::new();
        }
        let (asked, _) = self.unload_idle(&st, None, chat_id);
        let image = match image_model.trim() {
            "" => "the picture",
            n => n,
        };
        let mut out = Vec::new();
        for (name, working) in loaded {
            match working {
                Some(title) => out.push(format!(
                    "{name} is answering in {title}, so {image} may take longer. Nothing to do."
                )),
                None if asked > 0 => out.push(format!("Unloaded {name} to make room for {image}.")),
                None => out.push(format!(
                    "{name} is still loaded, so {image} may not fit beside it. Nothing to do now: Helm says so if it fails."
                )),
            }
        }
        out
    }

    /// A server's last-seen models that can chat, as a list; `None` when none was seen.
    fn seen_list(&self, server_id: &str) -> Option<Vec<srv::Listed>> {
        let list: Vec<srv::Listed> = self
            .seen()
            .servers
            .get(server_id)?
            .models
            .iter()
            .filter(|m| m.can_chat)
            .map(|m| srv::Listed {
                id: m.model.clone(),
                context: m.context_tokens,
                train_max: m.train_max,
                can_chat: true,
                vision: m.vision,
            })
            .collect();
        (!list.is_empty()).then_some(list)
    }

    /// Each server's last-seen models that can chat, by server id: what a source's pick counts
    /// as installed.
    fn chat_models_seen(&self, st: &LocalSettings) -> BTreeMap<String, Vec<String>> {
        let seen = self.seen();
        st.servers
            .iter()
            .map(|s| {
                let models = seen
                    .servers
                    .get(&s.id)
                    .map(|l| {
                        l.models
                            .iter()
                            .filter(|m| m.can_chat)
                            .map(|m| m.model.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                (s.id.clone(), models)
            })
            .collect()
    }
}

/// A thread-safe handle on the pieces `finished` uses off the calling thread.
struct Handle {
    http: Http,
    gpu_lock: Arc<Mutex<LockState>>,
    gate: Arc<RwLock<()>>,
}

impl LocalService {
    fn handle(&self) -> Handle {
        Handle {
            http: Http::default(),
            gpu_lock: self.gpu_lock.clone(),
            gate: self.gate.clone(),
        }
    }
}

#[cfg(test)]
mod picture_tests {
    use super::{ceiling_of, picture_answer, SeenModel};
    use helm_chats::types::LocalServerKind;

    fn seen(model: &str, vision: Option<bool>) -> SeenModel {
        SeenModel {
            model: model.to_owned(),
            context_tokens: None,
            train_max: None,
            size_bytes: None,
            loaded: None,
            can_chat: true,
            vision,
        }
    }

    /// Whether pictures go to a local model, for each kind of server, as its last-seen list says
    /// or does not say: a llama.cpp server that has not said counts as unable, any other kind is
    /// unknown; an Ollama variant reads its base model's answer, and a llama.cpp server's one
    /// listed model is the chat's model under any name. A llama.cpp server whose launch words load
    /// a vision projector counts as able until it says otherwise.
    #[test]
    fn pictures_follow_what_each_kind_of_server_said() {
        use LocalServerKind::{Llamacpp, Ollama, Strata};
        let cases: Vec<(LocalServerKind, Vec<SeenModel>, &str, Option<bool>)> = vec![
            (
                Ollama,
                vec![seen("llava:7b", Some(true))],
                "llava:7b",
                Some(true),
            ),
            (
                Ollama,
                vec![seen("qwen3:8b", Some(false))],
                "qwen3:8b",
                Some(false),
            ),
            (Ollama, vec![seen("qwen3:8b", None)], "qwen3:8b", None),
            (Ollama, vec![], "qwen3:8b", None),
            (
                Ollama,
                vec![seen("llava:latest", Some(true))],
                "llava-helm-64k",
                Some(true),
            ),
            (
                Ollama,
                vec![seen("llava:7b", Some(true))],
                "llava:7b-helm-32k",
                Some(true),
            ),
            (
                Strata,
                vec![seen("reader", Some(true))],
                "reader",
                Some(true),
            ),
            (Strata, vec![seen("reader", None)], "reader", None),
            (Strata, vec![seen("other", Some(true))], "reader", None),
            (
                Llamacpp,
                vec![seen("vl.gguf", Some(true))],
                "vl.gguf",
                Some(true),
            ),
            (
                Llamacpp,
                vec![seen("vl.gguf", None)],
                "vl.gguf",
                Some(false),
            ),
            (Llamacpp, vec![], "vl.gguf", Some(false)),
            (
                Llamacpp,
                vec![seen("served-id", Some(true))],
                "my-name",
                Some(true),
            ),
            (
                Llamacpp,
                vec![seen("a", Some(true)), seen("b", Some(true))],
                "my-name",
                Some(false),
            ),
        ];
        // The launch words load a projector: unknown counts as able, a server's own answer wins,
        // and another kind of server is not affected.
        let with_projector: Vec<(LocalServerKind, Vec<SeenModel>, &str, Option<bool>)> = vec![
            (Llamacpp, vec![seen("vl.gguf", None)], "vl.gguf", Some(true)),
            (Llamacpp, vec![], "vl.gguf", Some(true)),
            (
                Llamacpp,
                vec![seen("vl.gguf", Some(false))],
                "vl.gguf",
                Some(false),
            ),
            (Strata, vec![seen("reader", None)], "reader", None),
        ];
        let all = cases
            .into_iter()
            .map(|c| (c, false))
            .chain(with_projector.into_iter().map(|c| (c, true)));
        for ((kind, models, model, want), projector) in all {
            assert_eq!(
                picture_answer(kind, &models, model, projector),
                want,
                "{kind:?} {model} over {:?}",
                models
                    .iter()
                    .map(|m| (&m.model, m.vision))
                    .collect::<Vec<_>>()
            );
        }
    }

    /// The largest context a chat may carry into a local model: the user's figure wins; else the
    /// larger of the training maximum and the live window (a model stretched past its native
    /// length runs with more than it was trained for); else whichever is known; else unknown.
    #[test]
    fn the_ceiling_is_the_set_figure_else_the_larger_of_training_and_window() {
        for (set, train, window, want) in [
            (
                Some(1_000_000),
                Some(262_144),
                Some(131_072),
                Some(1_000_000),
            ),
            (None, Some(262_144), Some(131_072), Some(262_144)),
            (None, Some(262_144), Some(350_208), Some(350_208)),
            (None, Some(262_144), None, Some(262_144)),
            (None, None, Some(131_072), Some(131_072)),
            (None, None, None, None),
        ] {
            assert_eq!(
                ceiling_of(set, train, window),
                want,
                "{set:?} {train:?} {window:?}"
            );
        }
    }
}
