//! The runtime and actor against an in-process fake worker: each test scripts the worker side of
//! the line protocol by hand, so every host rule is checked without timing on a real process.

use crate::clock::Clock;
use crate::runtime::*;
use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_ipc::{Caller, Dispatcher, OpCtx, OpRegistry, RecordingSink, Services};
use helm_workers::WorkerOutput;
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

mod attention;
mod forks;
mod holds;
mod images;
mod leaving;
mod links;
mod local;
mod models;
mod names;
mod queue;
mod restarts;
mod sends;
mod stopping;
mod turns;
mod workers;

struct FakeLink {
    cmds: mpsc::UnboundedSender<Value>,
    out: mpsc::Sender<WorkerOutput>,
    terminated: AtomicBool,
    /// How many processes this worker's group reports (the worker and the CLI make two).
    tree: Arc<AtomicU32>,
    /// A worker that ignores `terminate`, as one that cannot be killed would.
    survives: bool,
}

impl WorkerLink for FakeLink {
    fn tree_size(&self) -> Option<u32> {
        Some(self.tree.load(Ordering::SeqCst))
    }

    fn send(&self, command: &Value) -> bool {
        self.cmds.send(command.clone()).is_ok()
    }
    fn terminate(&self) {
        if self.survives {
            return;
        }
        if !self.terminated.swap(true, Ordering::SeqCst) {
            let _ = self.out.try_send(WorkerOutput::Exited {
                code: Some(1),
                stderr: String::new(),
                by_host: true,
                job_active: Some(0),
                signal: None,
            });
        }
    }
}

pub struct FakeWorker {
    pub req: SpawnRequest,
    cmds: mpsc::UnboundedReceiver<Value>,
    out: mpsc::Sender<WorkerOutput>,
    /// The size of the group this worker reports; a test grows it to play a build starting.
    pub tree: Arc<AtomicU32>,
}

impl FakeWorker {
    /// The next command the host wrote. The wait is wide: under a whole workspace's test load
    /// the actor task can wait many seconds for CPU alone, and a command that follows from a
    /// tick or a database write waits with it. The window sizes to that scheduling, never to
    /// what the test asserts — a test that must prove a command does NOT come uses
    /// [`FakeWorker::no_command_for`], which stays short.
    pub async fn next(&mut self) -> Value {
        tokio::time::timeout(Duration::from_secs(45), self.cmds.recv())
            .await
            .expect("a command in time")
            .expect("worker channel open")
    }

    /// Skip ahead to the next command of `kind`.
    pub async fn expect(&mut self, kind: &str) -> Value {
        loop {
            let c = self.next().await;
            if c["type"] == kind {
                return c;
            }
        }
    }

    /// Skip ahead to the next command of `kind`, waiting up to `d` in all: for a command that
    /// follows from work elsewhere in the runtime, which a loaded machine can be slow to finish.
    pub async fn expect_within(&mut self, kind: &str, d: Duration) -> Value {
        let deadline = tokio::time::Instant::now() + d;
        loop {
            let c = tokio::time::timeout_at(deadline, self.cmds.recv())
                .await
                .unwrap_or_else(|_| panic!("no {kind} command within {d:?}"))
                .expect("worker channel open");
            if c["type"] == kind {
                return c;
            }
        }
    }

    pub async fn no_command_for(&mut self, d: Duration) -> Option<Value> {
        tokio::time::timeout(d, self.cmds.recv())
            .await
            .ok()
            .flatten()
    }

    pub async fn emit(&self, v: Value) {
        let Value::Object(m) = v else { panic!() };
        self.out.send(WorkerOutput::Record(m)).await.unwrap();
    }

    /// Like [`FakeWorker::emit`], for a worker the host may have let go of already.
    pub async fn try_emit(&self, v: Value) {
        let Value::Object(m) = v else { panic!() };
        let _ = self.out.send(WorkerOutput::Record(m)).await;
    }

    pub async fn respond(&self, cmd: &Value, data: Value) {
        self.emit(json!({"type": "response", "id": cmd["id"], "command": cmd["type"], "success": true, "data": data}))
            .await;
    }

    pub async fn exit(&self) {
        let _ = self
            .out
            .send(WorkerOutput::Exited {
                code: Some(0),
                stderr: String::new(),
                by_host: false,
                job_active: None,
                signal: None,
            })
            .await;
    }

    /// The worker's process ended from outside (a kill by name, say): exit code 1, only Node's
    /// start-up warning on stderr, and Claude Code still running in its job.
    pub async fn killed(&self) {
        let _ = self
            .out
            .send(WorkerOutput::Exited {
                code: Some(1),
                stderr: "(node:7) Warning: [MODULE_TYPELESS_PACKAGE_JSON] Warning: main.ts parsed as an ES module\n\
                         (Use `node --trace-warnings ...` to show where the warning was created)\n"
                    .into(),
                by_host: false,
                job_active: Some(1),
                signal: None,
            })
            .await;
    }

