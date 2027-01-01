//! The chat runtime: one shared service holding a map of per-chat actors, plus the
//! seam that starts worker processes.
//!
//! - [`ChatRuntime`] is registered as a service; ops reach it through `ctx.services`.
//! - Each chat with work gets one actor task ([`crate::actor`]) owning its worker, its streaming
//!   state and its timers. Commands reach it over a 64-slot channel: best-effort
//!   sends never wait and are dropped when it is full; a "send soon" (a saved message handed to the
//!   chat) retries for up to [`Limits::send_soon`]; the last slot is kept for interrupts (Stop,
//!   tool stop, terminate), which never wait. Other commands are refused with the draft kept.
//! - [`Spawner`] starts a worker. [`ProcessSpawner`] is the real one (stage, resolve Node, write
//!   `launch.json`, spawn inside a Job Object); tests use an in-process fake.

use crate::actor::{self, Cmd};
use crate::clock::Clock;
use crate::send_behavior;
use crate::types::*;
use helm_core::db::Database;
use helm_ipc::{ApiError, EventSink};
use helm_workers::contrib::{self, LaunchContributors, LaunchCtx};
use helm_workers::launch::{claude_launch, test_claude, ClaudeRuntime, Launch};
use helm_workers::node::{resolve_node, NodeLookup};
use helm_workers::{stage, SpawnSpec, WorkerOutput, MAX_RECORD_BYTES};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

/// Timings and caps. Tests shorten them.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Host backstop for a prompt answer; the worker answers `uncertain` at 30 s itself.
    pub ack: Duration,
    /// After a Stop, a worker that has not settled is closed.
    pub stop: Duration,
    /// After a chat is archived while it works, the stop gets this long before the worker is
    /// closed outright (nobody is waiting on the answer).
    pub archive_stop: Duration,
    /// A model or effort change not acknowledged in time fails the run.
    pub model_ack: Duration,
    /// The streaming flush tick.
    pub flush: Duration,
    /// How often a streaming row is written to the database. Every flush tick
    /// still sends the UI the row; the database gets it at most this often, and when the message
    /// starts, ends or its run ends.
    pub stream_db: Duration,
    /// How long a title job waits for the chat's turn to settle before it runs anyway (a
    /// title never competes with a chat's cold start).
    pub title_wait: Duration,
    /// Wait-limit retry when the worker answers `waiting`.
    pub wait_retry: Duration,
    pub max_active: usize,
    pub max_idle_workers: usize,
    /// The maintenance tick: stall checks and snooze expiry.
    pub tick: Duration,
    /// One unit of the `stallMinutes` setting (a minute; tests shorten it).
    pub stall_unit: Duration,
    /// How long a "send soon" keeps retrying a full actor channel (60 s).
    pub send_soon: Duration,
    /// How long the question gate gets with a card before the actor lets it through to the user
    /// as a normal card (75 s). The gate's own helper timeout is shorter, so it fails quietly
    /// inside this.
    pub gate_deadline: Duration,
    /// How long the stop judge gets with a held turn end before the actor lets the chat finish as
    /// usual (75 s). The judge's own helper timeout is shorter, so it fails quietly inside this.
    pub stop_deadline: Duration,
    /// Spread for Claude workers that start together (after a restart, say): each start beyond
    /// the second within a few seconds waits a random part of this much per start already in
    /// that burst, capped at ten times it. Many Claude Code processes starting at once on one
    /// sign-in race to refresh its token. Zero turns it off.
    pub start_stagger: Duration,
    /// How long a chat may sit at "starting" after its message went to the worker before Claude
    /// Code shows any sign of reading it (see [`START_READY`]). Past it the start is ended with
    /// an error and the worker is closed, so the chat's place goes to the ones queued behind it.
    pub start_ready: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            ack: Duration::from_secs(35),
            stop: Duration::from_secs(60),
            archive_stop: Duration::from_secs(5),
            model_ack: Duration::from_secs(10),
            flush: Duration::from_millis(80),
            stream_db: Duration::from_secs(1),
            title_wait: Duration::from_secs(60),
            wait_retry: Duration::from_secs(1),
            max_active: 100,
            max_idle_workers: 20,
            tick: Duration::from_secs(30),
            stall_unit: Duration::from_secs(60),
            send_soon: Duration::from_secs(60),
            gate_deadline: test_gate_hold(
                cfg!(debug_assertions),
                std::env::var(TEST_GATE_HOLD_ENV).ok().as_deref(),
            )
            .unwrap_or(GATE_HOLD),
            stop_deadline: STOP_HOLD,
            start_stagger: Duration::from_millis(400),
            start_ready: START_READY,
        }
    }
}

/// How long a started chat waits for Claude Code to show any sign of having read its message
/// (the worker saying the message was read, or the turn opening) by default. A worker whose
/// Claude Code never gets that far would otherwise keep the chat at "starting" for ever.
pub const START_READY: Duration = Duration::from_secs(90);

/// How long the question gate holds a card by default.
pub const GATE_HOLD: Duration = Duration::from_secs(75);

/// How long the stop judge holds a turn end by default.
pub const STOP_HOLD: Duration = Duration::from_secs(75);

/// A turn end held for the stop judge reads as busy to anything watching the chat for 90 s from
/// when the hold began, so a watcher fires only when the chain of turns really ends, and a hold
/// a crash left behind cannot keep a chat busy for good.
pub const STOP_HOLD_BUSY_MS: i64 = 90_000;

/// The test override for the question gate's hold: in debug builds only,
/// `HELM_TEST_GATE_HOLD_MS` sets [`Limits::gate_deadline`], so an end-to-end check of a hold
/// that runs out does not wait the full minute. Release builds ignore it.
pub const TEST_GATE_HOLD_ENV: &str = "HELM_TEST_GATE_HOLD_MS";

/// The hold a value of [`TEST_GATE_HOLD_ENV`] stands for: a whole number of milliseconds from
/// 1 000 to 75 000, in a debug build. Anything else is no override.
pub fn test_gate_hold(debug: bool, raw: Option<&str>) -> Option<Duration> {
    if !debug {
        return None;
    }
    let ms: u64 = raw?.trim().parse().ok()?;
    (1_000..=GATE_HOLD.as_millis() as u64)
        .contains(&ms)
        .then(|| Duration::from_millis(ms))
}

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    /// The profile folder (sessions, artifacts, workers live under it).
    pub profile_dir: PathBuf,
    pub limits: Limits,
}

impl RuntimeConfig {
    pub fn sessions(&self) -> PathBuf {
        self.profile_dir.join("sessions")
    }
    pub fn artifacts(&self) -> PathBuf {
        self.profile_dir.join("artifacts")
    }
}

/// What a worker is started with.
#[derive(Clone, Debug)]
pub struct SpawnRequest {
    pub chat_id: String,
    pub cwd: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub resume_session_id: Option<String>,
    /// Resume `resume_session_id` as a new session (`--fork-session`): a fork's first launch.
    pub fork_session: bool,
    /// The chat's own fast-mode pick; `None` follows the runtime file's fast mode. The launch
    /// resolves the two ([`effective_fast_mode`]) and the worker passes the result to the CLI.
    pub fast_mode: Option<bool>,
    /// Host tools for this launch; `None` when the host-tool seam is not attached (tests).
    pub host: Option<HostLaunch>,
    /// The chat runs on a local model server: what to start it with.
    pub local: Option<LocalSpawn>,
}

/// What fast mode this launch runs with: the chat's own pick when it has one, else the runtime
/// file's value (the new-chat default). The worker writes the answer into the CLI's settings.
pub fn effective_fast_mode(chat_pick: Option<bool>, default: bool) -> bool {
    chat_pick.unwrap_or(default)
}

/// A local chat's launch: the server and model (the name the worker asks the server for), and how
/// far it may think. `server` is filled in when the worker is started, off the chat's task.
#[derive(Clone)]
pub struct LocalSpawn {
    pub server_id: String,
    pub model: String,
    pub thinking_tokens: u32,
    pub server: Option<crate::local::LocalServer>,
}

impl std::fmt::Debug for LocalSpawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalSpawn")
            .field("server_id", &self.server_id)
            .field("model", &self.model)
            .field("thinking_tokens", &self.thinking_tokens)
            .field("server", &self.server)
            .finish()
    }
}

/// The host-tool and MCP part of one launch.
#[derive(Clone, Debug, PartialEq)]
pub struct HostLaunch {
    /// `launch.json` `hostTools[]`.
    pub tools: Value,
    /// Native MCP servers off: `--strict-mcp-config`.
    pub strict_mcp: bool,
    pub disabled_mcp_servers: Vec<String>,
}

/// The host's end of one worker.
pub trait WorkerLink: Send + Sync {
    fn send(&self, command: &Value) -> bool;
    fn terminate(&self);

    /// How many processes the worker's kill-group still holds: the worker itself, the CLI it
    /// runs, and whatever those have started. A number above two means something this chat ran
    /// (a build, say) is still going even with no tool call open — the silent check reads it.
    /// `None` when the link cannot say.
    fn tree_size(&self) -> Option<u32> {
        None
    }
}

pub type Spawned = (Arc<dyn WorkerLink>, mpsc::Receiver<WorkerOutput>);

pub trait Spawner: Send + Sync {
    fn spawn(&self, req: &SpawnRequest) -> Result<Spawned, String>;

    /// Run the titles helper on one job and answer the title (blocking; [`crate::titles`]).
    fn run_title(&self, _job: &Value) -> Result<String, String> {
        Err("titles are not available".into())
    }

    /// Run the titles helper in suggestion mode and answer up to three options, best first
    /// ([`crate::titles::suggest`]). A spawner that only answers one title keeps working.
    fn run_title_suggestions(&self, job: &Value) -> Result<Vec<String>, String> {
        self.run_title(job).map(|t| vec![t])
    }

    /// Run the triage helper on one job and answer `(needs you, reason)` ([`crate::triage`]).
    fn run_triage(&self, _job: &Value) -> Result<(bool, String), String> {
        Err("triage is not available".into())
    }

    /// Run the triage helper and answer the whole verdict, with the priority and next step when
    /// the helper gives them. A spawner that only answers a yes or no keeps working.
    fn run_triage_verdict(&self, job: &Value) -> Result<crate::triage::Verdict, String> {
        self.run_triage(job)
            .map(|(needs, reason)| crate::triage::Verdict::plain(needs, reason))
    }

    /// Run the autocomplete helper on one job and answer the completion ([`crate::autocomplete`]).
    fn run_autocomplete(&self, _job: &Value) -> Result<String, String> {
        Err("autocomplete is not available".into())
    }

    /// Run the gatekeeper helper on one job and answer its verdict JSON line. The chats crate
    /// never reads that JSON itself: the crate that runs the gate parses it.
    fn run_gatekeeper(&self, _job: &Value) -> Result<Value, String> {
        Err("the gatekeeper helper is not available".into())
    }

    /// Run the summarize helper on one job and answer the two-sentence summary
    /// ([`crate::summary`]). A spawner without the helper is simply "not available".
    fn run_summarize(&self, _job: &Value) -> Result<String, String> {
        Err("the summarize helper is not available".into())
    }

    /// Run the translate helper on one job (the Spanish layer: a rendering, a check of the
    /// reader's own Spanish, or a selection) and answer its JSON line as it is. The job always
    /// names a local model server; the caller reads the answer.
    fn run_translate(&self, _job: &Value) -> Result<Value, String> {
        Err("the translate helper is not available".into())
    }