    /// Answer `get_state` with every capability on.
    pub async fn ready(&mut self) {
        let c = self.expect("get_state").await;
        self.respond(
            &c,
            json!({"capabilities": {"withdraw": true, "deliverNow": true, "stopTool": true, "compact": true},
                   "models": [{"id": "fake-model", "name": "Fake"}]}),
        )
        .await;
    }
}

pub struct FakeSpawner {
    tx: mpsc::UnboundedSender<FakeWorker>,
    pub fail: Mutex<Option<String>>,
    /// The titles helper's answer, after `title_delay`.
    pub title: Mutex<Result<String, String>>,
    /// Every autocomplete job.
    pub drafts: Mutex<Vec<Value>>,
    /// Answers for tests that walk a chat through several naming runs: consumed front to back,
    /// and once empty the fixed `title` answer takes over.
    pub title_script: Mutex<std::collections::VecDeque<Result<String, String>>>,
    pub title_delay: Mutex<Duration>,
    pub title_jobs: Mutex<Vec<Value>>,
    /// The triage helper's answer.
    pub triage: Mutex<Result<(bool, String), String>>,
    pub triage_jobs: Mutex<Vec<Value>>,
    /// The group size a worker reports when it starts.
    pub tree_at_launch: AtomicU32,
    /// Workers started from now on ignore `terminate`.
    pub survive_terminate: AtomicBool,
    /// Launch contributors a test sets; each launch records what they say about restriction the
    /// way the real spawner does.
    pub contributors: Mutex<helm_workers::contrib::LaunchContributors>,
    pub restricted: RestrictedChats,
    /// The picture prompt helper's answer, and the jobs it was given.
    pub picture_prompt: Mutex<Result<Value, String>>,
    pub picture_prompt_jobs: Mutex<Vec<Value>>,
    /// The lock an update of Claude Code takes, this test's own.
    pub gate: Arc<helm_workers::claude_gate::Gate>,
}

impl Spawner for FakeSpawner {
    fn last_held(&self) -> Option<std::time::Instant> {
        self.gate.last_held()
    }

    fn spawn(&self, req: &SpawnRequest) -> Result<Spawned, String> {
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        let extras = self
            .contributors
            .lock()
            .unwrap()
            .collect(&helm_workers::contrib::LaunchCtx {
                chat_id: &req.chat_id,
                cwd: &req.cwd,
            });
        self.restricted.note_launch(&req.chat_id, &extras);
        let (ctx, crx) = mpsc::unbounded_channel();
        let (otx, orx) = mpsc::channel(256);
        let tree = Arc::new(AtomicU32::new(self.tree_at_launch.load(Ordering::SeqCst)));
        let link = Arc::new(FakeLink {
            cmds: ctx,
            out: otx.clone(),
            terminated: AtomicBool::new(false),
            tree: tree.clone(),
            survives: self.survive_terminate.load(Ordering::SeqCst),
        });
        // A test that has already finished no longer listens; that is not this test's failure.
        let _ = self.tx.send(FakeWorker {
            req: req.clone(),
            cmds: crx,
            out: otx,
            tree,
        });
        Ok((link, orx))
    }

    fn run_title(&self, job: &Value) -> Result<String, String> {
        self.title_jobs.lock().unwrap().push(job.clone());
        std::thread::sleep(*self.title_delay.lock().unwrap());
        if let Some(next) = self.title_script.lock().unwrap().pop_front() {
            return next;
        }
        self.title.lock().unwrap().clone()
    }

    /// The configured answer, one option per line.
    fn run_title_suggestions(&self, job: &Value) -> Result<Vec<String>, String> {
        self.run_title(job)
            .map(|t| t.lines().map(str::to_owned).collect())
    }

    fn run_autocomplete(&self, job: &Value) -> Result<String, String> {
        self.drafts.lock().unwrap().push(job.clone());
        Ok(" login".into())
    }

    /// Answers with the job it was given.
    fn run_gatekeeper(&self, job: &Value) -> Result<Value, String> {
        Ok(job.clone())
    }

    fn run_triage(&self, job: &Value) -> Result<(bool, String), String> {
        self.triage_jobs.lock().unwrap().push(job.clone());
        self.triage.lock().unwrap().clone()
    }

    fn run_picture_prompt(&self, job: &Value, _cancel: &AtomicBool) -> Result<Value, String> {
        self.picture_prompt_jobs.lock().unwrap().push(job.clone());
        self.picture_prompt.lock().unwrap().clone()
    }