    /// Run the titles helper's picture job: turn a picture chat's follow-up and the last round's
    /// prompt into the full new prompt, and say whether it changes that picture
    /// ([`crate::pictures`]). Answers the helper's JSON line; ended early once `cancel` is set.
    fn run_picture_prompt(&self, _job: &Value, _cancel: &AtomicBool) -> Result<Value, String> {
        Err("the picture prompt helper is not available".into())
    }

    /// The app is quitting: end any gatekeeper helper still running, so none outlives it.
    fn close_helpers(&self) {}

    /// The quit was called off: helpers may run again.
    fn open_helpers(&self) {}

    /// When an update of Claude Code last held up this spawner's starts: now while one runs, else
    /// the moment the last one let go. A limit on how long a start may take counts from there.
    fn last_held(&self) -> Option<std::time::Instant> {
        None
    }

    /// The only host tools a chat may call, when its worker's launch kept it to a list
    /// ([`RestrictedChats`]); `None` leaves it unrestricted. A spawner that runs no launch
    /// contributors restricts nobody.
    fn restricted(&self, _chat_id: &str) -> Option<Vec<String>> {
        None
    }

    /// What the launch of a new chat measured of its first request, handed out once
    /// ([`crate::startsize`]).
    fn launch_parts(&self, _chat_id: &str) -> Option<crate::startsize::Parts> {
        None
    }
}

/// Which chats may call only the host tools their launch listed, recorded as each worker is
/// launched. A lean launch keeps its chat to its own list; any other launch of that chat lifts what an earlier one recorded. The host's tool gate reads it for
/// every call the chat's worker makes ([`crate::hostcalls`]).
#[derive(Default)]
pub struct RestrictedChats(Mutex<HashMap<String, Vec<String>>>);

impl RestrictedChats {
    /// Record what one launch of `chat_id` says. Called before the worker starts, so no call of
    /// that worker can come in ahead of it.
    pub fn note_launch(&self, chat_id: &str, extras: &contrib::LaunchExtras) {
        let mut m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        match &extras.lean {
            Some(l) => {
                m.insert(chat_id.to_owned(), l.host_tools.clone());
            }
            None => {
                m.remove(chat_id);
            }
        }
    }

    /// The list `chat_id` is kept to, if its last launch kept it to one.
    pub fn get(&self, chat_id: &str) -> Option<Vec<String>> {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(chat_id)
            .cloned()
    }
}

/// How long the gatekeeper helper gets for one job. It sits inside the actor's hold deadline
/// ([`Limits::gate_deadline`], 75 s), so a helper that hangs fails the hold quietly.
pub const GATEKEEPER_TIMEOUT: Duration = Duration::from_secs(60);

/// Which kind of model gave a judgement ([`ChatRuntime::judge`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Judge {
    Claude,
    Local,
}

impl Judge {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Local => "local",
        }
    }
}

/// How long the translate helper gets for one job: a render makes at most two attempts of 35 s.
pub const TRANSLATE_TIMEOUT: Duration = Duration::from_secs(80);
/// What a translate job gets past its own limit, to start, to close its model call and to answer.
const TRANSLATE_SPARE: Duration = Duration::from_secs(4);

/// The title-job limits: at most 2 helper runs at once, 8 jobs in all.
pub(crate) struct TitleQueue {
    pub slots: tokio::sync::Semaphore,
    pub jobs: std::sync::atomic::AtomicUsize,
}

struct ProcessLink(helm_workers::WorkerProcess);
impl WorkerLink for ProcessLink {
    fn send(&self, command: &Value) -> bool {
        self.0.send(command)
    }
    fn terminate(&self) {
        self.0.terminate()
    }
    fn tree_size(&self) -> Option<u32> {
        self.0.job().active_processes()
    }
}

/// What a chat on a local model server changes in its launch: the model it asks for, where the
/// server is and the thinking budget, and the server's key in the worker's environment (never in
/// `launch.json`). The chat's effort stays in the launch: the worker turns it into a thinking
/// budget itself, and leaves the `--effort` switch off for a local model.
pub(crate) fn apply_local_launch(
    claude: &mut helm_workers::launch::ClaudeLaunch,
    env: &mut helm_workers::env::EnvMap,
    l: &LocalSpawn,
) -> Result<(), String> {
    let server = l
        .server
        .as_ref()
        .ok_or("The local model server was not resolved for this start.")?;
    claude.model = Some(l.model.clone());
    claude.local = Some(helm_workers::launch::LocalSpec {
        base_url: server.base_url.clone(),
        model: l.model.clone(),
        context_tokens: server.context_tokens,
        max_output_tokens: server.max_output_tokens,
        thinking_tokens: l.thinking_tokens,
        vision: server.vision,
        paid: server.paid,
    });
    env.set(helm_workers::launch::LOCAL_KEY_ENV, server.key.clone());
    Ok(())
}

/// Reads the person's saved Claude token from the credential store, each time it is asked, so a
/// token saved or forgotten applies to the next start.
pub type ChatTokenSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Put the saved Claude token in a launch's environment for the process that runs Claude: the
/// worker, or a helper that asks Claude. Only a Claude start gets it; a local-model start never
/// reads it, and any value the surrounding environment already had is dropped first, so only the
/// saved token can arrive. It travels as this one variable, read once by the process, and is
/// never part of `launch.json`, a job or a command line.
pub(crate) fn apply_chat_token(
    env: &mut helm_workers::env::EnvMap,
    source: Option<&ChatTokenSource>,
    local: bool,
) {
    env.remove(helm_workers::launch::CLAUDE_TOKEN_ENV);
    if local {
        return;
    }
    if let Some(token) = source.and_then(|read| read()) {
        env.set(helm_workers::launch::CLAUDE_TOKEN_ENV, token);
    }
}

/// The real spawner: stage `worker/src`, resolve Node on the worker's PATH, write `launch.json`,
/// and start `node <main.ts> <launch.json>` in a Job Object.
pub struct ProcessSpawner {
    /// Set at quit: a gatekeeper helper still running is ended, and none starts.
    closing: Arc<AtomicBool>,
    profile_dir: PathBuf,
    /// Paths handed to Node: the profile without Windows' verbatim prefix.
    data_root: String,
    debug: bool,
    worker_source: Option<PathBuf>,
    staged: Mutex<Option<PathBuf>>,
    contributors: LaunchContributors,
    chat_token: Option<ChatTokenSource>,
    /// Where the plan's limits are read, so no helper calls Claude while they are reached.
    db: Option<Arc<Database>>,
    /// The chats whose last launch kept them to their listed host tools.
    restricted: RestrictedChats,
    launch_parts: crate::startsize::LaunchParts,
}

impl ProcessSpawner {
    pub fn new(
        profile_dir: PathBuf,
        data_root: String,
        debug: bool,
        worker_source: Option<PathBuf>,
    ) -> Self {
        Self {
            closing: Arc::new(AtomicBool::new(false)),
            profile_dir,
            data_root,
            debug,
            worker_source,
            staged: Mutex::new(None),
            contributors: LaunchContributors::new(),
            chat_token: None,
            db: None,
            restricted: RestrictedChats::default(),
            launch_parts: Default::default(),
        }
    }

    /// Where the saved Claude token comes from. Without one, Claude starts as they always have.
    pub fn with_chat_token(mut self, source: ChatTokenSource) -> Self {
        self.chat_token = Some(source);
        self
    }

    /// The database the plan's limits are read from. Without one, helpers always run.
    pub fn with_db(mut self, db: Arc<Database>) -> Self {
        self.db = Some(db);
        self
    }

    /// The launch contributors every worker launch consults.
    pub fn with_contributors(mut self, contributors: LaunchContributors) -> Self {
        self.contributors = contributors;
        self
    }

    fn staged_main(&self) -> Result<PathBuf, String> {
        let mut staged = self.staged.lock().unwrap();
        if let Some(p) = staged.as_ref().filter(|p| p.is_file()) {
            return Ok(p.clone());
        }
        let source = self
            .worker_source
            .clone()
            .ok_or("Helm could not find its worker files. Reinstall Helm; your chats and settings are kept.")?;
        let main = stage::stage_worker(&source, &PathBuf::from(&self.data_root).join("runtime"))
            .map_err(|e| format!("Helm could not prepare its worker: {e}"))?;
        *staged = Some(main.clone());
        Ok(main)
    }
}

impl Spawner for ProcessSpawner {
    fn last_held(&self) -> Option<std::time::Instant> {
        helm_workers::claude_gate::gate().last_held()
    }

    fn spawn(&self, req: &SpawnRequest) -> Result<Spawned, String> {
        let main = self.staged_main()?;
        let mut env = helm_workers::env::worker_environment(&req.chat_id, &self.data_root);
        let extras = self.contributors.collect(&LaunchCtx {
            chat_id: &req.chat_id,
            cwd: &req.cwd,
        });
        // First, before anything that can fail: a worker of a chat kept to its list must never
        // run with the previous launch's answer.
        self.restricted.note_launch(&req.chat_id, &extras);
        contrib::apply_env(&mut env, &extras);
        let node = resolve_node(&NodeLookup::for_worker(&env)).map_err(|e| e.to_string())?;
        let (runtime, problem) = ClaudeRuntime::load(&self.profile_dir);
        if let Some(p) = problem {
            log::warn!("{p}; using the defaults");
        }
        let test = test_claude(
            self.debug,
            std::env::var("HELM_TEST_CLAUDE").ok().as_deref(),
        );
        let mut claude = claude_launch(
            &runtime,
            test.as_ref(),
            req.model.clone(),
            req.effort.clone(),
            req.resume_session_id.clone(),
        );
        // The chat's own fast-mode pick wins over the runtime file's (the new-chat default).
        claude.fast_mode = effective_fast_mode(req.fast_mode, runtime.fast_mode);
        claude.append_system_prompt = contrib::system_prompt(&extras);
        // The knowledge layers load in every chat (Claude and local-model alike: both run the
        // same CLI): skills as one plugin folder per layer for this chat's person and project,
        // and the merged agents under their plain names. Both stay absent while the layers have nothing to load. A chat for someone other
        // than this PC's own person leaves the owner's personal Claude Code settings out.
        let knowledge = helm_skills::launch::for_chat(&self.profile_dir, &req.chat_id);
        claude.plugin_dirs = knowledge.plugin_dirs;
        claude.agents_file = knowledge.agents_file;
        claude.setting_sources = knowledge.setting_sources;
        // The hook matcher a chat's rule triggers need, if any: the worker only registers its
        // rule-note hook when this arrives.
        claude.rule_matcher = knowledge.rule_matcher;
        claude.helper_rules = knowledge.helper_rules;
        if knowledge.shared_memory {
            claude.pin("autoMemoryEnabled", Value::Bool(false));
        }
        if let Some(l) = &req.local {
            apply_local_launch(&mut claude, &mut env, l)?;
        }
        apply_chat_token(&mut env, self.chat_token.as_ref(), req.local.is_some());
        claude.fork_session = req.fork_session;
        let worker_dir = PathBuf::from(&self.data_root)
            .join("workers")
            .join(&req.chat_id);
        let (host_tools, chat_tools_directory) = match &req.host {
            Some(h) => {
                claude.strict_mcp_config = h.strict_mcp;
                claude.disabled_mcp_servers = h.disabled_mcp_servers.clone();
                let dir = worker_dir.join("tools");
                crate::hostcalls::sweep_tools_dir(&dir);
                helm_core::privfs::create_private_dir_all(&dir)
                    .map_err(|e| format!("Helm could not make the host-tool folder: {e}"))?;
                let mut tools = h.tools.clone();
                // A lean chat is shown only the host tools named for it.
                if let Some(l) = &extras.lean {
                    helm_hosttools::spec::hide_outside(&mut tools, &l.host_tools);
                }
                (Some(tools), Some(dir.to_string_lossy().into_owned()))
            }
            None => (None, None),
        };
        // A new chat of the usual kind: how much each part of its start weighs.
        if req.resume_session_id.is_none() && extras.lean.is_none() {
            let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .filter(|_| claude.setting_sources.is_none())
                .map(PathBuf::from);
            let parts = crate::startsize::Parts::measure(
                &req.cwd,
                req.local.is_some(),
                &extras,
                claude.append_system_prompt.as_deref(),
                host_tools.as_ref(),
                home.as_deref(),
            );
            self.launch_parts.note(&req.chat_id, parts);
        }
        // Lean tools for a local chat: Claude Code's own MCP servers stay off (Helm's own tools
        // are not among them).
        if req
            .local
            .as_ref()
            .and_then(|l| l.server.as_ref())
            .is_some_and(|s| s.lean)
        {
            claude.strict_mcp_config = true;
        }
        // A lean chat has none of Claude Code's own tools or MCP servers (Helm's own server is not
        // among them). One with a prompt of its own has none of the knowledge layers or Claude
        // Code's own settings files either: nothing else reaches its system prompt.
        if extras.lean.is_some() {
            claude.lean = true;
            claude.strict_mcp_config = true;
        }
        if let Some(prompt) = extras.lean.as_ref().and_then(|l| l.system_prompt.clone()) {
            claude.system_prompt = Some(prompt);
            claude.append_system_prompt = None;
            claude.plugin_dirs.clear();
            claude.agents_file = None;
            claude.setting_sources = Some(vec!["local".to_owned()]);
        }
        let launch = Launch {
            chat_id: req.chat_id.clone(),
            harness: "claude",
            cwd: req.cwd.clone(),
            claude,
            limits: None,
            host_tools,
            chat_tools_directory,
        };
        let launch_path = launch
            .write(&worker_dir)
            .map_err(|e| format!("Helm could not write the launch file: {e}"))?;
        // Never in the middle of a Claude Code update: the start waits for it to end.
        let pass = helm_workers::claude_gate::gate()
            .launch(None, Some(&self.closing))
            .ok_or("Helm is quitting")?;
        let spec = SpawnSpec {
            node: node.path,
            script: main,
            launch: launch_path,
            cwd: PathBuf::from(&req.cwd),
            env: env.into_pairs(),
            max_record_bytes: MAX_RECORD_BYTES,
            low_priority: runtime.low_priority,
        };
        let (proc_, rx) = helm_workers::spawn_held(spec, Some(pass))
            .map_err(|e| format!("Helm could not start the worker: {e}"))?;
        Ok((Arc::new(ProcessLink(proc_)), rx))
    }

    fn run_title(&self, job: &Value) -> Result<String, String> {
        let out = self.run_helper("titles", job, crate::titles::HOST_TIMEOUT)?;
        match (
            out.get("title").and_then(Value::as_str),
            out.get("error").and_then(Value::as_str),
        ) {
            (Some(t), _) => Ok(t.to_owned()),
            (_, Some(e)) => Err(e.to_owned()),
            _ => Err("the helper gave no title".into()),
        }
    }

    fn run_title_suggestions(&self, job: &Value) -> Result<Vec<String>, String> {
        let out = self.run_helper("titles", job, crate::titles::SUGGEST_TIMEOUT)?;
        let list: Vec<String> = out
            .get("titles")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        match (list.is_empty(), out.get("error").and_then(Value::as_str)) {
            (false, _) => Ok(list),
            (true, Some(e)) => Err(e.to_owned()),
            (true, None) => Err("the helper gave no titles".into()),
        }
    }

    fn run_triage(&self, job: &Value) -> Result<(bool, String), String> {
        let out = self.run_helper("triage", job, crate::triage::HOST_TIMEOUT)?;
        match (
            out.get("needs").and_then(Value::as_bool),
            out.get("reason").and_then(Value::as_str),
            out.get("error").and_then(Value::as_str),
        ) {
            (Some(n), reason, _) => Ok((n, reason.unwrap_or_default().to_owned())),
            (_, _, Some(e)) => Err(e.to_owned()),
            _ => Err("the helper gave no verdict".into()),
        }
    }

    fn run_triage_verdict(&self, job: &Value) -> Result<crate::triage::Verdict, String> {
        let out = self.run_helper("triage", job, crate::triage::HOST_TIMEOUT)?;
        match (
            out.get("needs").and_then(Value::as_bool),
            out.get("reason").and_then(Value::as_str),
            out.get("error").and_then(Value::as_str),
        ) {
            (Some(needs), reason, _) => Ok(crate::triage::Verdict {
                needs,
                reason: reason.unwrap_or_default().to_owned(),
                priority: out
                    .get("priority")
                    .and_then(Value::as_str)
                    .and_then(crate::triage::Priority::parse),
                next_step: out
                    .get("nextStep")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                kind: out
                    .get("kind")
                    .and_then(Value::as_str)
                    .and_then(crate::triage::Kind::parse),
            }),
            (_, _, Some(e)) => Err(e.to_owned()),
            _ => Err("the helper gave no verdict".into()),
        }
    }

    fn run_autocomplete(&self, job: &Value) -> Result<String, String> {
        let out = self.run_helper("autocomplete", job, crate::autocomplete::DEADLINE)?;
        match (
            out.get("completion").and_then(Value::as_str),
            out.get("error").and_then(Value::as_str),
        ) {
            (Some(c), _) => Ok(c.to_owned()),
            (_, Some(e)) => Err(e.to_owned()),
            _ => Err("the helper gave no completion".into()),
        }
    }

    fn run_gatekeeper(&self, job: &Value) -> Result<Value, String> {
        if self.closing.load(Ordering::SeqCst) {
            return Err("Helm is quitting".into());
        }
        // A job somebody waits on names a shorter limit for the whole of it.
        let whole = job.get("wholeMs").and_then(Value::as_u64);
        let limit = whole.map_or(GATEKEEPER_TIMEOUT, |ms| {
            Duration::from_millis(ms).min(GATEKEEPER_TIMEOUT)
        });
        self.run_helper_job("gatekeeper", job, limit, Some(&self.closing))
    }

    fn run_translate(&self, job: &Value) -> Result<Value, String> {
        if self.closing.load(Ordering::SeqCst) {
            return Err("Helm is quitting".into());
        }
        // A job somebody waits on names a shorter limit for the whole of it. The helper keeps to it
        // and answers with what it has; this one is for a helper that does not.
        let whole = job.get("wholeMs").and_then(Value::as_u64);
        let limit = whole.map_or(TRANSLATE_TIMEOUT, |ms| {
            (Duration::from_millis(ms) + TRANSLATE_SPARE).min(TRANSLATE_TIMEOUT)
        });
        self.run_helper_job("translate", job, limit, Some(&self.closing))
    }

    fn run_picture_prompt(&self, job: &Value, cancel: &AtomicBool) -> Result<Value, String> {
        if self.closing.load(Ordering::SeqCst) {
            return Err("Helm is quitting".into());
        }
        let out =
            self.run_helper_job("titles", job, crate::pictures::MERGE_TIMEOUT, Some(cancel))?;
        match out.get("error").and_then(Value::as_str) {
            Some(e) => Err(e.to_owned()),
            None => Ok(out),
        }
    }

    fn run_summarize(&self, job: &Value) -> Result<String, String> {
        let out = self.run_helper("summarize", job, crate::summary::HOST_TIMEOUT)?;
        match (
            out.get("summary").and_then(Value::as_str),
            out.get("error").and_then(Value::as_str),
        ) {
            (Some(s), _) => Ok(s.to_owned()),
            (_, Some(e)) => Err(e.to_owned()),
            _ => Err("the helper gave no summary".into()),
        }
    }

    fn close_helpers(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    fn open_helpers(&self) {
        self.closing.store(false, Ordering::SeqCst);
    }

    fn restricted(&self, chat_id: &str) -> Option<Vec<String>> {
        self.restricted.get(chat_id)
    }

    fn launch_parts(&self, chat_id: &str) -> Option<crate::startsize::Parts> {
        self.launch_parts.take(chat_id)
    }
}

impl ProcessSpawner {
    /// Run `helpers/<name>/src/main.ts` (beside the worker's source: `<repo>/worker/src` →
    /// `<repo>/helpers`) on one job and answer its JSON line.
    fn run_helper(&self, name: &str, job: &Value, timeout: Duration) -> Result<Value, String> {
        self.run_helper_job(name, job, timeout, None)
    }