    fn restricted(&self, chat_id: &str) -> Option<Vec<String>> {
        self.restricted.get(chat_id)
    }
}

pub struct H {
    pub _dir: tempfile::TempDir,
    pub api: Arc<Dispatcher>,
    pub rt: ChatRuntime,
    pub sink: Arc<RecordingSink>,
    pub db: Arc<Database>,
    pub profile: Profile,
    pub workers: mpsc::UnboundedReceiver<FakeWorker>,
    pub work: std::path::PathBuf,
    pub spawner: Arc<FakeSpawner>,
}

pub fn limits() -> Limits {
    Limits {
        // Generous: a test that needs a deadline to expire sets its own (see
        // ACK_TIMEOUT_TEST, and the gate table's `deadline_ms` rows). These are wall-clock
        // deadlines inside the actor, and on a saturated machine (a full lib suite next to
        // other heavy jobs) the scripted worker can be seconds old before its actor task is
        // even scheduled; a window shorter than that scheduling does not test the deadline,
        // it tests the CPU. They stay short enough that a test which deliberately waits for
        // one still finishes in seconds.
        ack: Duration::from_secs(30),
        stop: Duration::from_secs(1),
        archive_stop: Duration::from_secs(2),
        model_ack: Duration::from_secs(2),
        flush: Duration::from_millis(20),
        stream_db: Duration::ZERO,
        title_wait: Duration::ZERO,
        wait_retry: Duration::from_millis(50),
        max_active: 100,
        max_idle_workers: 20,
        // A `stallMinutes` minute is 100 ms here; the harness parks the window itself
        // (see `harness_with_services`), and the tests that study stalling set their own.
        tick: Duration::from_secs(5),
        stall_unit: Duration::from_millis(100),
        send_soon: Duration::from_secs(5),
        // Long enough that a test handing a verdict by hand always beats the hold ending;
        // the row that wants the hold to end shortens it.
        gate_deadline: Duration::from_secs(10),
        // As the gate's: a verdict handed by hand always beats the hold ending.
        stop_deadline: Duration::from_secs(10),
        // Tests start workers by the dozen and never wait on one another's spread.
        start_stagger: Duration::ZERO,
        // Like the others: wider than the longest wait a test makes (`until`), so a worker
        // starved on a busy machine is not ended; a test of the start deadline shortens it.
        start_ready: Duration::from_secs(600),
    }
}

pub fn harness_with(limits: Limits) -> H {
    harness_with_services(limits, |_| {})
}

/// A harness with more services (a project gate, say) registered before the ops are built.
pub fn harness_with_services(limits: Limits, extra: impl FnOnce(&mut Services)) -> H {
    let dir = tempfile::tempdir().unwrap();
    let profile = Profile::open(&dir.path().join("prof")).unwrap();
    let db =
        Arc::new(Database::open(&profile.db_path(), &crate::schema::tests::registry()).unwrap());
    // The maintenance tick flags a running chat as stalled after `stallMinutes` units of quiet,
    // and a unit here is 100 ms — the real default of five minutes would be half a second, which
    // a loaded machine crosses just scheduling the turn's own first output. Park the window above
    // every test's span so only a test that studies the stall flag arms it (each sets its own
    // `stallMinutes` in the db, as the stall tests do).
    db.write(|tx| helm_core::prefs::set_generic(tx, "stallMinutes", &json!(1440)))
        .unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let clock = Arc::new(Clock::new(0));
    let sink = Arc::new(RecordingSink::default());
    let (tx, workers) = mpsc::unbounded_channel();
    let spawner = Arc::new(FakeSpawner {
        tx,
        fail: Mutex::new(None),
        title: Mutex::new(Err("no titles in this test".into())),
        drafts: Mutex::default(),
        title_script: Mutex::new(std::collections::VecDeque::new()),
        title_delay: Mutex::new(Duration::ZERO),
        title_jobs: Mutex::new(Vec::new()),
        triage: Mutex::new(Err("no triage in this test".into())),
        triage_jobs: Mutex::new(Vec::new()),
        tree_at_launch: AtomicU32::new(2),
        survive_terminate: AtomicBool::new(false),
        contributors: Mutex::new(helm_workers::contrib::LaunchContributors::new()),
        restricted: RestrictedChats::default(),
        picture_prompt: Mutex::new(Err("no picture prompt helper in this test".into())),
        picture_prompt_jobs: Mutex::new(Vec::new()),
        gate: Arc::default(),
    });
    let rt = ChatRuntime::new(
        db.clone(),
        clock.clone(),
        sink.clone(),
        spawner.clone(),
        RuntimeConfig {
            profile_dir: profile.path(""),
            limits,
        },
        tokio::runtime::Handle::current(),
    );
    let mut s = Services::new();
    s.insert(Arc::new(profile.clone()));
    s.insert(db.clone());
    s.insert(clock);
    s.insert(Arc::new(rt.clone()));
    s.insert(Arc::new(helm_ipc::ScrubArgs(Arc::new(crate::links::Scrub))));
    extra(&mut s);
    let mut ops = OpRegistry::new();
    crate::register_ops(&mut ops);
    let api = Arc::new(Dispatcher::new(
        ops,
        OpCtx {
            services: Arc::new(s),
            events: sink.clone(),
        },
        false,
    ));
    H {
        _dir: dir,
        api,
        rt,
        sink,
        db,
        profile,
        workers,
        work,
        spawner,
    }
}