    /// Run one helper job, ended early once `cancel` is set.
    fn run_helper_job(
        &self,
        name: &str,
        job: &Value,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value, String> {
        // The offline translator runs on its own files: no model, no Claude Code, no sign-in.
        let offline =
            name == "translate" && job.get("task").and_then(Value::as_str) == Some("offline");
        let local = offline || job.get("localKey").is_some();
        let shut = || {
            let db = self.db.as_ref()?;
            helm_core::plan_limits::claude_shut(db, helm_core::now_ms())
        };
        if !local && shut().is_some() {
            return Err("Claude's limit is reached".into());
        }
        // The job's time limit includes any wait for a Claude Code update to end, and the pass is
        // held until the job is over: it starts Claude Code at a moment only the helper knows.
        let deadline = std::time::Instant::now() + timeout;
        let _pass = if offline {
            None
        } else {
            let pass = helm_workers::claude_gate::gate().launch(Some(deadline), cancel);
            Some(pass.ok_or("Claude Code is being updated")?)
        };
        let script = self
            .worker_source
            .as_ref()
            .and_then(|w| {
                w.parent()?
                    .parent()
                    .map(|r| r.join(format!("helpers/{name}/src/main.ts")))
            })
            .filter(|p| p.is_file())
            .ok_or_else(|| format!("Helm could not find its {name} helper."))?;
        let mut env = helm_workers::env::base_environment();
        env.set(
            helm_workers::env::NODE_COMPILE_CACHE,
            helm_workers::env::compile_cache_dir(&self.data_root),
        );
        let node = resolve_node(&NodeLookup::for_worker(&env)).map_err(|e| e.to_string())?;
        let mut job = job.clone();
        // A saved background model that is no longer offered runs as its family's newest.
        if let Some(m) = job.get("model").and_then(Value::as_str) {
            job["model"] = Value::String(crate::catalogue::current_id(&self.profile_dir, m));
        }
        // A background job routed at a local model server carries that server's key. It travels
        // like a worker launch does: as one environment variable the helper reads once, never in
        // the job JSON on stdin.
        if let Some(k) = job.get("localKey").and_then(Value::as_str) {
            let k = k.to_owned();
            if let Some(obj) = job.as_object_mut() {
                obj.remove("localKey");
            }
            env.set(helm_workers::launch::LOCAL_KEY_ENV, k);
        }
        // A job on Claude signs in with the saved token the same way (the usage meter has its own
        // path and never gets it).
        apply_chat_token(&mut env, self.chat_token.as_ref(), local);
        let (runtime, _) = ClaudeRuntime::load(&self.profile_dir);
        let low = runtime.low_priority;
        if let Some(t) = test_claude(
            self.debug,
            std::env::var("HELM_TEST_CLAUDE").ok().as_deref(),
        ) {
            job["command"] = Value::String(t.command);
            job["commandArgs"] = serde_json::json!(t.args);
        } else if !runtime.executable.is_empty() {
            job["command"] = Value::String(runtime.executable);
        }
        crate::titles::run_helper_until(
            &node.path,
            &script,
            env.into_pairs(),
            &job,
            deadline.saturating_duration_since(std::time::Instant::now()),
            low,
            cancel,
        )
    }
}

/// What other threads can see of an actor without asking it.
pub(crate) struct Live {
    pub thread: ThreadState,
    pub has_worker: bool,
    pub last_used: Instant,
    /// Running with no worker output for the stall limit.
    pub stalled: bool,
    /// The skills the worker's `get_state` reported.
    pub skills: Vec<SkillInfo>,
    /// The panel-context generation: bumped on each worker launch and compaction.
    pub context_gen: u64,
    /// The model name a local chat's running worker was launched with (Ollama's variant of the
    /// model, for one); `None` for a Claude chat or when no worker runs.
    pub local_model: Option<String>,
    /// The local server this chat's open turn has a request against; `None` for a Claude chat or
    /// when no turn is open. Lets one chat count the others waiting on the same server.
    pub server_id: Option<String>,
    /// Unix ms when this chat's current turn opened; `None` while no turn is open. Turns on one
    /// server are answered in the order their requests arrived, which this approximates.
    pub turn_opened_ms: Option<i64>,
    /// This chat is open and silent while the model server is answering something else:
    /// how many of Helm's own local chats would be answered first, or 0 when the count is not
    /// known. The mirror of the chat record's `localAhead` (the [`crate::store`] read); set and
    /// cleared by the maintenance tick's check, the first output, and the turn's end.
    pub local_ahead: Option<i64>,
    /// This chat's turn is held at its start because the server already carries its cap of our
    /// chats: the place it took in the line (smaller goes first). A chat held here is not working,
    /// so it does not count against the cap, and the oldest waiter starts first.
    pub held_at_start: Option<u64>,
    /// The queue class of this chat's held turn start, while one is held ([`crate::queue`]).
    /// Lets the chats waiting on the same place order themselves.
    pub hold_class: Option<crate::queue::QueueClass>,
    /// Why this chat's turn start waits (`crate::queue` reason code), while it does. The mirror
    /// of the chat record's `queueReason`.
    pub hold_reason: Option<&'static str>,
    /// What the plan's rules said, while Claude's allowance is what this start waits for.
    pub hold_wait: Option<helm_core::plan_limits::Wait>,
    /// The queue pushed this chat's held start to the front of its line.
    pub hold_top: bool,
}

/// One local model server's load right now: chats with a turn open on it and working, and chats
/// whose turn is open but waits in the server's queue. See [`ChatRuntime::local_load`].
#[derive(Clone, Debug, PartialEq)]
pub struct ServerLoad {
    pub server_id: String,
    pub working: usize,
    pub queued: usize,
}

/// One chat with a turn open right now. See [`ChatRuntime::active_chats`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActiveChat {
    pub chat_id: String,
    pub server_id: Option<String>,
    pub since_ms: i64,
}

/// What a local server last said about requests waiting on it, and when. Filled only while some
/// chat has a request open against that server — never at start-up, never on a plain timer.
pub(crate) struct QueueSeen {
    /// When the server last answered (or failed to).
    pub at: Instant,
    /// The server's answer; `None` when it reports no such thing or did not answer.
    pub info: Option<crate::local::QueueInfo>,
    /// When `info` was last read successfully. A failed read keeps the old answer only for a
    /// while: a server that has gone quiet must not stay "busy" on a reading from long ago.
    pub good_at: Option<Instant>,
    /// A read of the server is already on its way.
    pub fetching: bool,
}

#[derive(Clone)]
pub(crate) struct ActorHandle {
    pub tx: mpsc::Sender<Cmd>,
    pub live: Arc<Mutex<Live>>,
}

pub(crate) struct Shared {
    pub db: Arc<Database>,
    pub clock: Arc<Clock>,
    pub events: Arc<dyn EventSink>,
    pub spawner: Arc<dyn Spawner>,
    pub cfg: RuntimeConfig,
    pub handle: tokio::runtime::Handle,
    pub actors: Mutex<HashMap<String, ActorHandle>>,
    pub shutting_down: AtomicBool,
    /// The last published attention summary ([`crate::attention::publish`]).
    pub attention: Mutex<Option<AttentionSummary>>,
    pub titles: TitleQueue,
    /// Chats whose hover summary is being made on this PC right now ([`crate::summary`]): at
    /// most one per chat at a time.
    pub summaries: Mutex<std::collections::HashSet<String>>,
    pub triage: Mutex<crate::triage::Gate>,
    pub autocomplete: Mutex<crate::autocomplete::AutocompleteGate>,
    /// Host tools and the worker-message registry, attached once the app's services exist.
    pub host: std::sync::OnceLock<crate::hostcalls::HostSeam>,
    /// AFK's say over interactions and turns ([`crate::seams::AfkPolicy`]), installed once.
    pub afk: std::sync::OnceLock<Arc<dyn crate::seams::AfkPolicy>>,
    /// A project's startup instructions for a chat's first message ([`crate::seams::StartupSeam`]),
    /// installed once. Without it no message carries any.
    pub startup: std::sync::OnceLock<Arc<dyn crate::seams::StartupSeam>>,
    pub follow: std::sync::OnceLock<crate::follow::Follow>,
    /// The question gate ([`crate::seams::QuestionGate`]), installed once. Without it every card
    /// follows the normal path.
    pub gate: std::sync::OnceLock<Arc<dyn crate::seams::QuestionGate>>,
    /// The stop judge ([`crate::seams::StopJudge`]), installed once. Without it every clean turn
    /// end finishes at once.
    pub stop_judge: std::sync::OnceLock<Arc<dyn crate::seams::StopJudge>>,
    /// When a chat the plan's allowance stopped may go on ([`ChatRuntime::set_limit_clock`]).
    pub limit_clock: std::sync::OnceLock<Arc<dyn crate::seams::LimitClock>>,
    /// The model a failing chat carries on with ([`ChatRuntime::set_next_model`]).
    pub next_model: std::sync::OnceLock<Arc<dyn crate::seams::NextModel>>,
    /// The local model servers ([`crate::local::LocalModels`]), installed once.
    pub local: std::sync::OnceLock<crate::local::SharedLocal>,
    /// Keeps the password share links taken out of messages ([`crate::links`]).
    pub links: std::sync::OnceLock<Arc<dyn helm_core::share_link::LinkKeeper>>,
    /// Per local server: what it last said about requests waiting on it ([`QueueSeen`]).
    pub local_queue: Mutex<HashMap<String, QueueSeen>>,
    /// Every worker exit, logged, grouped into incidents, and its crashes remembered for the
    /// outage watch ([`crate::exits`]).
    pub exits: crate::exits::ExitLog,
    /// The launch keys each chat's worker was last launched with ([`crate::hostcalls::launch`]),
    /// for `app_help` to teach only the tools that launch lists.
    pub launched_keys: Mutex<HashMap<String, helm_hosttools::LaunchKeys>>,
    /// Brings the outage watch's next look forward.
    pub outage_poke: tokio::sync::Notify,
    /// Brings the build queue's next look forward: a chat's status just changed, which is what
    /// settles a finished entry ([`crate::buildqueue`]).
    pub build_queue_poke: tokio::sync::Notify,
    /// Per running build-queue entry: since when its whole chat tree has stood quiet. Empty
    /// after a restart, so a running entry's quiet window must be lived again.
    pub build_queue_quiet: Mutex<HashMap<String, i64>>,
    /// Per waiting build-queue entry whose start failed: how many times in a row, and the time
    /// before which it is not tried again, so a start that keeps failing backs off.
    pub build_queue_failed: Mutex<HashMap<String, (u32, i64)>>,
}

/// The runtime service.
#[derive(Clone)]
pub struct ChatRuntime {
    pub(crate) sh: Arc<Shared>,
}

impl ChatRuntime {
    pub fn new(
        db: Arc<Database>,
        clock: Arc<Clock>,
        events: Arc<dyn EventSink>,
        spawner: Arc<dyn Spawner>,
        cfg: RuntimeConfig,
        handle: tokio::runtime::Handle,
    ) -> Self {
        let cfg_profile = cfg.profile_dir.clone();
        let rt = Self {
            sh: Arc::new(Shared {
                db,
                clock,
                events,
                spawner,
                cfg,
                handle,
                actors: Mutex::new(HashMap::new()),
                shutting_down: AtomicBool::new(false),
                attention: Mutex::new(None),
                titles: TitleQueue {
                    slots: tokio::sync::Semaphore::new(crate::titles::MAX_CONCURRENT),
                    jobs: std::sync::atomic::AtomicUsize::new(0),
                },
                summaries: Mutex::new(std::collections::HashSet::new()),
                triage: Mutex::new(Default::default()),
                autocomplete: Mutex::new(Default::default()),
                host: std::sync::OnceLock::new(),
                afk: std::sync::OnceLock::new(),
                startup: std::sync::OnceLock::new(),
                follow: std::sync::OnceLock::new(),
                gate: std::sync::OnceLock::new(),
                stop_judge: std::sync::OnceLock::new(),
                limit_clock: std::sync::OnceLock::new(),
                next_model: std::sync::OnceLock::new(),
                local: std::sync::OnceLock::new(),
                links: std::sync::OnceLock::new(),
                local_queue: Mutex::new(HashMap::new()),
                exits: crate::exits::ExitLog::new(&cfg_profile),
                launched_keys: Mutex::new(HashMap::new()),
                outage_poke: tokio::sync::Notify::new(),
                build_queue_poke: tokio::sync::Notify::new(),
                build_queue_quiet: Mutex::new(HashMap::new()),
                build_queue_failed: Mutex::new(HashMap::new()),
            }),
        };
        rt.start_tick();
        rt.start_build_queue_watch();
        rt
    }

    /// Attach host tools and the worker-message registry (once, after the app's services are
    /// built). Workers launched afterwards list the host tools.
    pub fn attach_host(&self, seam: crate::hostcalls::HostSeam) {
        if self.sh.host.set(seam).is_err() {
            log::warn!("host tools attached twice; keeping the first");
        }
    }

    /// Install the local model servers (once, at startup). Without them a chat on a local model
    /// cannot start.
    pub fn set_local_models(&self, local: crate::local::SharedLocal) {
        if self.sh.local.set(local).is_err() {
            log::warn!("local models installed twice; keeping the first");
        }
    }

    /// The local model servers, if installed.
    pub fn local_models(&self) -> Option<crate::local::SharedLocal> {
        self.sh.local.get().cloned()
    }

    /// The maintenance tick (every `limits.tick`): ask busy actors to check for a stall, and
    /// republish attention so expired snoozes show again. It stops when the runtime is dropped.
    fn start_tick(&self) {
        let weak = Arc::downgrade(&self.sh);
        let every = self.sh.cfg.limits.tick;
        self.sh.handle.spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(sh) = weak.upgrade() else { break };
                let rt = ChatRuntime { sh: sh.clone() };
                rt.look_again();
                let local: Vec<ActorHandle> = sh
                    .actors
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|h| h.live.lock().unwrap().local_model.is_some())
                    .cloned()
                    .collect();
                for h in local {
                    let _ = enqueue(&h.tx, Cmd::HelpersCheck);
                }
                // A chat that is doing nothing has no business holding a saved send: one that
                // has sat there for two ticks was never handed over, so it is handed over now.
                // Never while a GPU hold is on or a picture is being made: those keep messages
                // back on purpose, and their end hands them over.
                let picture = rt.local_models().is_some_and(|l| l.picture_in_progress());
                if !crate::submit::gpu_hold_on(&rt) && !picture {
                    let old = helm_core::now_ms()
                        - i64::try_from(every.as_millis() * 2).unwrap_or(i64::MAX / 2);
                    let idle: Vec<(String, ActorHandle)> = sh
                        .actors
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(_, h)| !h.live.lock().unwrap().thread.status.is_busy())
                        .map(|(id, h)| (id.clone(), h.clone()))
                        .collect();
                    for (chat_id, h) in idle {
                        let stuck = sh
                            .db
                            .snapshot(|tx| {
                                tx.query_row(
                                    "SELECT EXISTS(SELECT 1 FROM submissions
                                     WHERE chat_id = ?1 AND state = 'saved' AND created_at <= ?2)",
                                    rusqlite::params![chat_id, old],
                                    |r| r.get::<_, bool>(0),
                                )
                            })
                            .unwrap_or(false);
                        if stuck {
                            let _ = enqueue(&h.tx, Cmd::Unstick { auto: true });
                        }
                    }
                    crate::submit::hand_over_missed(&rt, old);
                }
                crate::attention::publish(&sh);
                crate::triage::pass(&sh);
                crate::finished::pass(&sh);
                crate::buildfiles::pass(&sh);
                ChatRuntime { sh: sh.clone() }.apply_send_behavior();
            }
        });
    }

    /// The build queue's look ([`crate::buildqueue`]): every minute, and at once when a chat's
    /// status changes, settle a running entry whose whole chat tree has been quiet for two
    /// minutes, then start the next waiting one if nothing holds the slot. It does nothing while
    /// the app is quitting.
    fn start_build_queue_watch(&self) {
        let me = self.clone();
        self.sh.handle.spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
                    _ = me.sh.build_queue_poke.notified() => {}
                }
                if me.sh.shutting_down.load(Ordering::SeqCst) {
                    continue;
                }
                let rt = me.clone();
                let starter = crate::buildqueue::ChatStarter { rt: me.clone() };
                // Starting a chat is chat_create's heavier work: keep it off the shared task.
                let _ = tokio::task::spawn_blocking(move || {
                    crate::buildqueue::tick(&rt, helm_core::now_ms(), &starter)
                })
                .await;
            }
        });
    }

    /// What each local model server is busy with right now: how many of this PC's chats have a
    /// turn open on it, and how many of those wait in the server's queue. Read from the actors'
    /// live state — it asks the servers nothing and starts nothing, so a coordinator can check
    /// the load cheaply before opening another local chat.
    pub fn local_load(&self) -> Vec<ServerLoad> {
        let mut per: std::collections::BTreeMap<String, ServerLoad> = Default::default();
        for h in self.sh.actors.lock().unwrap().values() {
            let live = h.live.lock().unwrap();
            let Some(server) = live.server_id.as_ref() else {
                continue;
            };
            if !live.thread.working() {
                continue;
            }
            let e = per.entry(server.clone()).or_insert_with(|| ServerLoad {
                server_id: server.clone(),
                working: 0,
                queued: 0,
            });
            if live.local_ahead.is_some() {
                e.queued += 1;
            } else {
                e.working += 1;
            }
        }
        per.into_values().collect()
    }

    /// What the rules on Claude's plan limits answered each chat that waits for its allowance.
    pub(crate) fn hold_waits(&self) -> HashMap<String, helm_core::plan_limits::Wait> {
        self.sh
            .actors
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, h)| Some((id.clone(), h.live.lock().unwrap().hold_wait?)))
            .collect()
    }

    /// Have every busy chat look at itself now: a start that waits goes through the queue's gate
    /// again, and one that has gone quiet is noticed. The tick does this by itself; whoever
    /// changes what a start waits for calls it to save that wait.
    pub fn look_again(&self) {
        let sh = &self.sh;
        let minutes = sh
            .db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(stall_minutes(tx)))
            .unwrap_or(DEFAULT_STALL_MINUTES);
        let after = sh.cfg.limits.stall_unit * minutes;
        // A local server answers one request at a time, so a local chat's gaps between outputs
        // are longer by nature: it gets twice the quiet before a silent.
        let local_after = after * 2;
        let busy: Vec<ActorHandle> = sh
            .actors
            .lock()
            .unwrap()
            .values()
            .filter(|h| h.live.lock().unwrap().thread.status.is_busy())
            .cloned()
            .collect();
        for h in busy {
            let _ = enqueue(&h.tx, Cmd::StallCheck { after, local_after });
        }
    }

    /// What the plan has left, from a Claude process that is already running, or `None` when no
    /// chat has one that can say within `at_most`. No model is called and no chat notices. Not
    /// for an async thread: it waits.
    pub fn plan_usage_now(&self, at_most: Duration) -> Option<Value> {
        /// Chats asked before giving up: the first is nearly always enough.
        const ASK: usize = 3;
        let mut live: Vec<ActorHandle> = self.sh.actors.lock().unwrap().values().cloned().collect();
        // A busy chat has a process; an idle one may.
        live.sort_by_key(|h| !h.live.lock().unwrap().thread.status.is_busy());
        let each = at_most / ASK as u32;
        let mut asked = 0;
        for h in live {
            let (reply, answer) = tokio::sync::oneshot::channel();
            if enqueue(&h.tx, Cmd::PlanUsage { reply }).is_err() {
                continue;
            }
            let got = self
                .sh
                .handle
                .block_on(async { tokio::time::timeout(each, answer).await });
            match got {
                Ok(Ok(v)) if v.get("ok") == Some(&Value::Bool(true)) => return Some(v),
                // Said at once that it has no process: not worth counting.
                Ok(Err(_)) => {}
                _ => {
                    asked += 1;
                    if asked == ASK {
                        break;
                    }
                }
            }
        }
        None
    }

    /// The chats working right now, by their own turn or a helper's: each with the server its turn runs on (nothing
    /// for a Claude chat) and when the turn opened. Chats held at their start wait, so they
    /// are not here — the queue's own table has them. Read from the actors' live state; the
    /// queue panel draws these above the waiting rows.
    pub(crate) fn active_chats(&self) -> Vec<ActiveChat> {
        let mut out: Vec<ActiveChat> = self
            .sh
            .actors
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, h)| {
                let l = h.live.lock().unwrap();
                if !l.thread.working() || l.held_at_start.is_some() {
                    return None;
                }
                let helpers = l.thread.subagents.iter();
                let since = l.turn_opened_ms.or_else(|| {
                    helpers
                        .filter(|s| s.status == SubagentStatus::Running)
                        .map(|s| s.started_at)
                        .min()
                });
                Some(ActiveChat {
                    chat_id: id.clone(),
                    server_id: l.server_id.clone(),
                    since_ms: since.unwrap_or_else(helm_core::now_ms),
                })
            })
            .collect();
        out.sort_by_key(|a| (a.since_ms, a.chat_id.clone()));
        out
    }

    /// Hand every chat the stored send behaviour. The maintenance tick calls this, so a change
    /// applies within one tick.
    pub fn apply_send_behavior(&self) {
        let sb = self
            .sh
            .db
            .snapshot(|tx| {
                Ok::<_, rusqlite::Error>(send_behavior::resolve(
                    helm_core::prefs::read(tx, "sendBehavior").as_ref(),
                ))
            })
            .unwrap_or(send_behavior::HOME_DEFAULTS);
        let handles: Vec<ActorHandle> = self.sh.actors.lock().unwrap().values().cloned().collect();
        for h in handles {
            let _ = enqueue(&h.tx, Cmd::SendBehavior(sb));
        }
    }

    /// `model_catalogue {refresh: true}`: ask a chat with a live worker to re-read `get_state`.
    /// Answers false when no worker is running (the cached catalogue stands).
    pub async fn refresh_catalogue(&self) -> bool {
        // A chat on a local model reports that server's models, not Claude's: never ask one.
        let live: Option<String> = self
            .sh
            .actors
            .lock()
            .unwrap()
            .iter()
            .find(|(_, h)| {
                let l = h.live.lock().unwrap();
                l.has_worker && l.local_model.is_none()
            })
            .map(|(id, _)| id.clone());
        let Some(chat) = live else { return false };
        self.ask(
            &chat,
            |reply| Cmd::RefreshCatalogue { reply },
            Duration::from_secs(10),
        )
        .await
        .unwrap_or(false)
    }

    pub fn db(&self) -> &Arc<Database> {
        &self.sh.db
    }
    pub fn clock(&self) -> &Arc<Clock> {
        &self.sh.clock
    }
    /// The spawner this runtime runs its workers and helpers with, for the crate that runs
    /// the gatekeeper helper (the gatekeeper itself never starts workers).
    pub fn spawner(&self) -> Arc<dyn Spawner> {
        self.sh.spawner.clone()
    }
    /// True once the quit sequence has started: nothing new should start.
    pub fn is_shutting_down(&self) -> bool {
        self.sh.shutting_down.load(Ordering::SeqCst)
    }
    pub fn limits(&self) -> &Limits {
        &self.sh.cfg.limits
    }
    pub fn handle(&self) -> &tokio::runtime::Handle {
        &self.sh.handle
    }

    /// The chat's actor, started when missing.
    pub(crate) fn actor(&self, chat_id: &str) -> ActorHandle {
        let mut map = self.sh.actors.lock().unwrap();
        if let Some(h) = map.get(chat_id) {
            if !h.tx.is_closed() {
                return h.clone();
            }
        }
        let h = actor::start(self.sh.clone(), chat_id.to_owned());
        map.insert(chat_id.to_owned(), h.clone());
        h
    }

    /// Blocking. Put one judgement to the gatekeeper's helper: on Claude, and while Claude's limit
    /// is reached on the local model that is loaded and idle, so a chat that may go on is not
    /// kept waiting for the limit.
    pub fn judge(&self, job: &Value) -> Result<(Value, Judge), String> {
        let shut = helm_core::plan_limits::claude_shut(&self.sh.db, helm_core::now_ms());
        if shut.is_none() {
            let v = self.sh.spawner.run_gatekeeper(job)?;
            return Ok((v, Judge::Claude));
        }
        let mut job = job.clone();
        crate::background::on_local(&self.sh, crate::background::Small::Draft, &mut job)?;
        let v = self.sh.spawner.run_gatekeeper(&job)?;
        Ok((v, Judge::Local))
    }

    /// Blocking. [`Self::judge`] for a chat on a local model: asked of a local model only, so its
    /// words stay on this PC. The loaded one answers, after what it is already doing.
    pub fn judge_local(&self, job: &Value) -> Result<(Value, Judge), String> {
        if crate::submit::gpu_hold_on(self) {
            return Err("the graphics card is held".into());
        }
        let mut job = job.clone();
        crate::background::on_local(&self.sh, crate::background::Small::Title, &mut job)?;
        let v = self.sh.spawner.run_gatekeeper(&job)?;
        Ok((v, Judge::Local))
    }

    /// What a local chat's turn waits for on the graphics card, or `None` once it waits no more.
    pub fn card_wait(&self, chat_id: &str, why: Option<&str>) {
        let _ = self.command(chat_id, Cmd::CardWait(why.map(str::to_owned)));
    }

    /// Hand a command to the chat's actor. On a full channel a "send soon" is retried
    /// for up to [`Limits::send_soon`] and logged if it never fits; anything else is a refusal
    /// ("your message is saved"). Use [`Self::command_soon`] to act when a send soon gives up.
    pub(crate) fn command(&self, chat_id: &str, cmd: Cmd) -> Result<(), ApiError> {
        self.command_soon(chat_id, cmd, |_| {})
    }

    /// [`Self::command`], calling `gave_up` with the command if a send soon never fits.
    pub(crate) fn command_soon(
        &self,
        chat_id: &str,
        cmd: Cmd,
        gave_up: impl FnOnce(Cmd) + Send + 'static,
    ) -> Result<(), ApiError> {
        if self.sh.shutting_down.load(Ordering::SeqCst) {
            return Err(ApiError::new(
                "refused",
                "Helm is shutting down; your message is saved.",
            ));
        }
        let tx = self.actor(chat_id).tx;
        match enqueue(&tx, cmd) {
            Ok(()) => Ok(()),
            Err(cmd) if lane(&cmd) == Lane::Soon => {
                let chat = chat_id.to_owned();
                let within = self.sh.cfg.limits.send_soon;
                self.sh.handle.spawn(async move {
                    if let Err(cmd) = send_soon(&tx, cmd, within).await {
                        log::warn!("chat {chat}: its command channel stayed full; giving up");
                        gave_up(cmd);
                    }
                });
                Ok(())
            }
            Err(_) => Err(ApiError::new(
                "busy",
                "Helm is busy with this chat; your message is saved, send it again in a moment.",
            )),
        }
    }

    /// The commands and skills for the chat's `/` menu. Its own worker's list when it
    /// has one; else another live worker's in the same folder; else the last list any worker
    /// reported for that folder (so a fresh chat has a list). A list seen here is
    /// remembered for its folder.
    pub fn skills(&self, chat_id: &str) -> Vec<SkillInfo> {
        let live: Vec<(String, Vec<SkillInfo>)> = {
            let map = self.sh.actors.lock().unwrap();
            map.iter()
                .map(|(id, h)| (id.clone(), h.live.lock().unwrap().skills.clone()))
                .filter(|(_, s)| !s.is_empty())
                .collect()
        };
        let cwd_of = |id: &str| -> Option<String> {
            self.db()
                .snapshot(|t| crate::store::get_chat(t, id, 0))
                .ok()
                .flatten()
                .map(|c| c.cwd)
        };
        let Some(cwd) = cwd_of(chat_id) else {
            return Vec::new();
        };
        let dir = &self.sh.cfg.profile_dir;
        let key = crate::catalogue::folder_key(&cwd);
        let own = live.iter().find(|(id, _)| id == chat_id);
        let found = own.or_else(|| {
            live.iter()
                .find(|(id, _)| cwd_of(id).is_some_and(|c| crate::catalogue::folder_key(&c) == key))
        });
        match found {
            Some((_, skills)) => {
                if let Err(e) =
                    crate::catalogue::remember_skills(dir, &cwd, skills, helm_core::now_ms())
                {
                    log::warn!("skills cache not written: {e}");
                }
                skills.clone()
            }
            None => crate::catalogue::cached_skills(dir, &cwd),
        }
    }

    /// The chat's panel-context generation (0 before its first worker launch).
    pub fn context_gen(&self, chat_id: &str) -> crate::seams::ContextGen {
        let map = self.sh.actors.lock().unwrap();
        crate::seams::ContextGen(
            map.get(chat_id)
                .map(|h| h.live.lock().unwrap().context_gen)
                .unwrap_or(0),
        )
    }

    /// Pre-warm: start the chat's worker before its first send, so the worker and
    /// Claude Code start up while the user is still typing. Best effort and silent: nothing
    /// happens while quitting, for an archived or side chat, a chat with a turn in progress or a
    /// worker already, or when [`Limits::max_idle_workers`] idle workers already run (a
    /// speculative start never pushes another chat's worker out). A picture chat never has a
    /// worker, so typing in one starts nothing.
    pub fn prewarm(&self, chat_id: &str) {
        use rusqlite::OptionalExtension;
        if self.sh.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let eligible = self
            .sh
            .db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT archived = 0 AND side_source_id IS NULL
                            AND status NOT IN ('starting', 'running', 'stopping')
                            AND COALESCE(provider, '') <> ?2
                     FROM chats WHERE id = ?1",
                    rusqlite::params![chat_id, crate::local::PICTURE_PROVIDER],
                    |r| r.get::<_, bool>(0),
                )
                .optional()
            })
            .ok()
            .flatten()
            .unwrap_or(false);
        if !eligible {
            return;
        }
        let idle = {
            let map = self.sh.actors.lock().unwrap();
            if map
                .get(chat_id)
                .is_some_and(|h| h.live.lock().unwrap().has_worker)
            {
                return;
            }
            map.values()
                .filter(|h| {
                    let live = h.live.lock().unwrap();
                    live.has_worker && !live.thread.working()
                })
                .count()
        };
        if idle >= self.sh.cfg.limits.max_idle_workers {
            return;
        }
        let _ = enqueue(&self.actor(chat_id).tx, Cmd::Prewarm);
    }

    /// Warm a local chat's model while the user types (the draft's first keystroke): the chat's
    /// actor decides whether a warm-up fits (local chat, idle, not recently warmed) and runs the
    /// same preparation a send would make, without opening a turn. Best effort and silent.
    pub fn warm(&self, chat_id: &str) {
        use rusqlite::OptionalExtension;
        if self.sh.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let eligible = self
            .sh
            .db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT archived = 0 AND side_source_id IS NULL
                            AND status NOT IN ('starting', 'running', 'stopping')
                     FROM chats WHERE id = ?1",
                    [chat_id],
                    |r| r.get::<_, bool>(0),
                )
                .optional()
            })
            .ok()
            .flatten()
            .unwrap_or(false);
        if !eligible {
            return;
        }
        let _ = enqueue(&self.actor(chat_id).tx, Cmd::Warm);
    }

    /// Install AFK's policy (once). Without it no chat answers or defers anything on its own.
    pub fn set_afk_policy(&self, p: Arc<dyn crate::seams::AfkPolicy>) {
        if self.sh.afk.set(p).is_err() {
            log::warn!("an AFK policy is already installed; keeping the first");
        }
    }

    /// Install the project startup seam (once). Without it no first message carries startup
    /// instructions.
    pub fn set_startup_seam(&self, s: Arc<dyn crate::seams::StartupSeam>) {
        if self.sh.startup.set(s).is_err() {
            log::warn!("a startup seam is already installed; keeping the first");
        }
    }

    /// Install the question gate (once). Without it no card is ever held.
    pub fn set_question_gate(&self, g: Arc<dyn crate::seams::QuestionGate>) {
        if self.sh.gate.set(g).is_err() {
            log::warn!("a question gate is already installed; keeping the first");
        }
    }

    /// Answer for a card the gate is holding ([`crate::seams::GateOffer::Hold`]). The command
    /// goes to the card's only owner, the chat's actor, so a verdict that arrives after the user
    /// answered (or after the card went away some other way) finds nothing and answers false —
    /// the caller records "the user answered first". True when the verdict was applied.
    pub fn gate_verdict(
        &self,
        chat_id: &str,
        interaction_id: &str,
        outcome: crate::seams::GateOutcome,
    ) -> bool {
        if self.sh.shutting_down.load(Ordering::SeqCst) {
            return false;
        }
        let tx = match self.sh.actors.lock().unwrap().get(chat_id) {
            Some(h) if !h.tx.is_closed() => h.tx.clone(),
            // No live chat: no card to answer.
            _ => return false,
        };
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let cmd = Cmd::GateVerdict {
            interaction_id: interaction_id.to_owned(),
            outcome: Box::new(outcome),
            reply: reply_tx,
        };
        if !enqueue_blocking(&tx, cmd) {
            return false;
        }
        // The actor answers from its own loop, which never waits on the caller.
        reply_rx.recv().unwrap_or(false)
    }

    /// Install the clock that says when a chat stopped by the plan's allowance may go on. Once;
    /// a second call is ignored.
    pub fn set_limit_clock(&self, clock: Arc<dyn crate::seams::LimitClock>) {
        let _ = self.sh.limit_clock.set(clock);
    }

    /// Install what names the next model for a chat whose own keeps failing. Once; a second call
    /// is ignored.
    pub fn set_next_model(&self, next: Arc<dyn crate::seams::NextModel>) {
        let _ = self.sh.next_model.set(next);
    }

    /// Have the retry watch look at the stopped chats now rather than at its next turn: something
    /// it waited for has changed (a plan window opened).
    pub fn look_at_failures_now(&self) {
        self.sh.outage_poke.notify_one();
    }

    /// Whether the chat is set to run to completion; without a stop judge, no.
    pub fn runs_to_completion(&self, chat_id: &str) -> bool {
        self.sh
            .stop_judge
            .get()
            .is_some_and(|j| j.runs_to_completion(chat_id))
    }

    /// Install the stop judge (once). Without it no turn end is ever held.
    pub fn set_stop_judge(&self, j: Arc<dyn crate::seams::StopJudge>) {
        if self.sh.stop_judge.set(j).is_err() {
            log::warn!("a stop judge is already installed; keeping the first");
        }
    }

    /// Answer for a turn end the judge is holding ([`crate::seams::StopOffer::Hold`]). The
    /// command goes to the chat's actor, which owns the hold: a verdict that arrives after the
    /// hold ended (a message was sent, the deadline passed, the chat was archived) or for an
    /// earlier turn finds nothing and answers false, and the caller then sends nothing. True when
    /// the verdict was applied. Blocks the calling thread until the actor answers, so call it from
    /// a plain or blocking thread, never from an actor.
    pub fn stop_verdict(
        &self,
        chat_id: &str,
        run_id: &str,
        outcome: crate::seams::StopOutcome,
    ) -> bool {
        if self.sh.shutting_down.load(Ordering::SeqCst) {
            return false;
        }
        let tx = match self.sh.actors.lock().unwrap().get(chat_id) {
            Some(h) if !h.tx.is_closed() => h.tx.clone(),
            _ => return false,
        };
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let cmd = Cmd::StopVerdict {
            run_id: run_id.to_owned(),
            outcome,
            reply: reply_tx,
        };
        if !enqueue_blocking(&tx, cmd) {
            return false;
        }
        reply_rx.recv().unwrap_or(false)
    }

    /// Ask every live chat to run its waiting interactions past the AFK policy again (AFK just
    /// turned on).
    pub fn afk_sweep(&self) {
        let handles: Vec<ActorHandle> = self.sh.actors.lock().unwrap().values().cloned().collect();
        for h in handles {
            if !h.live.lock().unwrap().thread.interactions.is_empty() {
                let _ = enqueue(&h.tx, Cmd::AfkSweep);
            }
        }
    }

    /// The chats whose agent is working now (starting, running or stopping).
    pub fn busy_chats(&self) -> Vec<String> {
        self.sh
            .actors
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, h)| h.live.lock().unwrap().thread.status.is_busy())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Add a line to the chat's transcript (a context row), from another crate.
    pub fn add_context_row(&self, chat_id: &str, kind: crate::types::ContextKind, text: &str) {
        self.send_context_row(chat_id, kind, text, None, None);
    }

    /// A Telegram row carrying the message that went to the person's phone
    /// ([`crate::types::TelegramSent`]), so their Telegram chat shows it as the message it was:
    /// a bubble, the sending chat's title a link, the whole text as Telegram wrote it, and the
    /// file as an attachment.
    pub fn add_telegram_row(&self, chat_id: &str, text: &str, sent: crate::types::TelegramSent) {
        self.send_context_row(
            chat_id,
            crate::types::ContextKind::Telegram,
            text,
            None,
            Some(Box::new(sent)),
        );
    }

    /// The roll-over notice a chat gets when Helm rolls it over by itself: one sentence on screen,
    /// with the numbers its hover detail reads carried in the row ([`crate::types::RollInfo`]).
    pub fn add_rollover_row(&self, chat_id: &str, text: &str, roll: crate::types::RollInfo) {
        self.send_context_row(
            chat_id,
            crate::types::ContextKind::Rollover,
            text,
            Some(roll),
            None,
        );
    }

    fn send_context_row(
        &self,
        chat_id: &str,
        kind: crate::types::ContextKind,
        text: &str,
        roll: Option<crate::types::RollInfo>,
        telegram: Option<Box<crate::types::TelegramSent>>,
    ) {
        let cmd = Cmd::ContextRow {
            kind,
            text: text.to_owned(),
            roll,
            telegram,
        };
        if let Err(e) = self.command(chat_id, cmd) {
            log::warn!(
                "transcript line for chat {chat_id} not written: {}",
                e.message
            );
        }
    }

    /// Retire the chat's worker if it has an actor (archive, delete). Never starts an actor.
    pub fn has_worker(&self, chat_id: &str) -> bool {
        let map = self.sh.actors.lock().unwrap();
        map.get(chat_id)
            .is_some_and(|h| h.live.lock().unwrap().has_worker)
    }

    /// Tell the window about each of `ids` that is not archived, as it stands now.
    pub fn announce_open(&self, ids: &[&str]) {
        for id in ids {
            let rev = self.sh.clock.next();
            match self
                .sh
                .db
                .snapshot(|tx| crate::store::get_chat(tx, id, rev))
            {
                Ok(Some(chat)) if !chat.archived => self.sh.events.emit(
                    ChatEvent::Chat {
                        chat: Box::new(chat),
                    }
                    .to_app_event(),
                ),
                Ok(_) => {}
                Err(e) => log::warn!("chat {id}: not announced: {e}"),
            }
        }
    }

    /// Where workers' chats follow their project's folder (once).
    pub fn set_follow(&self, f: crate::follow::Follow) {
        if self.sh.follow.set(f).is_err() {
            log::warn!("chats already follow their projects; keeping the first");
        }
    }

    pub fn retire(&self, chat_id: &str) {
        let h = self.sh.actors.lock().unwrap().get(chat_id).cloned();
        if let Some(h) = h {
            let _ = enqueue(&h.tx, Cmd::Retire);
        }
    }

    /// The chat was just archived (its row is already marked): stop its turn behind the scenes
    /// and close its worker, killing it if the stop is slow. Never starts an actor.
    pub fn archived(&self, chat_id: &str) {
        let h = self.sh.actors.lock().unwrap().get(chat_id).cloned();
        if let Some(h) = h {
            enqueue_or_retry(
                &self.sh.handle,
                h.tx,
                Cmd::Archived,
                self.sh.cfg.limits.send_soon,
            );
        }
    }

    /// The chat was restored: a worker still winding down from the archive stays available.
    pub fn restored(&self, chat_id: &str) {
        let h = self.sh.actors.lock().unwrap().get(chat_id).cloned();
        if let Some(h) = h {
            let _ = enqueue(&h.tx, Cmd::Restored);
        }
    }

    /// Recompute the attention summary and emit it if it changed.
    pub fn publish_attention(&self) {
        crate::attention::publish(&self.sh);
    }

    /// The current attention summary (`attention_get`).
    pub fn attention(&self) -> rusqlite::Result<AttentionSummary> {
        crate::attention::current(&self.sh)
    }

    /// The live thread state, if the chat has an actor.
    pub fn live_thread(&self, chat_id: &str) -> Option<ThreadState> {
        let map = self.sh.actors.lock().unwrap();
        map.get(chat_id)
            .map(|h| h.live.lock().unwrap().thread.clone())
    }

    /// Whether a chat's live worker holds work an archive would kill: a background job or a
    /// running subagent it started (closing the worker closes everything it launched). Only the
    /// live actors know this — no database query sees it — so any channel about to close or
    /// chain away such a chat must ask. A chat with no live actor holds none.
    pub fn holds_live_work(&self, chat_id: &str) -> bool {
        self.sh
            .actors
            .lock()
            .unwrap()
            .get(chat_id)
            .is_some_and(|h| h.live.lock().unwrap().thread.holds_work())
    }

    /// Whether this chat has a turn open that is really under way: busy, and not just waiting at
    /// its start in the queue.
    pub(crate) fn turn_under_way(&self, chat_id: &str) -> bool {
        let map = self.sh.actors.lock().unwrap();
        map.get(chat_id).is_some_and(|h| {
            let l = h.live.lock().unwrap();
            l.thread.status.is_busy() && l.held_at_start.is_none()
        })
    }

    /// Tell a waiting chat's actor, at once, that the queue pushed it to the front (or took it
    /// back): the other chats' gates read this copy, and waiting for the actor's own next look
    /// at the queue would let an older send slip in ahead of it.
    pub(crate) fn set_hold_top(&self, chat_id: &str, top: bool) {
        let map = self.sh.actors.lock().unwrap();
        if let Some(h) = map.get(chat_id) {
            h.live.lock().unwrap().hold_top = top;
        }
    }

    /// Ask the actor something and wait for the answer (from a blocking op or async code).
    pub(crate) async fn ask<T>(
        &self,
        chat_id: &str,
        make: impl FnOnce(oneshot::Sender<T>) -> Cmd,
        timeout: Duration,
    ) -> Result<T, ApiError> {
        let (tx, rx) = oneshot::channel();
        self.command(chat_id, make(tx))?;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => Err(ApiError::internal("the chat stopped before answering")),
            Err(_) => Err(ApiError::new("timeout", "The chat did not answer in time.")),
        }
    }

    /// Retire least-recently-used idle workers beyond the cap. A worker whose
    /// background agents or background jobs are still running is not idle: retiring it would end
    /// them, so a job counts like a sub-agent here. (This reads the live state under the same
    /// locks the filter already holds; it cannot go through [`Self::holds_live_work`], which takes
    /// the actors lock itself.)
    pub(crate) fn retire_idle_over_cap(&self) {
        let cap = self.sh.cfg.limits.max_idle_workers;
        let mut idle: Vec<(Instant, ActorHandle)> = {
            let map = self.sh.actors.lock().unwrap();
            map.values()
                .filter_map(|h| {
                    let live = h.live.lock().unwrap();
                    (live.has_worker && !live.thread.status.is_busy() && !live.thread.holds_work())
                        .then(|| (live.last_used, h.clone()))
                })
                .collect()
        };
        if idle.len() <= cap {
            return;
        }
        idle.sort_by_key(|(t, _)| *t);
        let excess = idle.len() - cap;
        for (_, h) in idle.into_iter().take(excess) {
            let _ = enqueue(&h.tx, Cmd::Retire);
        }
    }

    /// Startup: send each chat owed a restart continuation its one prompt, then hand over any
    /// message an older version left waiting (nothing waits in Helm for a turn to end any more):
    /// in a chat that just got a continuation they are read at its first tool boundary, elsewhere
    /// the first starts a turn and the rest are read as it works. Nothing is held.
    ///
    /// After an update the prompt names the versions, and the chat that asked for the update is
    /// told too, even when it had no continuation of its own: its turn ended with the app, so this
    /// note is how it learns whether the update took. The update's record is taken once.
    pub fn start_continuations(&self) {
        crate::windup::finish(self);
        // A picture chat left working is settled first, with a plain line; it gets no
        // continuation.
        crate::pictures::settle_after_restart(self);
        use rusqlite::OptionalExtension;
        let update = helm_core::trail::take_update_resume(
            &self.sh.cfg.profile_dir.join("diagnostics"),
            helm_core::now_ms(),
        );
        let mut ids: Vec<String> = self
            .sh
            .db
            .snapshot(|tx| {
                let mut st = tx.prepare(
                    "SELECT r.chat_id FROM restart_continuations r JOIN chats c ON c.id = r.chat_id
                     WHERE c.archived = 0 AND COALESCE(c.provider, '') <> 'image'
                     ORDER BY r.created_at",
                )?;
                let rows = st.query_map([], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<Vec<String>>>()
            })
            .unwrap_or_default();
        let caller = update
            .as_ref()
            .and_then(|u| u.caller_chat_id.clone())
            .filter(|id| {
                self.sh
                    .db
                    .snapshot(|tx| {
                        tx.query_row("SELECT archived = 0 FROM chats WHERE id = ?1", [id], |r| {
                            r.get::<_, bool>(0)
                        })
                        .optional()
                    })
                    .ok()
                    .flatten()
                    .unwrap_or(false)
            });
        if let Some(c) = &caller {
            if !ids.contains(c) {
                ids.push(c.clone());
            }
        }
        let now_v = env!("CARGO_PKG_VERSION");
        // What the last run left unsent is read before any continuation is written: a
        // continuation is saved and handed over in one step, and must not be sent a second time
        // as if a shutdown had left it behind.
        let left = self.left_unsent(&ids);
        // A chat whose turn never got going needs no note: its messages go again, and that is
        // the whole of it.
        ids.retain(|id| {
            let resends = left.iter().any(|(chat, _, _)| chat == id);
            let cut = self
                .sh
                .db
                .snapshot(|tx| crate::recovery::last_turn_was_cut(tx, id));
            !resends || caller.as_deref() == Some(id) || cut.unwrap_or(true)
        });
        let mut continued: Vec<String> = Vec::new();
        for chat_id in &ids {
            let (sent, what) = match &update {
                Some(u) if caller.as_deref() == Some(chat_id.as_str()) => (
                    crate::submit::continuation_with(
                        self,
                        chat_id,
                        &crate::submit::update_caller_text(&u.from, &u.to, now_v),
                        &crate::submit::update_context_text(&u.from, now_v, true),
                        "update",
                        false,
                    ),
                    "update note",
                ),
                Some(u) if u.from != now_v => (
                    crate::submit::continuation_with(
                        self,
                        chat_id,
                        &crate::submit::update_continuation_text(&u.from, now_v),
                        &crate::submit::update_context_text(&u.from, now_v, false),
                        "update",
                        true,
                    ),
                    "update note",
                ),
                _ => (
                    crate::submit::continuation(self, chat_id),
                    "restart continuation",
                ),
            };
            match sent {
                Ok(()) => {
                    log::info!("chat {chat_id}: {what} sent");
                    continued.push(chat_id.clone());
                }
                Err(e) => log::error!("chat {chat_id}: {what} not sent: {e}"),
            }
        }
        self.deliver_left_unsent(left, &continued);
    }

    /// Every message a shutdown left unsent, oldest first, one chat's messages together, with
    /// whether that chat needs the graphics card (a local text model or pictures). Rows still in
    /// the retired `queued` state (left by an older version) count too. A chat that had failed and
    /// waits for its next try keeps its messages for that ([`crate::recovery`]), unless it is among
    /// the `continued`.
    fn left_unsent(&self, continued: &[String]) -> Vec<(String, String, bool)> {
        self.sh
            .db
            .snapshot(|tx| {
                let mut st = tx.prepare(&format!(
                    "SELECT s.chat_id, s.id, {},
                                EXISTS(SELECT 1 FROM chat_failures f
                                       WHERE f.chat_id = c.id AND f.state = 'retrying')
                         FROM submissions s
                         JOIN chats c ON c.id = s.chat_id
                         WHERE s.state IN ('saved', 'queued') AND c.archived = 0
                         ORDER BY s.chat_id, s.created_at, s.rowid",
                    crate::local::uses_card_sql("c.provider")
                ))?;
                let rows = st.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, bool>(2)?,
                        r.get::<_, bool>(3)?,
                    ))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|(chat, _, _, retrying)| !retrying || continued.contains(chat))
            .map(|(chat, sid, local, _)| (chat, sid, local))
            .collect()
    }

    /// At start, hand over everything a shutdown left unsent ([`Self::left_unsent`]), in order:
    /// the first of a chat's messages opens its turn, the rest are steered in. `continued` are
    /// chats whose continuation prompt is already on its way and opens the turn instead. What a
    /// GPU hold still owes (a saved message of a local-server chat while the hold runs) stays
    /// where it is; it goes over when the hold ends, as before the restart.
    fn deliver_left_unsent(&self, rows: Vec<(String, String, bool)>, continued: &[String]) {
        let held = crate::submit::gpu_hold_on(self);
        let kept = rows.iter().filter(|(_, _, local)| held && *local).count();
        if kept > 0 {
            log::info!("chats: {kept} unsent message(s) wait for the graphics card");
        }
        let rows: Vec<(String, String)> = rows
            .into_iter()
            .filter(|(_, _, local)| !(held && *local))
            .map(|(chat, sid, _)| (chat, sid))
            .collect();
        let sends = self.sh.db.write(|tx| {
            let mut seen: Vec<&str> = Vec::new();
            for (chat, sid) in &rows {
                let first = !seen.contains(&chat.as_str());
                if first {
                    seen.push(chat);
                }
                let mode = if first && !continued.contains(chat) {
                    "prompt"
                } else {
                    "steer"
                };
                tx.execute(
                    "UPDATE submissions SET state = 'saved', mode = ?1
                     WHERE id = ?2 AND state IN ('saved', 'queued')",
                    rusqlite::params![mode, sid],
                )?;
            }
            Ok::<_, rusqlite::Error>(rows)
        });
        let Ok(sends) = sends else { return };
        for (chat, sid) in sends {
            // A picture chat's lane takes its saved messages itself; no worker runs it.
            let picture = self
                .sh
                .db
                .snapshot(|t| crate::pictures::is_picture_chat(t, &chat))
                .unwrap_or(false);
            if picture {
                crate::pictures::dispatch(self, &chat);
            } else if let Err(e) = self.command(&chat, Cmd::Dispatch(sid)) {
                log::error!("chat {chat}: an unsent message was not delivered: {e}");
            }
        }
    }

    /// Chats with a turn in progress or background agents still running, for the quit
    /// confirmation.
    pub fn running_titles(&self) -> Vec<String> {
        let agents: Vec<String> = self
            .sh
            .actors
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, h)| h.live.lock().unwrap().thread.subagents_running > 0)
            .map(|(id, _)| id.clone())
            .collect();
        self.sh
            .db
            .snapshot(|tx| {
                let mut st = tx.prepare(
                    "SELECT c.id, c.title, COALESCE(p.path, '') FROM chats c JOIN projects p ON p.id = c.project_id
                     ORDER BY c.updated_at DESC",
                )?;
                let rows = st.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        format!("{} ({})", r.get::<_, String>(1)?, r.get::<_, String>(2)?),
                    ))
                })?;
                let busy: std::collections::HashSet<String> = {
                    let mut st = tx.prepare(
                        "SELECT id FROM chats WHERE status IN ('starting', 'running', 'stopping')",
                    )?;
                    let ids = st.query_map([], |r| r.get::<_, String>(0))?;
                    ids.collect::<rusqlite::Result<_>>()?
                };
                let mut out = Vec::new();
                for row in rows {
                    let (id, title) = row?;
                    if busy.contains(&id) || agents.contains(&id) {
                        out.push(title);
                    }
                }
                Ok::<_, rusqlite::Error>(out)
            })
            .unwrap_or_default()
    }

    /// Quit: record continuations for busy chats the user did not stop, send
    /// every worker `shutdown`, and wait for them to exit. The caller bounds the wait (8 s); the
    /// Job Objects end anything left when the process exits.
    pub async fn drain(&self) {
        self.sh.shutting_down.store(true, Ordering::SeqCst);
        self.sh.spawner.close_helpers();
        let now = helm_core::now_ms();
        let _ = self.sh.db.write(|tx| {
            let ids: Vec<String> = {
                let mut st = tx.prepare(crate::schema::OWED_CONTINUATIONS)?;
                let rows = st.query_map([], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for id in ids {
                crate::schema::record_continuation(tx, &id, now)?;
            }
            Ok::<_, rusqlite::Error>(())
        });
        let handles: Vec<ActorHandle> = self.sh.actors.lock().unwrap().values().cloned().collect();
        let mut waits = Vec::new();
        for h in handles {
            let (tx, rx) = oneshot::channel();
            if h.tx.send(Cmd::Shutdown { reply: tx }).await.is_ok() {
                waits.push(rx);
            }
        }
        for w in waits {
            let _ = w.await;
        }
    }

    /// The quit was called off after [`ChatRuntime::drain`]: take work again, and send the
    /// chats it stopped on their way as a start would.
    pub fn resume(&self) {
        self.sh.shutting_down.store(false, Ordering::SeqCst);
        self.sh.spawner.open_helpers();
        self.start_continuations();
    }

    /// Terminate every worker now (after the drain timed out).
    pub fn terminate_all(&self) {
        let handles: Vec<ActorHandle> = self.sh.actors.lock().unwrap().values().cloned().collect();
        for h in handles {
            let _ = enqueue(&h.tx, Cmd::Terminate);
        }
    }
}

/// How a command uses the actor's 64-slot channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lane {
    /// May take the last slot, which every other lane leaves free; never waits.
    Interrupt,
    /// A saved message handed to the chat: retried while the channel is full.
    Soon,
    /// Everything else: never waits; dropped (best effort) or refused when full.
    Other,
}