/// Let `d` pass on the test's clock. A paused clock moves on by itself whenever nothing is left to
/// do, but stands still while a blocking job runs, which may be waiting for the test itself: it is
/// then moved by hand, at about its real pace.
pub async fn let_pass(d: Duration) {
    static TICK: std::sync::LazyLock<Arc<tokio::sync::Notify>> = std::sync::LazyLock::new(|| {
        let tick = Arc::new(tokio::sync::Notify::new());
        let t = tick.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(5));
            t.notify_waiters();
        });
        tick
    });
    let passed = tokio::time::sleep(d);
    tokio::pin!(passed);
    let blocked = async {
        for _ in 0..3 {
            TICK.notified().await;
        }
    };
    tokio::select! {
        biased;
        () = &mut passed => return,
        () = blocked => {}
    }
    let before = tokio::time::Instant::now();
    std::thread::sleep(Duration::from_millis(1));
    if tokio::time::Instant::now() == before {
        tokio::time::advance(d).await;
    } else {
        // Not a paused clock: it gets there without help.
        passed.await;
    }
}

/// The wait after a test's `n`-th look at something, 10 ms on its clock. That clock does not know
/// of work on a plain thread, so past the first looks each one also takes a real moment.
pub async fn poll_wait(n: usize) {
    let_pass(Duration::from_millis(10)).await;
    if n > 20 {
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The ack limit for the test that waits for it to expire.
const ACK_TIMEOUT_TEST: Duration = Duration::from_millis(400);

pub fn harness() -> H {
    harness_with(limits())
}

fn main() -> Caller {
    Caller {
        window_label: "main".into(),
        url: "http://tauri.localhost/".into(),
    }
}

impl H {
    /// Call an op as the window does. No two calls share a moment: what is ordered by time then
    /// comes in the order the test made it.
    pub async fn call(&self, op: &str, args: Value) -> Result<Value, helm_ipc::ApiError> {
        let_pass(Duration::from_millis(1)).await;
        self.api.call(&main(), op, args).await
    }

    pub async fn create(&self) -> String {
        let c = self
            .call("chat_create", json!({"cwd": self.work.to_string_lossy()}))
            .await
            .unwrap();
        c["id"].as_str().unwrap().to_owned()
    }

    pub async fn send(&self, chat: &str, text: &str, action: &str) -> (String, Value) {
        let sid = uuid::Uuid::new_v4().to_string();
        let r = self
            .call(
                "chat_send",
                json!({"chatId": chat, "submissionId": sid, "text": text, "action": action, "draftRevision": 0}),
            )
            .await
            .unwrap();
        (sid, r)
    }

    /// A message from another chat: unlike a typed one, it waits its turn on a local server.
    pub fn send_from_agent(&self, chat: &str, text: &str) -> String {
        let sid = uuid::Uuid::new_v4().to_string();
        crate::submit::host_send(
            &self.rt,
            crate::submit::HostSend {
                chat_id: chat,
                submission_id: &sid,
                text,
                origin: crate::types::SubmissionOrigin::OtherChat,
                page: None,
                kind: None,
                wait: None,
            },
        )
        .unwrap();
        sid
    }

    /// The next worker a chat starts, waited for as [`H::until`] waits. A test that expects no
    /// worker checks for that itself.
    #[track_caller]
    pub fn worker(&mut self) -> impl std::future::Future<Output = FakeWorker> + '_ {
        let at = std::panic::Location::caller();
        async move {
            for n in 0..6_000 {
                if let Ok(w) = self.workers.try_recv() {
                    return w;
                }
                poll_wait(n).await;
            }
            panic!(
                "no worker started, waited for at {at}; the chats: {:#?}",
                self.col("SELECT status || ' ' || COALESCE(provider, '') || ' ' || COALESCE(model, '') || ' ' || COALESCE(error, '') || ' ' || COALESCE((SELECT group_concat(state || ' ' || mode || ' ' || substr(text, 1, 30), ', ') FROM submissions s WHERE s.chat_id = chats.id), '') FROM chats")
            );
        }
    }

    pub fn col(&self, sql: &str) -> Vec<String> {
        self.db
            .snapshot(|tx| {
                let mut st = tx.prepare(sql)?;
                let rows = st.query_map([], |r| {
                    Ok(match r.get_ref(0)? {
                        rusqlite::types::ValueRef::Null => "NULL".to_owned(),
                        rusqlite::types::ValueRef::Integer(i) => i.to_string(),
                        rusqlite::types::ValueRef::Real(f) => f.to_string(),
                        rusqlite::types::ValueRef::Text(t) | rusqlite::types::ValueRef::Blob(t) => {
                            String::from_utf8_lossy(t).into_owned()
                        }
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap()
    }

    pub fn state(&self, sid: &str) -> String {
        self.col(&format!("SELECT state FROM submissions WHERE id = '{sid}'"))
            .pop()
            .unwrap_or_default()
    }

    pub fn status(&self, chat: &str) -> String {
        self.col(&format!("SELECT status FROM chats WHERE id = '{chat}'"))
            .pop()
            .unwrap()
    }

    /// Run `f` on a blocking thread: a call that waits for the chat's actor would otherwise hold
    /// the one thread that actor runs on.
    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&ChatRuntime) -> T + Send + 'static,
    ) -> T {
        let rt = self.rt.clone();
        tokio::task::spawn_blocking(move || f(&rt)).await.unwrap()
    }

    pub async fn gate_verdict(&self, chat: &str, id: &str, o: crate::seams::GateOutcome) -> bool {
        let (chat, id) = (chat.to_owned(), id.to_owned());
        self.blocking(move |rt| rt.gate_verdict(&chat, &id, o))
            .await
    }

    pub async fn stop_verdict(&self, chat: &str, run: &str, o: crate::seams::StopOutcome) -> bool {
        let (chat, run) = (chat.to_owned(), run.to_owned());
        self.blocking(move |rt| rt.stop_verdict(&chat, &run, o))
            .await
    }

    /// Poll until `f` holds (the actor runs on its own task). The clock is the test's own, so a
    /// minute of polling costs nothing.
    pub async fn until(&self, what: &str, f: impl Fn(&H) -> bool) {
        for n in 0..6_000 {
            if f(self) {
                return;
            }
            poll_wait(n).await;
        }
        panic!("timed out waiting for: {what}");
    }

    pub fn events(&self, kind: &str) -> Vec<Map<String, Value>> {
        self.sink
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.kind == kind)
            .map(|e| e.fields.clone())
            .collect()
    }
}

/// Play a short assistant reply on the fake worker.
pub async fn reply(h: &H, w: &FakeWorker, mid: &str, text: &str) {
    w.emit(json!({"type": "message_start", "message": {"id": mid, "role": "assistant", "content": []}}))
        .await;
    w.emit(json!({"type": "message_update", "messageId": mid, "index": 0, "delta": {"type": "text_delta", "text": &text[..text.len() / 2]}}))
        .await;
    let partial = text[..text.len() / 2].to_owned();
    h.until("a streaming flush", |h| {
        h.col("SELECT status || ':' || text FROM messages WHERE role = 'assistant'")
            == [format!("streaming:{partial}")]
    })
    .await;
    w.emit(json!({"type": "message_update", "messageId": mid, "index": 0, "delta": {"type": "text_delta", "text": &text[text.len() / 2..]}}))
        .await;
    // Usage as the API spells it, which is what the worker passes on.
    let usage = json!({"input_tokens": 12, "output_tokens": 30, "cache_read_input_tokens": 400, "cache_creation_input_tokens": 50});
    w.emit(json!({"type": "message_end", "message": {"id": mid, "role": "assistant", "content": [{"type": "text", "text": text}], "usage": usage, "status": "complete"}}))
        .await;
}

pub async fn ack(w: &FakeWorker, prompt: &Value) {
    w.respond(
        prompt,
        json!({"submissionId": prompt["submissionId"], "state": "accepted"}),
    )
    .await;
}

pub async fn echo(w: &FakeWorker, sid: &str) {
    w.emit(json!({"type": "message_end", "message": {"id": sid, "role": "user", "content": [], "status": "complete", "submissionId": sid}}))
        .await;
}

async fn running_turn(h: &mut H) -> (String, String, FakeWorker) {
    let chat = h.create().await;
    let (sid, _) = h.send(&chat, "start", "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    h.until("running", |h| h.status(&chat) == "running").await;
    (chat, sid, w)
}

fn send_args(
    chat: &str,
    origin: crate::types::SendOrigin,
    ctx: Value,
) -> crate::types::ChatSendArgs {
    crate::types::ChatSendArgs {
        chat_id: chat.into(),
        submission_id: uuid::Uuid::new_v4().to_string(),
        text: "look".into(),
        action: crate::types::SendAction::Default,
        draft_revision: 0,
        origin: Some(origin),
        attachments: None,
        context: Some(ctx),
        page_title: None,
        page_overview: None,
        english: None,
        kind: None,
    }
}

/// One finished turn with a reply, on the fake worker.
async fn finished_turn(h: &H, w: &mut FakeWorker, chat: &str, prompt: &str, mid: &str, text: &str) {
    h.send(chat, prompt, "default").await;
    let p = w.expect("prompt").await;
    ack(w, &p).await;
    echo(w, p["submissionId"].as_str().unwrap()).await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "message_start", "message": {"id": mid, "role": "assistant", "content": []}}))
        .await;
    w.emit(json!({"type": "message_end", "message": {"id": mid, "role": "assistant", "content": [{"type": "text", "text": text}], "status": "complete"}}))
        .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(chat) == "idle").await;
}

fn texts(h: &H, chat: &str) -> Vec<String> {
    h.col(&format!(
        "SELECT role || ':' || text FROM messages WHERE chat_id = '{chat}' AND active = 1 ORDER BY timestamp, id"
    ))
}

async fn first_turn(h: &mut H, chat: &str) -> FakeWorker {
    h.send(chat, "first", "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    echo(&w, p["submissionId"].as_str().unwrap()).await;
    w.emit(json!({"type": "agent_start"})).await;
    // Direct records (no global streaming poll), so several chats can each run a first turn.
    w.emit(json!({"type": "message_start", "message": {"id": "m1", "role": "assistant", "content": []}}))
        .await;
    w.emit(json!({"type": "message_end", "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "answer one"}], "status": "complete"}}))
        .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(chat) == "idle").await;
    w
}

fn user_row(h: &H, chat: &str, text: &str) -> i64 {
    h.col(&format!(
        "SELECT id FROM messages WHERE chat_id = '{chat}' AND role = 'user' AND text = '{text}'"
    ))[0]
        .parse()
        .unwrap()
}

/// A first turn whose message carries one image: the worker, the image's id and its bytes.
async fn first_turn_with_image(h: &mut H, chat: &str) -> (FakeWorker, String, Vec<u8>) {
    use base64::Engine as _;
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(12u32.to_be_bytes());
    png.extend(7u32.to_be_bytes());
    png.extend([8, 6, 0, 0, 0]);
    let put = h
        .call(
            "attachment_put",
            json!({"chatId": chat, "name": "shot.png", "mime": "image/png",
                   "bytes": base64::engine::general_purpose::STANDARD.encode(&png)}),
        )
        .await
        .unwrap();
    let id = put["attachmentId"].as_str().unwrap().to_owned();
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": uuid::Uuid::new_v4().to_string(), "text": "first",
               "action": "default", "draftRevision": 0, "attachments": [id]}),
    )
    .await
    .unwrap();
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    echo(&w, p["submissionId"].as_str().unwrap()).await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "message_start", "message": {"id": "m1", "role": "assistant", "content": []}}))
        .await;
    w.emit(json!({"type": "message_end", "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "answer one"}], "status": "complete"}}))
        .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(chat) == "idle").await;
    (w, id, png)
}

/// The references on a chat's user row.
async fn user_refs(h: &H, chat: &str) -> Value {
    let page = h
        .call("transcript_page", json!({"chatId": chat}))
        .await
        .unwrap();
    let user = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap_or_else(|| panic!("no user row in {page}"));
    user["details"]["refs"].clone()
}

/// Attach a host seam carrying the harness's own services, so a flow started from inside the
/// runtime (the automatic roll-over trigger) can run its ops.
pub fn attach_ops_host(h: &H) {
    let mut s = Services::new();
    s.insert(Arc::new(h.profile.clone()));
    s.insert(h.db.clone());
    s.insert(Arc::new(Clock::new(0)));
    s.insert(Arc::new(h.rt.clone()));
    h.rt.attach_host(crate::hostcalls::HostSeam {
        ctx: OpCtx {
            services: Arc::new(s),
            events: h.sink.clone(),
        },
        tools: Arc::new(helm_hosttools::HostTools::new(Arc::new(
            helm_hosttools::HostToolRegistry::new(),
        ))),
        lines: Arc::new(helm_hosttools::WorkerLines::new()),
    });
}

/// Sets what the plan-usage meter last read, as it stores it.
fn seed_plan(h: &H, body: Value) {
    let now = helm_core::now_ms();
    h.db.write(move |tx| {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS plan_usage (\
                 id INTEGER PRIMARY KEY CHECK (id = 1), body TEXT NOT NULL, \
                 updated_at INTEGER NOT NULL);",
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO plan_usage(id, body, updated_at) VALUES (1, ?1, ?2)",
            rusqlite::params![body.to_string(), now],
        )?;
        Ok::<_, rusqlite::Error>(())
    })
    .unwrap();
}

/// Sets the Claude plan's five-hour window to `pct` used, resetting `reset_in` ms from now.
/// Answers the time it was set.
fn seed_window(h: &H, pct: f64, reset_in: i64) -> i64 {
    let now = helm_core::now_ms();
    seed_plan(
        h,
        json!({ "fiveHour": { "pct": pct, "at": now, "resetsAt": now + reset_in } }),
    );
    now
}

/// Claude has refused: nothing goes until the 5-hour window begins again in `reset_in`. The figure
/// reads 99%, as it does then.
fn seed_refusal(h: &H, reset_in: i64) -> i64 {
    let now = helm_core::now_ms();
    let until = now + reset_in;
    seed_plan(
        h,
        json!({
            "fiveHour": { "pct": 99.0, "at": now, "resetsAt": until },
            "refusals": [{ "window": "fiveHour", "until": until, "at": now }],
        }),
    );
    now
}

/// One source's answer to `source_pick`: the source, then the model and effort it picks.
type SourcePick = (crate::types::ChatSource, (String, Option<String>));

/// A local model server that records how it was used and can hold a preparation until released.
struct FakeLocal {
    turns: Mutex<Vec<crate::local::LocalTurn>>,
    outcome: Mutex<Result<String, String>>,
    gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// What the one preparation that waited at the gate answers, whatever `outcome` says by then.
    held_outcome: Mutex<Option<Result<String, String>>>,
    finished: Mutex<Vec<(String, String, String)>>,
    refreshed: Mutex<Vec<bool>>,
    queue: Mutex<Option<crate::local::QueueInfo>>,
    /// What `source_pick` answers, by source.
    picks: Mutex<Vec<SourcePick>>,
    /// What `picture_in_progress` answers.
    picture: Mutex<bool>,
    /// The window and ceiling the server reports.
    limits: Mutex<FakeLimits>,
}