pub(crate) fn lane(cmd: &Cmd) -> Lane {
    match cmd {
        Cmd::Stop { .. }
        | Cmd::StopNoResend { .. }
        | Cmd::ToolStop { .. }
        | Cmd::Terminate
        | Cmd::Archived => Lane::Interrupt,
        Cmd::Dispatch(_) | Cmd::HandOver | Cmd::ApplyEdit | Cmd::Unstick { .. } => Lane::Soon,
        _ => Lane::Other,
    }
}

/// Put `cmd` on the channel without waiting, keeping the last slot for interrupts. Hands the
/// command back when it does not fit.
pub(crate) fn enqueue(tx: &mpsc::Sender<Cmd>, cmd: Cmd) -> Result<(), Cmd> {
    let Ok(permit) = tx.try_reserve() else {
        return Err(cmd);
    };
    if lane(&cmd) != Lane::Interrupt && tx.capacity() == 0 {
        // That was the reserved slot: give it back.
        drop(permit);
        return Err(cmd);
    }
    permit.send(cmd);
    Ok(())
}

/// [`enqueue`], and when the channel is full keep retrying in a background task for up to
/// `within`, so a command that must not be lost (the archive's stop) is not dropped.
pub(crate) fn enqueue_or_retry(
    handle: &tokio::runtime::Handle,
    tx: mpsc::Sender<Cmd>,
    cmd: Cmd,
    within: Duration,
) {
    if let Err(cmd) = enqueue(&tx, cmd) {
        handle.spawn(async move {
            if send_soon(&tx, cmd, within).await.is_err() {
                log::warn!("a chat's command channel stayed full; a command was not delivered");
            }
        });
    }
}

/// Retry [`enqueue`] until it fits or `within` has passed (then the command comes back).
pub(crate) async fn send_soon(
    tx: &mpsc::Sender<Cmd>,
    mut cmd: Cmd,
    within: Duration,
) -> Result<(), Cmd> {
    let deadline = Instant::now() + within;
    loop {
        match enqueue(tx, cmd) {
            Ok(()) => return Ok(()),
            Err(c) if tx.is_closed() || Instant::now() >= deadline => return Err(c),
            Err(c) => cmd = c,
        }
        tokio::time::sleep(SEND_SOON_POLL).await;
    }
}

const SEND_SOON_POLL: Duration = Duration::from_millis(25);

/// How long a gate or stop verdict keeps trying a full actor channel before it is given up.
const GATE_VERDICT_RETRY: Duration = Duration::from_secs(2);

/// Hand a command to an actor from a plain thread. A full channel gets a short wait rather than
/// losing a verdict (the card or the held turn end would otherwise sit until its hold ran out).
/// False when the actor is gone or never took it.
fn enqueue_blocking(tx: &mpsc::Sender<Cmd>, mut cmd: Cmd) -> bool {
    let deadline = Instant::now() + GATE_VERDICT_RETRY;
    loop {
        match enqueue(tx, cmd) {
            Ok(()) => return true,
            Err(_) if tx.is_closed() || Instant::now() >= deadline => return false,
            Err(c) => cmd = c,
        }
        std::thread::sleep(SEND_SOON_POLL);
    }
}