/// What a fake local server says about its model's size: the window a worker is launched with
/// (`server` and `window` both read it) and the most a chat may carry into it; and the server
/// whose model has the graphics card for a working chat, if one does.
struct FakeLimits {
    window: Option<u64>,
    ceiling: Option<u64>,
    card: Option<(String, crate::local::CardBusy)>,
    /// What `unloaded` answers.
    unloaded: bool,
    /// What `answers` says of any server.
    answers: Option<bool>,
    /// What `small_job_model` answers.
    small_job: Option<(String, String)>,
    /// Whether chats may start work on a pay-as-you-go model.
    chats_may_pay: bool,
}

impl Default for FakeLimits {
    fn default() -> Self {
        Self {
            window: Some(65_536),
            ceiling: Some(65_536),
            card: None,
            unloaded: false,
            answers: None,
            small_job: None,
            chats_may_pay: false,
        }
    }
}

impl crate::local::LocalModels for FakeLocal {
    fn knows(&self, server_id: &str) -> bool {
        matches!(server_id, "ollama" | "strata" | "openrouter")
    }

    fn chats_may_pay(&self) -> bool {
        self.limits.lock().unwrap().chats_may_pay
    }

    fn server(
        &self,
        server_id: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::local::LocalServer, String> {
        Ok(crate::local::LocalServer {
            base_url: "http://127.0.0.1:9".into(),
            key: "sk-fake-local-key".into(),
            context_tokens: self.limits.lock().unwrap().window,
            max_output_tokens: Some(16_384),
            lean: true,
            vision: None,
            paid: server_id == crate::local::PAID_PROVIDER,
        })
    }

    fn window(&self, _server_id: &str, _model: &str) -> Option<u64> {
        self.limits.lock().unwrap().window
    }

    fn ceiling(&self, _server_id: &str, _model: &str) -> Option<u64> {
        self.limits.lock().unwrap().ceiling
    }

    fn card_busy(&self, chat_id: &str, server_id: &str) -> Option<crate::local::CardBusy> {
        let card = self.limits.lock().unwrap().card.clone()?;
        (card.0 != server_id && card.1.chat_id != chat_id).then_some(card.1)
    }

    fn prepare(
        &self,
        turn: &crate::local::LocalTurn,
        progress: &dyn Fn(&str),
    ) -> Result<String, String> {
        self.turns.lock().unwrap().push(turn.clone());
        if turn.model.starts_with("gone") {
            return Err(format!("{} is not on the server any more.", turn.model));
        }
        progress(&format!("Loading {}…", turn.model));
        let gate = self.gate.lock().unwrap().take();
        if let Some(g) = gate {
            // Until the test lets it go, or ends.
            let _ = g.recv();
            if let Some(held) = self.held_outcome.lock().unwrap().take() {
                return held;
            }
        }
        self.outcome.lock().unwrap().clone()
    }

    fn finished(&self, chat_id: &str, server_id: &str, model: &str) {
        self.finished
            .lock()
            .unwrap()
            .push((chat_id.into(), server_id.into(), model.into()));
    }

    fn queue(&self, _server_id: &str) -> Option<crate::local::QueueInfo> {
        *self.queue.lock().unwrap()
    }

    fn source_pick(
        &self,
        source: crate::types::ChatSource,
        _who: helm_core::plan_limits::Who,
    ) -> Option<(String, Option<String>)> {
        self.picks
            .lock()
            .unwrap()
            .iter()
            .find(|(s, _)| *s == source)
            .map(|(_, pick)| pick.clone())
    }

    fn small_job_model(&self, _may_load: bool) -> Option<(String, String)> {
        self.limits.lock().unwrap().small_job.clone()
    }

    fn answers(&self, _server_id: &str) -> Option<bool> {
        self.limits.lock().unwrap().answers
    }

    fn unloaded(&self) -> bool {
        self.limits.lock().unwrap().unloaded
    }

    fn picture_in_progress(&self) -> bool {
        *self.picture.lock().unwrap()
    }

    fn stand_in(&self, _server_id: &str, model: &str, _ask: bool) -> Option<String> {
        (model == "gone-with-heir").then(|| "local/ollama/qwen3:8b".to_owned())
    }

    /// Models named `gone…` are no longer on their server's list.
    fn missing(&self, _server_id: &str, model: &str) -> bool {
        model.starts_with("gone")
    }

    fn catalogue(&self, refresh: bool) -> Vec<crate::types::LocalModelInfo> {
        self.refreshed.lock().unwrap().push(refresh);
        vec![crate::types::LocalModelInfo {
            id: "local/ollama/qwen3:8b".into(),
            name: "qwen3:8b".into(),
            model: "qwen3:8b".into(),
            server: "Ollama".into(),
            kind: crate::types::LocalServerKind::Ollama,
            context_tokens: Some(65_536),
            comfort_tokens: None,
            step_up: None,
            size_bytes: None,
            loaded: Some(false),
            reachable: true,
            startable: false,
            hidden: false,
            best_for: "Runs on this PC".into(),
        }]
    }
}

/// One whole turn played out to a settled end without the streaming and ordering checks the
/// dedicated tests make: the echo, one reply written whole, the running totals, and the settle
/// naming `session` (which is what the next worker resumes from). Answers with the worker, still
/// up and now idle.
async fn settled_turn(
    h: &mut H,
    chat: &str,
    text: &str,
    mid: &str,
    answer: &str,
    running: Value,
    session: &str,
) -> FakeWorker {
    let (sid, _) = h.send(chat, text, "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], sid.as_str());
    ack(&w, &p).await;
    echo(&w, sid.as_str()).await;
    w.emit(json!({"type": "agent_start"})).await;
    // Claude Code names its session as it starts, before anything is used.
    w.emit(json!({"type": "native_session", "sessionId": session}))
        .await;
    w.emit(json!({"type": "message_start", "message": {"id": mid, "role": "assistant", "content": []}}))
        .await;
    w.emit(json!({"type": "message_update", "messageId": mid, "index": 0, "delta": {"type": "text_delta", "text": answer}}))
        .await;
    w.emit(json!({"type": "message_end", "message": {"id": mid, "role": "assistant", "content": [{"type": "text", "text": answer}], "usage": {"input_tokens": 12, "output_tokens": 30, "cache_read_input_tokens": 400, "cache_creation_input_tokens": 50}, "status": "complete"}}))
        .await;
    w.emit(json!({
        "type": "usage", "inputTokens": 12, "outputTokens": 30,
        "cacheReadTokens": 400, "cacheWriteTokens": 50, "costUsd": 0.05, "running": running
    }))
    .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": session}))
        .await;
    h.until("the turn settled", |h| h.status(chat) == "idle")
        .await;
    // The binding is on disk before anything resumes from it.
    h.until("the session is saved", |h| {
        crate::session_log::ClaudeBinding::load(&h.profile.path("sessions"), chat)
            .is_some_and(|b| b.native_session_id.as_deref() == Some(session))
    })
    .await;
    w
}