pub const DEFAULT_STALL_MINUTES: u32 = 5;

/// The `stallMinutes` setting: 1 to 1440, else the default 5.
pub fn stall_minutes(tx: &rusqlite::Transaction<'_>) -> u32 {
    helm_core::prefs::read(tx, "stallMinutes")
        .and_then(|v| v.as_u64())
        .filter(|n| (1..=1440).contains(n))
        .map(|n| n as u32)
        .unwrap_or(DEFAULT_STALL_MINUTES)
}

/// The quit sequence's view of the runtime.
pub struct RuntimeDrain(pub ChatRuntime);

impl helm_core::lifecycle::WorkerDrain for RuntimeDrain {
    fn running_work(&self) -> Vec<String> {
        self.0.running_titles()
    }
    fn holds_work(&self) -> bool {
        !self.0.running_titles().is_empty()
            || self
                .0
                .sh
                .actors
                .lock()
                .unwrap()
                .values()
                .any(|h| h.live.lock().unwrap().thread.holds_work())
    }
    fn live_workers(&self) -> usize {
        self.0
            .sh
            .actors
            .lock()
            .unwrap()
            .values()
            .filter(|h| h.live.lock().unwrap().has_worker)
            .count()
    }
    fn drain(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let rt = self.0.clone();
            struct Guard(ChatRuntime);
            impl Drop for Guard {
                fn drop(&mut self) {
                    // Runs when the quit sequence's 8 s bound cancels the drain, too.
                    self.0.terminate_all();
                }
            }
            let _g = Guard(rt.clone());
            rt.drain().await;
        })
    }
    fn resume(&self) {
        self.0.resume();
    }
}
