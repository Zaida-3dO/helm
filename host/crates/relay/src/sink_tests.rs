use super::*;
use crate::client::{AlertLevel, SaidAlert};
use helm_core::db::MigrationRegistry;
use helm_ipc::ApiError;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;

const T0: i64 = 1_800_000_000_000; // 2027-01-15

// ------------------------------------------------------------------ the mirror state machine

fn busy(running: &[&str], recent: &[&str]) -> Snap {
    Snap {
        busy: true,
        running: running.iter().map(|s| s.to_string()).collect(),
        recent: recent.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

fn idle(text: Option<&str>) -> Snap {
    Snap {
        final_text: text.map(str::to_owned),
        max_id: 9,
        ..Default::default()
    }
}

/// A step where every answer it offered reached the phone — what the real mirror reports back
/// through [`Mirror::ack`]. Tests that watch an exchange close use it; a test of a failed send
/// calls `ack` itself.
fn step_ok(m: &mut Mirror, s: &Snap, now: i64) -> Vec<Up> {
    let out = m.step(s, now);
    for o in &out {
        if let Up::Final(t) = o {
            m.ack(t, true);
        }
    }
    out
}

#[test]
fn one_status_while_running_debounced_then_the_final_as_a_new_message() {
    let mut m = Mirror::new(0, T0);
    assert_eq!(
        m.step(&busy(&[], &[]), T0),
        vec![Up::Status("Working…".into())]
    );
    // Unchanged: nothing sent.
    assert!(m.step(&busy(&[], &[]), T0 + 5_000).is_empty());
    // Changed, but within the gap of the last update: held back, then sent once due.
    // The lists carry short phrases describing the calls, not bare tool names.
    let b = busy(
        &["Checking the nightly backup"],
        &["Reading winter bills.md"],
    );
    let mut m = Mirror::new(0, T0);
    m.step(&busy(&[], &[]), T0);
    assert!(m.step(&b, T0 + STATUS_GAP_MS - 1).is_empty());
    assert_eq!(
        m.step(&b, T0 + STATUS_GAP_MS),
        vec![Up::Status(
            "Working…\nRunning: Checking the nightly backup\nRecent: Reading winter bills.md"
                .into(),
        )]
    );
    // Idle once: wait for the last row to flush; idle twice: the final answer, and once the
    // phone has it, done.
    assert!(m.step(&idle(Some("The answer.")), T0 + 9_000).is_empty());
    assert_eq!(
        step_ok(&mut m, &idle(Some("The answer.")), T0 + 9_500),
        vec![Up::Final("The answer.".into())]
    );
    assert!(m.done);
    assert!(m.step(&busy(&[], &[]), T0 + 10_000).is_empty());
}

#[test]
fn a_question_goes_up_once_with_numbered_options_and_no_status_meanwhile() {
    let mut m = Mirror::new(0, T0);
    let mut s = busy(&[], &[]);
    s.question = Some(("q1".into(), "Colour?\n1. Red\n2. Blue".into()));
    assert_eq!(
        m.step(&s, T0),
        vec![Up::Final("Colour?\n1. Red\n2. Blue".into())]
    );
    assert!(m.step(&s, T0 + 10_000).is_empty(), "asked once");
    // Answered: the status comes back (the hub posts a new status message).
    s.question = None;
    assert_eq!(m.step(&s, T0 + 20_000), vec![Up::Status("Working…".into())]);
    // An approval Telegram may not give: said once, then quiet until it is answered in Helm.
    s.blocked = Some(("a1".into(), "Waiting for you in Helm: Allow Bash?".into()));
    assert_eq!(
        m.step(&s, T0 + 30_000),
        vec![Up::Final("Waiting for you in Helm: Allow Bash?".into())]
    );
    assert!(m.step(&s, T0 + 40_000).is_empty(), "said once");
    s.blocked = None;
    assert_eq!(m.step(&s, T0 + 50_000), vec![Up::Status("Working…".into())]);
    assert!(!m.done);
}

#[test]
fn a_second_message_in_the_same_exchange_is_mirrored_within_the_running_turn() {
    // A phone message that joins a running turn keeps it busy (Claude reads it at a tool
    // boundary), so one mirror carries both answers and ends when the exchange settles.
    let mut m = Mirror::new(0, T0);
    m.step(&busy(&[], &[]), T0);
    m.step(&busy(&[], &["Thinking."]), T0 + 1_000);
    assert_eq!(m.step(&idle(Some("First.")), T0 + 2_000), vec![]);
    assert!(!m.done, "the first idle sample only starts the settle");
    assert_eq!(
        step_ok(&mut m, &idle(Some("Second.")), T0 + 2_500),
        vec![Up::Final("Second.".into())]
    );
    assert!(
        m.done,
        "nothing waits behind the turn, so one Final closes the exchange"
    );
}

#[test]
fn an_answer_goes_up_the_moment_its_turn_closes_even_while_the_chat_stays_busy() {
    // After the earlier delivery fix a message the user queued is read at the turn's first
    // boundary and opens the next turn, so the chat may never show idle between the turns of an
    // exchange. The row that ended the turn is the sign the answer is ready: it goes up then,
    // once, and the next turn's answer goes up the same way.
    let mut m = Mirror::new(0, T0);
    let mut s = busy(&[], &[]);
    s.turn_done = Some((7, "First.".into()));
    assert_eq!(
        m.step(&s, T0),
        vec![Up::Final("First.".into())],
        "the answer waits for no idle sample"
    );
    // The line was down: the same answer is offered again, and goes when the line does.
    m.ack("First.", false);
    assert_eq!(m.step(&s, T0 + 1_000), vec![Up::Final("First.".into())]);
    m.ack("First.", true);
    assert!(!m.done, "the chat is still busy: the exchange is not over");
    // Confirmed sent: the same row is not sent up again, and the status line resumes.
    assert_eq!(m.step(&s, T0 + 2_000), vec![Up::Status("Working…".into())]);
    // The next turn's answer goes up when its row appears.
    s.turn_done = Some((11, "Second.".into()));
    assert_eq!(
        step_ok(&mut m, &s, T0 + 3_000),
        vec![Up::Final("Second.".into())]
    );
    assert!(!m.done);
    // When the exchange finally settles, the close says nothing a second time.
    let mut s = idle(Some("Second."));
    s.turn_done = Some((11, "Second.".into()));
    assert!(step_ok(&mut m, &s, T0 + 4_000).is_empty());
    assert!(step_ok(&mut m, &s, T0 + 4_500).is_empty());
    assert!(
        m.done,
        "the settled samples close an already-answered exchange"
    );
}

#[test]
fn an_owed_answer_is_offered_again_until_it_goes_up_and_the_close_completes_after_it() {
    // The line was down the moment the turn closed; the chat settles before it recovers. The
    // owed answer comes first on every step; the exchange closes after the send that carried
    // it, not before.
    let mut m = Mirror::new(0, T0);
    let mut s = busy(&[], &[]);
    s.turn_done = Some((5, "The answer.".into()));
    assert_eq!(m.step(&s, T0), vec![Up::Final("The answer.".into())]);
    m.ack("The answer.", false);
    let mut i = idle(Some("The answer."));
    i.turn_done = Some((5, "The answer.".into()));
    assert_eq!(
        m.step(&i, T0 + 1_000),
        vec![Up::Final("The answer.".into())],
        "the owed answer is offered again, not a second one"
    );
    m.ack("The answer.", false);
    assert_eq!(
        m.step(&i, T0 + 1_500),
        vec![Up::Final("The answer.".into())]
    );
    m.ack("The answer.", true);
    assert!(
        !m.done,
        "the answer reached the phone while the chat was idle, but the settled samples close it"
    );
    assert!(step_ok(&mut m, &i, T0 + 2_000).is_empty());
    assert!(step_ok(&mut m, &i, T0 + 2_500).is_empty());
    assert!(
        m.done,
        "settled samples after the send: nothing owed, so the exchange closes quiet"
    );
}

#[test]
fn a_turn_that_never_starts_is_not_left_silent() {
    // A message held on purpose (the graphics card, say) is timed from when it is handed over.
    let mut m = Mirror::new(0, T0);
    let held = Snap {
        held: true,
        ..idle(None)
    };
    let later = T0 + 10 * START_WAIT_MS;
    assert!(m.step(&held, later).is_empty());
    assert!(m.step(&idle(None), later + START_WAIT_MS - 1).is_empty());
    assert!(!m.done);
    let mut m = Mirror::new(0, T0);
    assert!(m.step(&idle(None), T0 + START_WAIT_MS - 1).is_empty());
    let out = m.step(&idle(None), T0 + START_WAIT_MS);
    assert!(
        matches!(&out[..], [Up::Final(t)] if t.contains("not started on that")),
        "{out:?}"
    );
    assert!(m.done);
}

/// A turn that stopped on an error never sends the error up. While Helm retries it by itself the
/// phone gets one line saying so and the exchange waits for the continued turn's answer; when
/// the wait runs out, or Helm gives up, the last word is the error's headline; any other error
/// goes up as its headline; and a stop from before the exchange began is not its own.
#[test]
fn a_stopped_turn_says_so_in_words_and_waits_for_helms_own_retry() {
    let raw = "Failed to refresh OAuth token: another Claude Code process is refreshing it";
    let retrying = Stop::Retrying {
        headline: raw.into(),
    };
    // (status, error, will Helm try again) -> the stop.
    let rows = [
        ("interrupted", Some(raw), true, Some(retrying.clone())),
        (
            "interrupted",
            Some(raw),
            false,
            Some(Stop::Error(raw.into())),
        ),
        (
            "interrupted",
            Some("Plan limit reached, resets at 01:13\n\nFailed to refresh OAuth token"),
            false,
            Some(Stop::Error("Plan limit reached, resets at 01:13".into())),
        ),
        // The next try is under way.
        ("running", Some(raw), true, None),
        ("idle", Some(raw), false, None),
        ("interrupted", None, false, None),
    ];
    for (status, error, again, want) in rows {
        assert_eq!(Stop::of(status, error, again), want, "{error:?}");
    }
    let snap = |stop: Stop, id: i64| Snap {
        stopped: Some(stop),
        max_id: id,
        ..Default::default()
    };
    // Retried by Helm: one line, the exchange stays open, the continued turn's answer goes up.
    let mut m = Mirror::new(0, T0);
    step_ok(&mut m, &busy(&[], &[]), T0);
    assert_eq!(
        step_ok(&mut m, &snap(retrying.clone(), 9), T0 + 3_000),
        [Up::Status(telegram::RETRYING.into())]
    );
    for i in 1..6 {
        assert!(step_ok(&mut m, &snap(retrying.clone(), 9), T0 + 3_000 + i * 500).is_empty());
    }
    let answered = Snap {
        busy: true,
        turn_done: Some((12, "All done.".into())),
        max_id: 12,
        ..Default::default()
    };
    assert_eq!(
        step_ok(&mut m, &answered, T0 + 60_000),
        [Up::Final("All done.".into())]
    );
    // Helm gave up, or the wait ran out: the last word is the error's headline.
    for (late, last) in [
        (snap(Stop::Error(raw.into()), 9), 0),
        (snap(retrying.clone(), 9), telegram::RETRY_HOLD_MS),
    ] {
        let mut m = Mirror::new(0, T0);
        step_ok(&mut m, &busy(&[], &[]), T0);
        step_ok(&mut m, &snap(retrying.clone(), 9), T0 + 1);
        let at = T0 + 1 + last;
        let mut out = step_ok(&mut m, &late, at);
        out.extend(step_ok(&mut m, &late, at + 500));
        assert_eq!(out, [Up::Final(telegram::render_stopped(raw))]);
        assert!(m.done);
    }
    // Any other error: its headline, never the raw detail or a reply it cut short.
    let mut m = Mirror::new(0, T0);
    step_ok(&mut m, &busy(&[], &[]), T0);
    let stopped = Snap {
        final_text: Some("Let me look".into()),
        ..snap(Stop::Error("Plan limit reached, resets at 01:13".into()), 9)
    };
    step_ok(&mut m, &stopped, T0 + 500);
    assert_eq!(
        step_ok(&mut m, &stopped, T0 + 1_000),
        [Up::Final(
            "The turn stopped before it finished: Plan limit reached, resets at 01:13".into()
        )]
    );
    // A stop the chat had before this exchange's message reached it is not this exchange's.
    let mut m = Mirror::new(9, T0);
    assert!(step_ok(&mut m, &snap(Stop::Error("old".into()), 9), T0 + 500).is_empty());
    assert!(step_ok(&mut m, &snap(Stop::Error("old".into()), 9), T0 + 1_000).is_empty());
    assert!(!m.done);
}

#[test]
fn verbatim_prefixes_are_dropped() {
    assert_eq!(
        plain_path(std::path::Path::new(r"\\?\C:\p\telegram")),
        r"C:\p\telegram"
    );
    assert_eq!(plain_path(std::path::Path::new(r"C:\p")), r"C:\p");
}

// ------------------------------------------------------------------ the real send path

struct NoWorker;
impl helm_chats::runtime::Spawner for NoWorker {
    fn spawn(
        &self,
        _req: &helm_chats::runtime::SpawnRequest,
    ) -> Result<helm_chats::runtime::Spawned, String> {
        Err("no worker in this test".into())
    }
}

// ------------------------------------------------------------------ scripted live workers

/// A worker for tests that must show what only a live actor knows: it starts like a real one
/// but never acts on its own — the test speaks every event, turn by turn. Such a chat can
/// settle a delivered task, keep its worker up idle in the background, and hold a job there
/// that no database row reflects.
struct LiveWorker {
    cmds: tokio::sync::mpsc::UnboundedReceiver<Value>,
    out: tokio::sync::mpsc::Sender<helm_workers::WorkerOutput>,
}

impl LiveWorker {
    async fn expect(&mut self, kind: &str) -> Value {
        loop {
            let c = tokio::time::timeout(std::time::Duration::from_secs(45), self.cmds.recv())
                .await
                .unwrap_or_else(|_| panic!("no {kind} command in time"))
                .expect("worker channel open");
            if c["type"] == kind {
                return c;
            }
        }
    }

    async fn emit(&self, v: Value) {
        let m = match v {
            Value::Object(m) => m,
            _ => panic!("worker events are objects"),
        };
        self.out
            .send(helm_workers::WorkerOutput::Record(m))
            .await
            .expect("the actor is still listening");
    }

    async fn respond(&self, cmd: &Value, data: Value) {
        self.emit(json!({
            "type": "response", "id": cmd["id"], "command": cmd["type"],
            "success": true, "data": data
        }))
        .await;
    }

    /// Walk one delivered task to its end: the start-up handshake, the prompt acknowledged and
    /// echoed back, one short answer, and the settle. The chat is idle again once it lands,
    /// with its worker left running behind that.
    async fn run_turn(&mut self, mid: &str) {
        let g = self.expect("get_state").await;
        self.respond(
            &g,
            json!({"capabilities": {"withdraw": true, "deliverNow": true, "stopTool": true, "compact": true},
                   "models": [{"id": "fake-model", "name": "Fake"}]}),
        )
        .await;
        self.answer_turn(mid).await;
    }

    /// A second or later turn on an already-started worker: no handshake, just the prompt, its
    /// answer and the settle.
    async fn run_turn_again(&mut self, mid: &str) {
        self.answer_turn(mid).await;
    }

    async fn answer_turn(&mut self, mid: &str) {
        let p = self.expect("prompt").await;
        let sid = p["submissionId"].as_str().unwrap_or_default().to_owned();
        self.respond(&p, json!({"submissionId": &sid, "state": "accepted"}))
            .await;
        self.emit(json!({"type": "message_end", "message": {"id": &sid, "role": "user", "content": [], "status": "complete", "submissionId": &sid}}))
            .await;
        self.emit(json!({"type": "agent_start"})).await;
        self.emit(json!({"type": "message_start", "message": {"id": mid, "role": "assistant", "content": []}}))
            .await;
        self.emit(json!({"type": "message_end", "message": {"id": mid, "role": "assistant", "content": [{"type": "text", "text": "on it"}], "status": "complete"}}))
            .await;
        self.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
    }

    /// Say a background job is running: exactly what `holds_live_work` then sees, and what no
    /// query in the sink can see on its own.
    async fn start_job(&self) {
        self.emit(json!({
            "type": "background_tasks",
            "tasks": [{
                "id": "bg-1", "title": "a long build", "command": "npm run build",
                "kind": "shell", "startedAt": 1,
            }],
        }))
        .await;
    }
}

struct QuietLink {
    cmds: tokio::sync::mpsc::UnboundedSender<Value>,
}

impl helm_chats::runtime::WorkerLink for QuietLink {
    fn send(&self, command: &Value) -> bool {
        self.cmds.send(command.clone()).is_ok()
    }
    fn terminate(&self) {}
}

/// Starts scripted workers and hands each to the test, in order of dispatch.
#[derive(Default)]
struct LiveSpawner {
    started: Mutex<Vec<LiveWorker>>,
}

impl helm_chats::runtime::Spawner for LiveSpawner {
    fn spawn(
        &self,
        _req: &helm_chats::runtime::SpawnRequest,
    ) -> Result<helm_chats::runtime::Spawned, String> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let (otx, orx) = tokio::sync::mpsc::channel(256);
        self.started.lock().unwrap().push(LiveWorker {
            cmds: rx,
            out: otx.clone(),
        });
        Ok((Arc::new(QuietLink { cmds: tx }), orx))
    }
}

/// The worker of the next dispatch, once its actor has started it.
async fn next_worker(sp: &LiveSpawner) -> LiveWorker {
    for _ in 0..600 {
        if let Some(w) = sp.started.lock().unwrap().pop() {
            return w;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the worker never started");
}

/// Wait until the live actor of `chat` knows a background job is running.
async fn until_holds_job(e: &Env, chat: &str) {
    for _ in 0..600 {
        if e.ctx.rt.holds_live_work(chat) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the live actor never learned about the job");
}

/// Wait until the database says the chat is idle again after a settled turn.
async fn until_idle(e: &Env, chat: &str) {
    for _ in 0..600 {
        let status: String =
            e.db.snapshot(|tx| {
                tx.query_row("SELECT status FROM chats WHERE id = ?1", [chat], |r| {
                    r.get(0)
                })
            })
            .unwrap_or_default();
        if status == "idle" {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the chat never went idle after its turn settled");
}

/// The ops the sink calls: chat_create writes a real chat; the rest are recorded.
struct FakeOps {
    db: Arc<Database>,
    calls: Mutex<Vec<(String, Value)>>,
    /// When set, a `chat_create` that names a model or effort is refused with a bad-args
    /// error, the way the chats side answers for a local server that is no longer set up —
    /// so the retry without the names can be proven to succeed.
    refuse_named: std::sync::atomic::AtomicBool,
    /// When set, the working-mode ops answer with an error instead of a view.
    fail_workmode: std::sync::atomic::AtomicBool,
}

impl OpInvoker for FakeOps {
    fn invoke<'a>(
        &'a self,
        op: &'a str,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, ApiError>> + Send + 'a>> {
        self.calls
            .lock()
            .unwrap()
            .push((op.to_owned(), args.clone()));
        let r = match op {
            "chat_create"
                if self.refuse_named.load(std::sync::atomic::Ordering::SeqCst)
                    && (args.get("model").is_some() || args.get("effort").is_some()) =>
            {
                Err(ApiError::bad_args(
                    "that model's local server is not set up on this machine",
                ))
            }
            "chat_create" => {
                let cwd = args["cwd"].as_str().unwrap_or_default().to_owned();
                self.db
                    .write(|tx| helm_chats::store::create_chat(tx, &cwd, None, None, 1))
                    .map(|id| json!({ "id": id }))
                    .map_err(|e| ApiError::internal(e.to_string()))
            }
            "workmode_get" | "workmode_set"
                if self.fail_workmode.load(std::sync::atomic::Ordering::SeqCst) =>
            {
                Err(ApiError::internal("the mode is out of reach right now"))
            }
            "profiles_assign_chats" | "profiles_share_chats" => {
                let chats: Vec<String> = serde_json::from_value(args["chatIds"].clone()).unwrap();
                let who = args["profileId"].as_str().unwrap_or_default();
                self.db
                    .write(|tx| match args["shared"].as_bool() {
                        Some(on) => helm_profiles::store::share(tx, &chats, who, on),
                        None => helm_profiles::store::assign(tx, &chats, who),
                    })
                    .map(|n| json!({ "chats": n }))
                    .map_err(|e| ApiError::internal(e.message()))
            }
            "model_catalogue" => Ok(json!({
                "models": [{"id": "opus", "name": "Opus"}],
                "efforts": ["low", "high"],
            })),
            "workmode_get" => Ok(mode_view_json("check_in")),
            // A set answers with the view as if its word had taken hold, the way the real op
            // answers with the view after the change.
            "workmode_set" => Ok(mode_view_json(args["mode"].as_str().unwrap_or("check_in"))),
            _ => Ok(Value::Null),
        };
        Box::pin(async move { r })
    }
}

/// The view the working-mode ops answer with: the given app mode, one board with its own mode,
/// and the counts (the real shape, as the gatekeeper's view serialises).
fn mode_view_json(app: &str) -> Value {
    json!({
        "app": app,
        "effective": app,
        "source": "app",
        "overrides": [{ "id": "b-1", "name": "Alpha board", "mode": "run" }],
        "counts": { "decided": 4, "needsYou": 1 }
    })
}

struct Env {
    dir: tempfile::TempDir,
    db: Arc<Database>,
    ops: Arc<FakeOps>,
    ctx: Ctx,
}

fn env() -> Env {
    build_env(Arc::new(NoWorker))
}

/// The same environment with scripted workers: for tests that need chats which really settle
/// their turns and hold live work behind them.
fn live_env(spawner: &Arc<LiveSpawner>) -> Env {
    build_env(spawner.clone())
}

fn build_env(spawner: Arc<dyn helm_chats::runtime::Spawner>) -> Env {
    let dir = tempfile::tempdir().unwrap();
    // Live actors keep their Claude session bindings under the profile folder; make it first so
    // a scripted turn that settles can write there.
    std::fs::create_dir_all(dir.path().join("prof")).unwrap();
    let mut reg = MigrationRegistry::new();
    helm_chats::register_migrations(&mut reg);
    helm_consent::register_migrations(&mut reg);
    helm_profiles::register_migrations(&mut reg);
    helm_devices::register_migrations(&mut reg);
    // The gate ledger rides along: a delivery reads it for items held for the person.
    crate::register_migrations(&mut reg);
    let db = Arc::new(Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap());
    let rt = ChatRuntime::new(
        db.clone(),
        Arc::new(helm_chats::clock::Clock::new(0)),
        Arc::new(helm_ipc::NullSink),
        spawner,
        helm_chats::RuntimeConfig {
            profile_dir: dir.path().join("prof"),
            limits: helm_chats::runtime::Limits::default(),
        },
        tokio::runtime::Handle::current(),
    );
    let ops = Arc::new(FakeOps {
        db: db.clone(),
        calls: Mutex::new(vec![]),
        refuse_named: std::sync::atomic::AtomicBool::new(false),
        fail_workmode: std::sync::atomic::AtomicBool::new(false),
    });
    // The home profile made at open owns this test's channel files, in the per-person layout.
    let pid = db
        .snapshot(|tx| helm_profiles::store::home(tx))
        .unwrap()
        .unwrap()
        .id;
    let paths = crate::people::telegram_paths(&dir.path().join("prof"), &pid);
    let ctx = Ctx {
        rt,
        db: db.clone(),
        ops: ops.clone(),
        handle: tokio::runtime::Handle::current(),
        profile_id: pid,
        person: String::new(),
        tag_path: paths.tag,
        folder: plain_path(&paths.folder),
        policy: TagPolicy::default(),
        policy_path: paths.policy,
        new_chat_model: None,
        new_chat_effort: None,
        answered: Arc::new(Mutex::new(VecDeque::new())),
        answered_path: paths.answered,
        sent_path: paths.sent,
        board_id: None,
    };
    Env { dir, db, ops, ctx }
}

fn msg(id: &str, text: &str) -> TelegramMessage {
    TelegramMessage {
        images: vec![],
        files: vec![],
        id: id.into(),
        text: text.into(),
        person: None,
        sent_at: 0,
        age_minutes: None,
        bot: Some("helm_bot".into()),
        alerts: Vec::new(),
    }
}

async fn place_async(c: &Ctx, m: TelegramMessage) -> Result<Placed, String> {
    let c = c.clone();
    tokio::task::spawn_blocking(move || place(&c, &m, helm_core::now_ms()))
        .await
        .unwrap()
}

/// What the hub hands over of other programs' alerts: one that can wait is kept (for the digest or
/// on the pinned list) or refused so the bot sends it itself; one the bot sent is noted as on the
/// phone; and what the person was told goes with their next message.
#[tokio::test(flavor = "multi_thread")]
async fn alerts_are_kept_or_left_to_the_bot_and_told_with_the_next_message() {
    let e = env();
    let (line, mut rx) = crate::client::LineHandle::detached_for_tests();
    line.set_online_for_tests();
    let alert = |id: &str, level: AlertLevel, topic: &str, sent: bool| TelegramAlert {
        id: id.into(),
        person: None,
        level,
        text: format!("<b>{topic}</b> needs a look"),
        topic: Some(topic.into()),
        picture: None,
        onto: None,
        sent_at: 0,
        sent,
        message_id: sent.then_some(40),
        from: None,
        asked: None,
    };
    let take = |a: TelegramAlert| {
        let (c, line) = (e.ctx.clone(), line.clone());
        tokio::task::spawn_blocking(move || {
            crate::alerts::take(&c, Some(&line), &a, helm_core::now_ms())
        })
    };
    let pid = e.ctx.profile_id.clone();
    let rows = |states: &[crate::tg_ledger::State]| {
        e.db.snapshot(|tx| crate::tg_ledger::rows(tx, &pid, states))
            .unwrap()
    };
    let list = || {
        e.db.snapshot(|tx| crate::tg_sent::standing_lines(tx, &pid))
            .unwrap()
    };
    use crate::tg_ledger::State;

    // A hub that cannot pin: the line comes off again and the bot says it.
    assert!(take(alert("1", AlertLevel::Soon, "hall sensor", false))
        .await
        .unwrap()
        .is_err());
    assert!(list().is_empty());

    // One that can: the line goes on the pinned list.
    line.set_features(vec![crate::client::FEATURE_TG_MESSAGE.to_owned()]);
    let hub = line.clone();
    tokio::spawn(async move {
        while let Some((_, frame)) = rx.recv().await {
            if let Some(id) = frame["id"].as_str() {
                hub.resolve_peer(id, Ok(serde_json::json!({ "ok": true, "messageId": 77 })));
            }
        }
    });
    take(alert("2", AlertLevel::Soon, "hall sensor", false))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        list(),
        [(
            "hall-sensor".to_owned(),
            "hall sensor needs a look".to_owned()
        )]
    );

    // Background is held for the digest; word that the bot sent it after all closes the row.
    take(alert("3", AlertLevel::Note, "weekly check", false))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rows(&[State::Held]).len(), 1);
    take(alert("3", AlertLevel::Note, "weekly check", true))
        .await
        .unwrap()
        .unwrap();
    assert!(rows(&[State::Held]).is_empty());
    let on_phone =
        e.db.snapshot(|tx| crate::tg_sent::recent(tx, &pid, helm_core::now_ms()))
            .unwrap();
    assert!(on_phone
        .iter()
        .any(|m| m.message_id == Some(40) && m.text == "weekly check needs a look"));

    // An app's message waits for the person's Telegram chat like a chat's own, and only one that
    // says who asked may reach a phone that gets nothing else. Word that the bot sent it closes it.
    for (id, asked) in [("m1", None), ("m2", Some("Sam: tell me"))] {
        let mut m = alert(id, AlertLevel::Message, "washer", false);
        (m.from, m.asked) = (Some("sensors".into()), asked.map(str::to_owned));
        take(m).await.unwrap().unwrap();
    }
    let waiting = rows(&[State::Pending]);
    assert_eq!(waiting.len(), 2);
    for r in &waiting {
        assert_eq!(r.kind, crate::tg_ledger::Kind::Message);
        assert_eq!(r.from_title, "the app sensors (washer)");
        assert_eq!(r.wanted(), r.asked.is_some(), "{r:?}");
    }
    for id in ["m1", "m2"] {
        take(alert(id, AlertLevel::Message, "washer", true))
            .await
            .unwrap()
            .unwrap();
    }
    assert!(rows(&[State::Pending]).is_empty());

    // One that rings is the bot's to send.
    assert!(take(alert("4", AlertLevel::Wake, "water", false))
        .await
        .unwrap()
        .is_err());

    // A picture with no words is noted as one line that names it.
    let mut picture = alert("5", AlertLevel::Note, "photo", true);
    (picture.text, picture.message_id) = (String::new(), Some(41));
    picture.picture = Some("IMG_1.jpg".into());
    take(picture).await.unwrap().unwrap();
    let on_phone =
        e.db.snapshot(|tx| crate::tg_sent::recent(tx, &pid, helm_core::now_ms()))
            .unwrap();
    assert!(on_phone
        .iter()
        .any(|m| m.message_id == Some(41) && m.text == "a picture (IMG_1.jpg)"));

    // Word that it is over takes the line off the pinned list.
    take(alert("6", AlertLevel::Over, "hall sensor", false))
        .await
        .unwrap()
        .unwrap();
    assert!(list().is_empty());

    // The person's next message carries what they were told.
    let mut m = msg("h-1", "done");
    m.alerts = vec![SaidAlert {
        text: "Pay the council tax".into(),
        topic: Some("reminder:a1".into()),
        picture: None,
    }];
    let Placed::Sent { chat, .. } = place_async(&e.ctx, m).await.unwrap() else {
        panic!("the message goes into a chat");
    };
    let text = subs(&e.db, &chat)[0].4.clone();
    for want in [
        "Pinned list (hall sensor)",
        "Alert (reminder:a1): \"Pay the council tax\"",
    ] {
        assert!(text.contains(want), "{text}");
    }
}

/// (id, origin, mode, state, text) of every submission in the chat.
fn subs(db: &Database, chat: &str) -> Vec<(String, String, String, String, String)> {
    db.snapshot(|tx| {
        let mut st = tx.prepare(
            "SELECT s.id, COALESCE(m.origin, ''), s.mode, s.state, s.text FROM submissions s
             LEFT JOIN submission_meta m ON m.submission_id = s.id WHERE s.chat_id = ?1
             ORDER BY s.created_at, s.id",
        )?;
        let rows = st
            .query_map([chat], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok::<_, rusqlite::Error>(rows)
    })
    .unwrap()
}

fn sql(db: &Database, q: &str, p: &[&dyn rusqlite::ToSql]) {
    db.write(|tx| tx.execute(q, p).map(|_| ())).unwrap();
}

/// Let the chat's actor finish reacting to the last send (it has no worker in these tests).
async fn settle() {
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
}

/// A start that fails keeps its message for Helm's next try. No worker ever comes in these tests,
/// so once the chat has stopped on that failure the message is given up, as if withdrawn by hand.
/// A failure closed here belongs to an earlier message: the one waiting now has yet to be tried.
fn give_up(db: &Database, chat: &str) {
    const STOPPED: &str =
        "EXISTS(SELECT 1 FROM chats c WHERE c.id = ?1 AND c.status = 'interrupted')
         AND EXISTS(SELECT 1 FROM chat_failures f WHERE f.chat_id = ?1 AND f.state <> 'closed')";
    db.write(|tx| {
        let given = tx.execute(
            &format!("UPDATE submissions SET state = 'rejected' WHERE chat_id = ?1 AND state = 'saved' AND {STOPPED}"),
            [chat],
        )?;
        if given > 0 {
            tx.execute(
                "UPDATE chat_failures SET state = 'closed', ended_at = 1 WHERE chat_id = ?1 AND state = 'retrying'",
                [chat],
            )?;
        }
        Ok::<_, rusqlite::Error>(())
    })
    .unwrap();
}

/// Wait until nothing is on its way in `chat` any more, however long the machine takes.
async fn nothing_waits(db: &Database, chat: &str) {
    let in_flight = || {
        db.snapshot(|tx| {
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM submissions WHERE chat_id = ?1
                 AND state IN ('saved', 'dispatching', 'accepted', 'delivered'))",
                [chat],
                |r| r.get::<_, bool>(0),
            )
        })
        .unwrap()
    };
    for _ in 0..300 {
        give_up(db, chat);
        if !in_flight() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("a message still waits in {chat}");
}

/// Wait until the chat's actor is done with `sid`: its submission has reached an end state, so
/// the actor's own status changes are behind us and the status we set afterwards is the last
/// word. The real sink runs one delivery at a time under its serial lock; a test that calls
/// `place` directly must not let a resend race the actor still reacting to the first send.
async fn wait_quiet(db: &Database, sid: &str) {
    for _ in 0..100 {
        let chat = db.snapshot(|tx| {
            tx.query_row(
                "SELECT chat_id FROM submissions WHERE id = ?1",
                [sid],
                |r| r.get::<_, String>(0),
            )
        });
        if let Ok(chat) = chat {
            give_up(db, &chat);
        }
        let ended = db
            .snapshot(|tx| {
                Ok::<_, rusqlite::Error>(
                    tx.query_row(
                        "SELECT state IN ('delivered', 'complete', 'uncertain', 'rejected',
                                  'withdrawn', 'superseded')
                         FROM submissions WHERE id = ?1",
                        [sid],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap_or(1),
                )
            })
            .unwrap_or(1)
            != 0;
        if ended {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    settle().await;
}

fn chat_of(p: &Placed) -> String {
    match p {
        Placed::Sent { chat, .. } | Placed::Answered { chat, .. } => chat.clone(),
        Placed::Already => String::new(),
    }
}

/// The recent line reads the few words stored with each call, keeps to the last three, and
/// falls back to the bare name when a call has none. (Invented calls; none is real.)
#[tokio::test(flavor = "multi_thread")]
async fn a_snapshot_lists_the_last_three_calls_in_their_own_words() {
    let e = env();
    let chat =
        e.db.write(|tx| helm_chats::store::create_chat(tx, "C:/work", None, None, 1))
            .unwrap();
    sql(
        &e.db,
        "UPDATE chats SET status = 'running' WHERE id = ?1",
        &[&chat],
    );
    let seed = |tx: &rusqlite::Transaction<'_>, key: &str, name: &str, details: Option<&str>| {
        tx.execute(
            "INSERT INTO messages(chat_id, source_key, role, tool_name, tool_call_id,
                                  status, timestamp, details)
             VALUES (?1, ?2, 'toolResult', ?3, ?4, 'complete', 1000, ?5)",
            rusqlite::params![&chat, key, name, key, details],
        )
        .map(|_| ())
    };
    e.db.write(|tx| {
        seed(tx, "t:a", "Read", None)?;
        seed(
            tx,
            "t:b",
            "Grep",
            Some(r#"{"toolSummary":"Searching HVAC filter"}"#),
        )?;
        seed(
            tx,
            "t:c",
            "Bash",
            Some(r#"{"toolSummary":"Checking the nightly backup"}"#),
        )?;
        seed(
            tx,
            "t:d",
            "Read",
            Some(r#"{"toolSummary":"Reading winter bills.md"}"#),
        )?;
        seed(tx, "t:e", "Grep", Some("{}"))
    })
    .unwrap();
    let snap = snapshot(&e.ctx.rt, &e.db, &chat, 0, false);
    assert!(snap.busy, "the chat is running");
    assert!(snap.running.is_empty(), "no worker is live in this test");
    assert_eq!(
        snap.recent,
        [
            "Checking the nightly backup",
            "Reading winter bills.md",
            "Grep"
        ],
        "the last three, in words, with the bare name as fallback"
    );
    // A reply is not the answer while its turn is still ending, while its end is checked, or once
    // it was sent back; what the chat says after carrying on is.
    let say = |key: &str, text: &str, details: &str| {
        sql(
            &e.db,
            "INSERT INTO messages(chat_id, source_key, role, text, status, timestamp, details)
             VALUES (?1, ?2, 'assistant', ?3, 'complete', 2000, ?4)",
            &[&chat, &key, &text, &details],
        );
    };
    let ended = r#"{"stopReason":"end_turn"}"#;
    let answer = |e: &Env| {
        let s = snapshot(&e.ctx.rt, &e.db, &chat, 0, false);
        (s.busy, s.turn_done.map(|t| t.1), s.final_text)
    };
    say("m:q", "Shall I fetch it?", ended);
    assert_eq!(answer(&e).1, None, "the turn is still ending");
    let now = helm_core::now_ms().to_string();
    sql(
        &e.db,
        "UPDATE chats SET status = 'idle' WHERE id = ?1",
        &[&chat],
    );
    sql(
        &e.db,
        "INSERT INTO chat_stop_holds(chat_id, since) VALUES (?1, CAST(?2 AS INTEGER))",
        &[&chat, &now],
    );
    assert_eq!(answer(&e), (true, None, None), "its end is being checked");
    sql(&e.db, "DELETE FROM chat_stop_holds", &[]);
    sql(
        &e.db,
        "UPDATE messages SET details = json_set(details, '$.sentBack', CAST(?1 AS INTEGER))
         WHERE source_key = 'm:q'",
        &[&now],
    );
    assert_eq!(
        answer(&e),
        (true, None, None),
        "sent back, not yet taken up"
    );
    say("m:r", "Here it is.", ended);
    assert_eq!(
        answer(&e),
        (
            false,
            Some("Here it is.".into()),
            Some("Here it is.".into())
        )
    );
    sql(&e.db, "DELETE FROM messages WHERE source_key = 'm:r'", &[]);
    sql(
        &e.db,
        "UPDATE messages SET details = json_set(details, '$.sentBack', 1) WHERE source_key = 'm:q'",
        &[],
    );
    assert_eq!(
        answer(&e).1.as_deref(),
        Some("Shall I fetch it?"),
        "never taken up: it goes out after all"
    );
    sql(
        &e.db,
        "UPDATE chats SET status = 'starting' WHERE id = ?1",
        &[&chat],
    );
    assert_eq!(
        answer(&e),
        (
            true,
            Some("Shall I fetch it?".into()),
            Some("Shall I fetch it?".into())
        ),
        "still waiting to start: it goes out, and the exchange stays open for what follows"
    );
    sql(&e.db, "DELETE FROM messages WHERE source_key = 'm:q'", &[]);
    sql(
        &e.db,
        "UPDATE chats SET status = 'running' WHERE id = ?1",
        &[&chat],
    );
    // An error row is never the answer, even one that carries words (as older rows do).
    let row = |tx: &rusqlite::Transaction<'_>, key: &str, role: &str, text: &str, status: &str| {
        tx.execute(
            "INSERT INTO messages(chat_id, source_key, role, text, status, timestamp, details)
             VALUES (?1, ?2, ?3, ?4, ?5, 2000, '{\"stopReason\":\"end_turn\"}')",
            rusqlite::params![&chat, key, role, text, status],
        )
        .map(|_| ())
    };
    let refresh = "Failed to refresh OAuth token: another Claude Code process is refreshing it";
    e.db.write(|tx| {
        row(tx, "m:a", "assistant", "Here is the plan.", "complete")?;
        row(tx, "m:b", "assistant", refresh, "error")?;
        tx.execute(
            "UPDATE chats SET status = 'interrupted', error = ?2 WHERE id = ?1",
            rusqlite::params![&chat, refresh],
        )?;
        tx.execute(
            "INSERT INTO chat_failures(chat_id, kind, error, began_at, last_at, next_at, state)
             VALUES (?1, 'service', ?2, 1, 1, 2, 'retrying')",
            rusqlite::params![&chat, refresh],
        )
        .map(|_| ())
    })
    .unwrap();
    let snap = snapshot(&e.ctx.rt, &e.db, &chat, 0, false);
    assert_eq!(snap.final_text.as_deref(), Some("Here is the plan."));
    assert_eq!(
        snap.turn_done.map(|t| t.1).as_deref(),
        Some("Here is the plan.")
    );
    assert!(matches!(snap.stopped, Some(Stop::Retrying { .. })));
    // Once Helm has stopped trying, or waits for the plan's allowance (which can take hours), it is
    // a plain error.
    for (set, again) in [
        ("state = 'left'", false),
        ("state = 'retrying', kind = 'limit'", false),
        ("kind = 'connection'", true),
        ("next_at = NULL", false),
    ] {
        e.db.write(|tx| tx.execute(&format!("UPDATE chat_failures SET {set}"), []))
            .unwrap();
        let stopped = snapshot(&e.ctx.rt, &e.db, &chat, 0, false).stopped;
        assert_eq!(
            matches!(stopped, Some(Stop::Retrying { .. })),
            again,
            "{set}"
        );
    }
}

/// A hub outage report chains its fresh chat onto the untouched repair chat for the service —
/// that chat becomes history and goes away — instead of opening another beside it or restating
/// inside it. A chat the person wrote in, answered a card in, decided an approval in or renamed is
/// never chained: a plain new chat opens next to it. A busy untouched chat takes the report as a
/// message, as before — and so does one whose worker still runs a job that no query can see; such
/// a chat also stays out of the tidy stack. Untouched older duplicates are collapsed into one
/// chain and put away, and the hourly gate still rate-limits how often any of this runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_hub_outage_chains_the_untouched_repair_chat_and_never_one_the_person_used() {
    let e = env();
    let down = ServiceOutage {
        person: None,
        service: "stt".into(),
        since: "09:12".into(),
        detail: Some("its health address does not answer".into()),
        port: None,
    };
    let report = |at: i64| {
        let (c, o) = (e.ctx.clone(), down.clone());
        async move {
            tokio::task::spawn_blocking(move || alert_repair(&c, &o, at, OutageKind::Plain))
                .await
                .unwrap()
                .unwrap()
        }
    };
    // A chat made by the fake op carries a fixed created_at; give each one its report's hour so
    // "newest first" has one answer.
    let age = |id: &str, at: i64| {
        sql(
            &e.db,
            "UPDATE chats SET created_at = ?1 WHERE id = ?2",
            &[&at, &id.to_owned()],
        )
    };
    let creates = || {
        e.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(op, _)| op == "chat_create")
            .count()
    };
    let was_archived = |chat: &str| {
        e.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(op, a)| op == "chat_archive" && a["chatId"].as_str() == Some(chat))
    };
    // The hourly gate is unchanged by the reuse path.
    let last = Mutex::new(HashMap::new());
    assert!(repair_due(&last, "stt", T0));
    assert!(
        !repair_due(&last, "stt", T0 + 60_000),
        "a second report inside the hour is gated"
    );
    assert!(
        repair_due(&last, "stt", T0 + REPAIR_GAP_MS + 1),
        "an hour on, one more"
    );
    // Reports waved off as network blips are counted per service: the first starts the run, later
    // ones inside half an hour keep its start, and past that the next report takes the ordinary
    // outage path with words of its own. A recovery clears the count.
    let waved = Mutex::new(HashMap::new());
    assert_eq!(wave_off(&waved, "stt", T0), (T0, false));
    assert_eq!(
        wave_off(&waved, "stt", T0 + 10 * 60_000),
        (T0, false),
        "a later blip keeps the run's first time"
    );
    assert_eq!(wave_off(&waved, "other", T0 + 60_000).0, T0 + 60_000);
    assert!(
        wave_off(&waved, "stt", T0 + WAVE_OFF_LIMIT_MS).1,
        "half an hour of wave-offs is a fault of its own now"
    );
    waved.lock().unwrap().remove("stt"); // the recovery clears it for this service
    assert_eq!(
        wave_off(&waved, "stt", T0 + 40 * 60_000),
        (T0 + 40 * 60_000, false)
    );
    // The task those late reports carry names the hub's route, not the server: it answers here.
    assert_eq!(
        outage_text(&down, OutageKind::PathUnwell),
        "The speech-to-text service answers on this PC, but the hub has not reached it since \
         09:12: check the address, firewall and what it listens on. Find out why the hub's path \
         to it fails while the service itself is fine, bring that path back, then say it is back."
    );

    let text = "The speech-to-text service has been unreachable since 09:12 (its health address \
                does not answer). Find out why and bring it back, then say it is back.";
    // The roll-over links as the database sees them: (stack id, previous session, next session,
    // archived). A plain chat has none of the first three.
    let links = |id: &str| -> (Option<String>, Option<String>, Option<String>, i64) {
        e.db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT stack_id, prev_session_id, next_session_id, archived FROM chats WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            })
            .unwrap()
    };
    // A repair chat whose task has been delivered and answered is quiet: only such a one may be
    // chained onto. The live chat actor still holds the send in flight, so the test waits until
    // the newest submission has left its being-delivered states (bound like every other wait,
    // and a hard failure rather than carrying on mid-delivery under load — the forced writes
    // below would then be overwritten by the actor finishing late). Then it closes the run out
    // itself: no worker answers here — task complete, chat idle again.
    macro_rules! settle {
        ($id:expr) => {{
            let mut settled = false;
            for _ in 0..600 {
                give_up(&e.db, $id);
                let st: String = e
                    .db
                    .snapshot(|tx| {
                        tx.query_row(
                            "SELECT state FROM submissions WHERE chat_id = ?1 ORDER BY created_at DESC LIMIT 1",
                            [$id],
                            |r| r.get(0),
                        )
                    })
                    .unwrap_or_default();
                if !matches!(st.as_str(), "saved" | "dispatching") {
                    settled = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(settled, "the repair task never left being-delivered");
            sql(
                &e.db,
                "UPDATE submissions SET state = 'complete' WHERE chat_id = ?1",
                &[&$id.to_string()],
            );
            sql(
                &e.db,
                "UPDATE chats SET status = 'idle' WHERE id = ?1",
                &[&$id.to_string()],
            );
        }};
    }
    // The first report opens a chat of its own.
    let (first, reused) = report(T0).await;
    age(&first, T0);
    settle!(&first);
    assert!(!reused);
    assert_eq!(
        e.db.snapshot(
            |tx| tx.query_row("SELECT title FROM chats WHERE id = ?1", [&first], |r| {
                r.get::<_, String>(0)
            })
        )
        .unwrap(),
        "Fix the speech-to-text service"
    );
    let s = subs(&e.db, &first);
    assert_eq!(s.len(), 1, "the task is the chat's first message");
    assert_eq!(s[0].1, "app", "Helm opened the chat, not a person");
    assert_eq!(s[0].4, text);

    // A second report opens a fresh chat and chains it onto the untouched one — no restating:
    // the old chat becomes history (and goes away), the history reads as one chat, and only the
    // fresh chat stays open.
    let (again, reused) = report(T0 + 60_000).await;
    age(&again, T0 + 60_000);
    assert!(!reused, "the task goes to the fresh chat in the chain");
    assert_ne!(again, first);
    assert_eq!(creates(), 2, "one new chat per report");
    assert_eq!(
        links(&first),
        (Some(first.clone()), None, Some(again.clone()), 1),
        "the old chat is history now, archived through the roll-over path"
    );
    assert_eq!(
        links(&again),
        (Some(first.clone()), Some(first.clone()), None, 0)
    );
    let s = subs(&e.db, &again);
    assert_eq!(s.len(), 1, "the fresh chat got its own task");
    assert_eq!((s[0].1.as_str(), s[0].4.as_str()), ("app", text));

    // An older untouched duplicate left by the old per-hour behaviour gets put away while this
    // report chains. (A fake `chat_archive` only records the call.)
    settle!(&again);
    sql(
        &e.db,
        "INSERT INTO chats(id, project_id, title, created_at, updated_at)
         VALUES ('r-old', (SELECT project_id FROM chats WHERE id = ?1), 'Fix the speech-to-text service', 0, 1)",
        &[&again],
    );
    let (third, reused) = report(T0 + REPAIR_GAP_MS).await;
    age(&third, T0 + REPAIR_GAP_MS);
    assert!(!reused);
    assert_eq!(
        links(&again),
        (
            Some(first.clone()),
            Some(first.clone()),
            Some(third.clone()),
            1
        ),
        "the chain grew by one"
    );
    assert_eq!(
        links(&third),
        (Some(first.clone()), Some(again.clone()), None, 0)
    );
    assert!(
        was_archived("r-old"),
        "the older untouched duplicate is tidied"
    );
    // The fake `chat_archive` only records the call; close it out for real so later reports see a
    // world where that tidy-up stuck (as production would).
    sql(
        &e.db,
        "UPDATE chats SET archived = 1 WHERE id = 'r-old'",
        &[],
    );

    // Every opened repair chat went to the repair folder of the profile whose line reported it.
    let calls = e.ops.calls.lock().unwrap().clone();
    let created: Vec<&Value> = calls
        .iter()
        .filter(|(o, _)| o == "chat_create")
        .map(|(_, a)| a)
        .collect();
    let repair_folder = std::path::Path::new(&e.ctx.folder)
        .join("service-repair")
        .to_string_lossy()
        .into_owned();
    assert!(
        created[0]["cwd"]
            .as_str()
            .unwrap()
            .ends_with(&repair_folder),
        "{created:?}"
    );
    assert_eq!(
        calls
            .iter()
            .filter(|(o, _)| o == "profiles_assign_chats")
            .count(),
        created.len(),
        "each repair chat is kept to the profile whose line reported it"
    );

    // A chat the person archived drops out of the family: with everything before it archived,
    // the next report is a plain new chat.
    sql(
        &e.db,
        "UPDATE chats SET archived = 1 WHERE id = ?1",
        &[&third],
    );
    let (fourth, reused) = report(T0 + 2 * REPAIR_GAP_MS).await;
    age(&fourth, T0 + 2 * REPAIR_GAP_MS);
    assert!(!reused);
    assert_eq!(
        links(&fourth),
        (None, None, None, 0),
        "no open predecessor: nothing to chain"
    );

    // And so does one they deleted.
    sql(&e.db, "DELETE FROM chats WHERE id = ?1", &[&fourth]);
    let (fifth, reused) = report(T0 + 3 * REPAIR_GAP_MS).await;
    age(&fifth, T0 + 3 * REPAIR_GAP_MS);
    assert!(!reused);
    assert_eq!(links(&fifth), (None, None, None, 0));

    // A typed message makes the chat the person's: a fresh chat opens beside it — not chained,
    // not archived.
    sql(
        &e.db,
        "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('s-typed', ?1, 'I will look myself', 'complete', 500)",
        &[&fifth],
    );
    sql(
        &e.db,
        "INSERT INTO submission_meta(submission_id, origin) VALUES ('s-typed', 'typed')",
        &[],
    );
    let (sixth, reused) = report(T0 + 4 * REPAIR_GAP_MS).await;
    age(&sixth, T0 + 4 * REPAIR_GAP_MS);
    assert!(!reused);
    assert_ne!(sixth, fifth);
    assert_eq!(
        links(&fifth),
        (None, None, None, 0),
        "a chat the person used is never chained or archived"
    );

    // A grant the person allowed here stays theirs after it runs out: upkeep moves an allowed
    // request to `expired`, the same state an unanswered one ends in, so what marks the chat is
    // that they decided it — not which ending the row carries.
    sql(
        &e.db,
        "INSERT INTO consent_requests(id, chat_id, kind, target, target_hash, summary, reason,
                                      state, grant_minutes, created_at, expires_at, decided_at)
         VALUES ('c-expired', ?1, 'tool', 'Bash(sudo systemctl restart speech)', 'h1',
                 'ran a command', 'restart the server', 'expired', 30, 900, 2700, 1500)",
        &[&sixth],
    );
    let (seventh, reused) = report(T0 + 5 * REPAIR_GAP_MS).await;
    age(&seventh, T0 + 5 * REPAIR_GAP_MS);
    assert!(!reused);
    assert_eq!(links(&sixth), (None, None, None, 0));

    // And so does an answer to one of the worker's own cards: it goes straight to the worker and
    // leaves no message or consent row anywhere; the chats side keeps one durable mark per chat.
    sql(
        &e.db,
        "INSERT INTO chat_card_answers(chat_id, answered_at) VALUES (?1, 5000)",
        &[&seventh],
    );
    let (eighth, reused) = report(T0 + 6 * REPAIR_GAP_MS).await;
    age(&eighth, T0 + 6 * REPAIR_GAP_MS);
    assert!(!reused);
    assert_eq!(links(&seventh), (None, None, None, 0));

    // A chat the untouched errand is still busy in keeps today's behaviour: the new report is
    // delivered into it as a message, no chat opens and nothing links.
    sql(
        &e.db,
        "UPDATE chats SET status = 'running' WHERE id = ?1",
        &[&eighth],
    );
    let (same, reused) = report(T0 + 7 * REPAIR_GAP_MS).await;
    assert!(reused, "the busy chat takes the report as a message");
    assert_eq!(same, eighth);
    assert_eq!(creates(), 8, "a busy delivery opens no new chat");
    assert_eq!(links(&eighth), (None, None, None, 0));
    assert_eq!(
        subs(&e.db, &eighth).len(),
        2,
        "the task was restated inside it"
    );

    // A job the worker still runs is busy in exactly that way though no query sees it. These
    // last cases run against an environment whose workers the test scripts itself, so a job
    // exists precisely where one was planted and nowhere else.
    let sp = Arc::new(LiveSpawner::default());
    let le = live_env(&sp);
    let lreport = |at: i64| {
        let (c, o) = (le.ctx.clone(), down.clone());
        async move {
            tokio::task::spawn_blocking(move || alert_repair(&c, &o, at, OutageKind::Plain))
                .await
                .unwrap()
                .unwrap()
        }
    };
    let lrow = |id: &str| -> (Option<String>, Option<String>, Option<String>, i64) {
        le.db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT stack_id, prev_session_id, next_session_id, archived FROM chats WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            })
            .unwrap()
    };
    let lcreated = || {
        le.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(op, _)| op == "chat_create")
            .count()
    };
    let larchived_call = |chat: &str| {
        le.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(op, a)| op == "chat_archive" && a["chatId"].as_str() == Some(chat))
    };

    // The first report opens the chat; its task is delivered, answered, and the worker stays up.
    let (jobbed, _) = lreport(T0).await;
    let mut w = next_worker(&sp).await;
    w.run_turn("m-live-1").await;
    until_deliveries_settled(&le, &jobbed).await;
    until_idle(&le, &jobbed).await;

    // The job lands: it changes no row, and every query still calls this chat idle.
    w.start_job().await;
    until_holds_job(&le, &jobbed).await;
    let status: String = le
        .db
        .snapshot(|tx| {
            tx.query_row("SELECT status FROM chats WHERE id = ?1", [&jobbed], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert_eq!(
        status, "idle",
        "every query calls the job-holding chat idle"
    );

    // Yet the next report restates inside it instead of chaining onto it: no second chat opens
    // and nothing links — while every read alone says this untouched chat is ready for a chain.
    let (same_job, reused) = lreport(T0 + REPAIR_GAP_MS).await;
    assert!(
        reused,
        "an untouched chat holding a live job takes the restated task"
    );
    assert_eq!(same_job, jobbed);
    assert_eq!(lcreated(), 1, "no second chat for the same errand");
    assert_eq!(lrow(&jobbed), (None, None, None, 0), "nothing links");
    assert_eq!(
        subs(&le.db, &jobbed).len(),
        2,
        "the task was restated inside it"
    );

    // The pile-up tidy-up is the same: plain duplicates chain into one stack and go; a chat
    // holding a live job is left out of the stack entirely — not even as a middle link.
    for (cid, at) in [("t-a", 10), ("t-b", 20), ("t-c", 30)] {
        sql(
            &le.db,
            "INSERT INTO chats(id, project_id, title, created_at, updated_at)
             VALUES (?1, (SELECT project_id FROM chats WHERE id = ?2), 'Fix the speech-to-text service', ?3, ?3)",
            &[&cid.to_owned(), &jobbed.clone(), &at],
        );
    }
    let bsid = telegram::submission_id("test/t-b-old-task");
    host_send(
        &le.ctx.rt,
        HostSend {
            chat_id: "t-b",
            submission_id: &bsid,
            text: "an older duplicate's task",
            origin: helm_chats::types::SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    let mut bw = next_worker(&sp).await;
    bw.run_turn("m-live-2").await;
    until_deliveries_settled(&le, "t-b").await;
    until_idle(&le, "t-b").await;
    bw.start_job().await;
    until_holds_job(&le, "t-b").await;

    let c2 = le.ctx.clone();
    tokio::task::spawn_blocking(move || {
        // Newest first, the shape `repair_chats` returns; no successor took any of them over.
        tidy_old_repair_chats(
            &c2,
            "Fix the speech-to-text service",
            &["t-c".to_owned(), "t-b".to_owned(), "t-a".to_owned()],
            "",
        );
    })
    .await
    .unwrap();
    assert_eq!(
        lrow("t-a"),
        (Some("t-a".into()), None, Some("t-c".into()), 1),
        "the plain duplicates chained oldest to newest into one stack"
    );
    assert_eq!(
        lrow("t-b"),
        (None, None, None, 0),
        "the chat holding the live job stays outside the stack"
    );
    assert!(
        !larchived_call("t-b"),
        "and it is left open: nothing asked for it to be put away"
    );
    assert!(
        larchived_call("t-c"),
        "the head of the plain chain goes through the normal archive"
    );
}

/// The hub's recovery stands down its service's repair chat — and puts an untouched one away
/// without ever spending a turn on it. A chat the person wrote in only gets the word; a working
/// one goes once its turn ends; no chat at all does nothing.
#[tokio::test(flavor = "multi_thread")]
async fn the_hub_recovery_stands_down_and_puts_away_an_untouched_repair_chat() {
    let e = env();
    let down = ServiceOutage {
        person: None,
        service: "stt".into(),
        since: "09:12".into(),
        detail: Some("its health address does not answer".into()),
        port: None,
    };
    let back = ServiceRecovered {
        person: None,
        service: "stt".into(),
        since: Some("09:12".into()),
        back: "10:05".into(),
    };
    let report = |at: i64| {
        let (c, o) = (e.ctx.clone(), down.clone());
        async move {
            tokio::task::spawn_blocking(move || alert_repair(&c, &o, at, OutageKind::Plain))
                .await
                .unwrap()
                .unwrap()
        }
    };
    let stand = || {
        let (c, b) = (e.ctx.clone(), back.clone());
        async move {
            tokio::task::spawn_blocking(move || stand_down_repair_chat(&c, &b))
                .await
                .unwrap()
        }
    };
    let sid = |at: i64| telegram::submission_id(&format!("repair/stt/{at}"));
    let age = |id: &str, at: i64| {
        sql(
            &e.db,
            "UPDATE chats SET created_at = ?1 WHERE id = ?2",
            &[&at, &id.to_owned()],
        )
    };
    let was_archived = |chat: &str| {
        e.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(op, a)| op == "chat_archive" && a["chatId"].as_str() == Some(chat))
    };
    let context_lines = |chat: &str| -> Vec<String> {
        e.db.snapshot(|tx| {
            let mut st =
                tx.prepare("SELECT text FROM messages WHERE chat_id = ?1 AND role = 'context'")?;
            let v = st
                .query_map([chat], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, rusqlite::Error>(v)
        })
        .unwrap_or_default()
    };

    // No repair chat for the service: nothing to stand down, nothing sent.
    assert_eq!(stand().await.unwrap(), StoodDown::Nothing);

    // Untouched and idle: a transcript line, archived at once, no new message and no turn.
    let (a, _) = report(T0).await;
    age(&a, T0);
    until_turned_down(&e, &a, &sid(T0)).await;
    assert_eq!(stand().await.unwrap(), StoodDown::Closed(a.clone()));
    assert_eq!(
        subs(&e.db, &a).len(),
        1,
        "putting an untouched chat away sends it no message"
    );
    assert!(was_archived(&a), "the untouched chat is archived");
    let mut line = None;
    for _ in 0..100 {
        if let Some(t) = context_lines(&a).into_iter().next() {
            line = Some(t);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let line = line.expect("the transcript says why the chat went away");
    assert_eq!(
        line,
        "The speech-to-text service answers the hub's health probe again (back at 10:05; it was \
         unreachable since 09:12). Nobody wrote in this chat, so Helm put it away."
    );
    // The fake `chat_archive` never marks the row; say it landed, so the next case sees what a
    // real archive leaves behind.
    sql(&e.db, "UPDATE chats SET archived = 1 WHERE id = ?1", &[&a]);

    // A chat the person wrote in is theirs: only the plain word, and it stays open.
    let (b, _) = report(T0 + REPAIR_GAP_MS).await;
    age(&b, T0 + REPAIR_GAP_MS);
    until_turned_down(&e, &b, &sid(T0 + REPAIR_GAP_MS)).await;
    sql(
        &e.db,
        "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('s-ours', ?1, 'I will check it myself', 'complete', 500)",
        &[&b],
    );
    sql(
        &e.db,
        "INSERT INTO submission_meta(submission_id, origin) VALUES ('s-ours', 'typed')",
        &[],
    );
    assert_eq!(stand().await.unwrap(), StoodDown::Told(b.clone()));
    let s = subs(&e.db, &b);
    assert_eq!(s.len(), 3, "the recovery is the chat's newest message");
    assert!(
        s.iter().any(|x| x.4
            == "The speech-to-text service answers the hub's health probe again (back at 10:05; \
               it was unreachable since 09:12). If it checks out, say it is back and close this \
               out."),
        "the touched chat gets exactly today's words: {s:?}"
    );
    assert!(
        !was_archived(&b),
        "a chat the person used is never put away"
    );

    // Untouched but working: the word goes in as a message, and the chat is put away once its
    // turn ends — watched every 20 ms. The wait is generous (20 s) because under load the
    // stand-down's own send can take a while to deliver; a pass costs nothing extra, the loop
    // returns as soon as it archives.
    let (run, _) = report(T0 + 2 * REPAIR_GAP_MS).await;
    age(&run, T0 + 2 * REPAIR_GAP_MS);
    until_turned_down(&e, &run, &sid(T0 + 2 * REPAIR_GAP_MS)).await;
    sql(
        &e.db,
        "UPDATE chats SET status = 'running' WHERE id = ?1",
        &[&run],
    );
    assert_eq!(
        stand().await.unwrap(),
        StoodDown::CloseWhenQuiet(run.clone())
    );
    let s = subs(&e.db, &run);
    assert_eq!(s.len(), 2, "a working chat gets the word as a message");
    assert!(
        s.iter().any(|x| x.4.contains("Stop the repair")
            && x.4
                .contains("Helm puts this chat away when this turn ends.")),
        "{s:?}"
    );
    assert!(!was_archived(&run), "it waits for the running turn");
    // The stand-down's message may still be on its way (its id is stamped with the wall clock,
    // so the only steady handle on it is its state): let every delivery in the chat settle first.
    until_deliveries_settled(&e, &run).await;
    set_idle(&e, &run);
    let task = tokio::spawn(archive_when_quiet(
        e.ctx.clone(),
        run.clone(),
        repair_title("stt"),
        helm_core::now_ms(),
        std::time::Duration::from_millis(20),
        std::time::Duration::from_secs(20),
        Arc::new(tokio::sync::Mutex::new(())),
    ));
    task.await.unwrap();
    assert!(was_archived(&run), "the quiet repair chat is put away");
    // Again the fake archive only records the call: say it landed, so the next case sees a real
    // family rather than a pile of open chats.
    sql(
        &e.db,
        "UPDATE chats SET archived = 1 WHERE id = ?1",
        &[&run],
    );

    // ...and while it waited it re-checked that nobody wrote in it — this line says so. The
    // transcript line travels through the chat's actor, so give it a moment to land.
    let mut lines = Vec::new();
    for _ in 0..100 {
        lines = context_lines(&run);
        if !lines.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        lines.iter().any(|t| {
            t == "Helm put this chat away: the service is back and nobody wrote in it."
        }),
        "{lines:?}"
    );

    // A flap during the quiet wait must not silence a new outage. Sequence: the stand-down finds
    // the chat working; while the watcher waits, the next report reuses that same chat (still
    // untouched, so still its own) with the new task; when that turn ends the old recovery's
    // watcher must stop without archiving — the chat carries that errand now. A fresh message
    // newer than the stand-down is all it takes to see that.
    let (lit, _) = report(T0 + 3 * REPAIR_GAP_MS).await;
    age(&lit, T0 + 3 * REPAIR_GAP_MS);
    until_turned_down(&e, &lit, &sid(T0 + 3 * REPAIR_GAP_MS)).await;
    sql(
        &e.db,
        "UPDATE chats SET status = 'running' WHERE id = ?1",
        &[&lit],
    );
    assert_eq!(
        stand().await.unwrap(),
        StoodDown::CloseWhenQuiet(lit.clone())
    );
    until_deliveries_settled(&e, &lit).await;
    let since = helm_core::now_ms(); // the stand-down's send landed before this moment
    sql(
        &e.db,
        "INSERT INTO submissions(id, chat_id, text, state, created_at)
         VALUES ('s-relit', ?1, 'the service is unreachable again', 'complete', ?2)",
        &[&lit, &(since + 60_000)],
    );
    sql(
        &e.db,
        "INSERT INTO submission_meta(submission_id, origin) VALUES ('s-relit', 'app')",
        &[],
    );
    set_idle(&e, &lit);
    let task = tokio::spawn(archive_when_quiet(
        e.ctx.clone(),
        lit.clone(),
        repair_title("stt"),
        since,
        std::time::Duration::from_millis(20),
        std::time::Duration::from_secs(20),
        Arc::new(tokio::sync::Mutex::new(())),
    ));
    task.await.unwrap();
    assert!(
        !was_archived(&lit),
        "a chat carrying a fresh outage is left alone by the old recovery's watcher"
    );

    // The person then takes that kept-open chat over (a typed word in the window makes it
    // theirs), so the next report opens a fresh chat — which stands down as the case below.
    sql(
        &e.db,
        "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('s-theirs', ?1, 'I will take it from here', 'complete', 900)",
        &[&lit],
    );
    sql(
        &e.db,
        "INSERT INTO submission_meta(submission_id, origin) VALUES ('s-theirs', 'typed')",
        &[],
    );

    // And an idle chat merely in view — here: its agent's card still waiting on the person, which
    // nobody has touched — is held without work in flight. It gets no Claude turn either (an App
    // message would spend one answering nothing): just the transcript line, and the quiet watcher
    // will deal with it when the hold lets go.
    let (held, _) = report(T0 + 4 * REPAIR_GAP_MS).await;
    age(&held, T0 + 4 * REPAIR_GAP_MS);
    until_turned_down(&e, &held, &sid(T0 + 4 * REPAIR_GAP_MS)).await;
    sql(
        &e.db,
        "INSERT INTO consent_requests(id, chat_id, kind, target, target_hash, summary, reason,
                                      state, grant_minutes, created_at, expires_at)
         VALUES ('c-pending', ?1, 'tool', 'Bash(sudo systemctl restart speech)', 'h2',
                 'wants to run a command', 'restart the server', 'pending', 30, 100,
                 4000000000000)",
        &[&held],
    );
    assert_eq!(
        stand().await.unwrap(),
        StoodDown::CloseWhenQuiet(held.clone())
    );
    let s = subs(&e.db, &held);
    assert_eq!(
        s.len(),
        1,
        "an idle chat only in view is not woken with a message"
    );
    assert!(!was_archived(&held), "the hold keeps it open for now");
    let mut lines = Vec::new();
    for _ in 0..100 {
        lines = context_lines(&held);
        if !lines.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        lines
            .iter()
            .any(|t| t.contains("Helm will put it away when nothing holds it open")),
        "{lines:?}"
    );

    // A chain during the quiet wait: the service drops again while a watcher waits over a
    // standing-down chat, and the fresh outage's chat chains onto it — which archives it. The
    // watcher must stop on its next look without touching anything: no second archive, and no
    // "put away" line of this recovery landing in the middle of the new chain's history.
    sql(
        &e.db,
        "UPDATE chats SET archived = 1 WHERE id = ?1",
        &[&held],
    );
    let (chained, _) = report(T0 + 5 * REPAIR_GAP_MS).await;
    age(&chained, T0 + 5 * REPAIR_GAP_MS);
    until_turned_down(&e, &chained, &sid(T0 + 5 * REPAIR_GAP_MS)).await;
    sql(
        &e.db,
        "UPDATE chats SET status = 'running' WHERE id = ?1",
        &[&chained],
    );
    assert_eq!(
        stand().await.unwrap(),
        StoodDown::CloseWhenQuiet(chained.clone())
    );
    until_deliveries_settled(&e, &chained).await;
    let since3 = helm_core::now_ms(); // the stand-down's send landed before this moment
    set_idle(&e, &chained);
    // The next report chains a fresh chat onto it instead of restating (it is untouched and
    // idle now) — exactly what a new outage does to an open stand-down window.
    let (over, _) = report(T0 + 6 * REPAIR_GAP_MS).await;
    age(&over, T0 + 6 * REPAIR_GAP_MS);
    let (next, archived) =
        e.db.snapshot(|tx| {
            tx.query_row(
                "SELECT next_session_id, archived FROM chats WHERE id = ?1",
                [&chained],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)),
            )
        })
        .unwrap();
    assert_eq!(
        (next.as_deref(), archived),
        (Some(over.as_str()), 1),
        "the fresh outage became the standing-down chat's successor and archived it"
    );
    let task = tokio::spawn(archive_when_quiet(
        e.ctx.clone(),
        chained.clone(),
        repair_title("stt"),
        since3,
        std::time::Duration::from_millis(20),
        std::time::Duration::from_secs(20),
        Arc::new(tokio::sync::Mutex::new(())),
    ));
    task.await.unwrap();
    assert!(
        !was_archived(&chained),
        "the watcher never archives a chat that is already chained away"
    );
    let lines = context_lines(&chained);
    assert!(
        lines.iter().all(|t| !t.contains("Helm put this chat away")),
        "no put-away line of the old recovery in the new chain's history: {lines:?}"
    );
}

/// The PC's own loopback health check tells a hub path that dropped requests from a server that
/// really is not answering. Anything under 400 (and a 404/405, which only means the route is
/// answered differently) is healthy; an error status or a refused port is not.
#[test]
fn the_pcs_own_health_check_tells_a_path_blip_from_a_real_outage() {
    let rows: [(&str, bool); 3] = [
        ("HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n", true),
        ("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n", true),
        (
            "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n",
            false,
        ),
    ];
    for (response, healthy) in rows {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let canned = response.to_string();
        let serve = std::thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut sock, _)) = listener.accept() {
                let mut req = [0u8; 1024];
                let _ = sock.read(&mut req);
                let _ = sock.write_all(canned.as_bytes());
                let _ = sock.flush();
            }
        });
        let got = local_health(port, std::time::Duration::from_secs(3));
        if healthy {
            assert_eq!(got, LocalHealth::Healthy, "response {response:?}");
        } else {
            assert!(matches!(got, LocalHealth::Down(_)), "{got:?}");
        }
        serve.join().unwrap();
    }
    // A bound-then-dropped port: nothing listens, which counts as a real outage. (A PC that does
    // not host the server sees exactly this and opens its chat, as before.)
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    assert!(
        matches!(
            local_health(port, std::time::Duration::from_millis(500)),
            LocalHealth::Down(_)
        ),
        "a refused port is not healthy"
    );
}

/// The login links kept, and the chats they were named for.
#[derive(Default)]
struct Links(Mutex<Vec<(String, String)>>);

impl helm_core::share_link::LinkKeeper for Links {
    fn keep(&self, _chat: &str, link: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .push((link.to_owned(), String::new()));
        Some(link.to_owned())
    }
    fn assign(&self, id: &str, chat: &str) {
        for held in self.0.lock().unwrap().iter_mut().filter(|h| h.0 == id) {
            held.1 = chat.to_owned();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_link_from_the_phone_is_kept_for_its_chat_and_never_stored() {
    let e = env();
    let links = Arc::new(Links::default());
    e.ctx.rt.set_link_keeper(links.clone());
    let link = format!(
        "https://share.dashlane.com/00000000-1111-2222-3333-444444444444#{}",
        "0123456789abcdef".repeat(8)
    );
    let p = place_async(&e.ctx, msg("hub-1", &format!("my login {link}")))
        .await
        .unwrap();
    let chat = chat_of(&p);
    assert_eq!(*links.0.lock().unwrap(), [(link, chat.clone())]);
    let s = subs(&e.db, &chat);
    assert!(
        s[0].4.ends_with("my login [login link kept by Helm]"),
        "{}",
        s[0].4
    );
    wait_quiet(&e.db, &telegram::submission_id("hub-1")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_starts_the_telegram_chat_with_origin_telegram_and_is_stored_once() {
    let e = env();
    let p = place_async(&e.ctx, msg("hub-1", "hello from the phone"))
        .await
        .unwrap();
    assert!(matches!(p, Placed::Sent { .. }));
    let chat = chat_of(&p);
    let title: String =
        e.db.snapshot(|tx| {
            tx.query_row("SELECT title FROM chats WHERE id = ?1", [&chat], |r| {
                r.get(0)
            })
        })
        .unwrap();
    // The chat is named for the profile that owns the channel, never for the bot handle.
    let who =
        e.db.snapshot(|tx| helm_profiles::store::home(tx))
            .unwrap()
            .unwrap()
            .name;
    assert!(title.starts_with(&format!("Telegram {who} ")), "{title}");
    assert!(!title.contains("helm_bot"), "{title}");
    let calls = e.ops.calls.lock().unwrap().clone();
    assert_eq!(calls[0].0, "chat_create");
    assert!(
        calls[0].1["cwd"]
            .as_str()
            .unwrap()
            .ends_with(&e.ctx.profile_id),
        "{calls:?}"
    );
    let s = subs(&e.db, &chat);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].0, telegram::submission_id("hub-1"));
    assert_eq!(s[0].1, "telegram", "never the user's typed words");
    assert!(s[0].4.starts_with(telegram::BRIEF_NOTE));
    assert!(s[0].4.ends_with("hello from the phone"));
    // The hub resends it (no ack reached it): the same submission, nothing new. First let the
    // actor be done with the send: place runs here without the sink's serial lock, so a resend
    // must not race the actor still opening (or closing) the turn the send started.
    wait_quiet(&e.db, &telegram::submission_id("hub-1")).await;
    sql(
        &e.db,
        "UPDATE chats SET status = 'idle' WHERE id = ?1",
        &[&chat],
    );
    let again = place_async(&e.ctx, msg("hub-1", "hello from the phone"))
        .await
        .unwrap();
    assert_eq!(
        again,
        Placed::Already,
        "never stored twice, nor taken as an answer"
    );
    assert_eq!(subs(&e.db, &chat).len(), 1);
    // Resent while its turn runs (Helm restarted before the ack): still stored once, and the
    // turn is watched so the phone hears how it goes.
    sql(
        &e.db,
        "UPDATE chats SET status = 'running' WHERE id = ?1",
        &[&chat],
    );
    let running = place_async(&e.ctx, msg("hub-1", "hello from the phone"))
        .await
        .unwrap();
    assert!(
        matches!(&running, Placed::Sent { chat: c, .. } if *c == chat),
        "{running:?}"
    );
    assert_eq!(subs(&e.db, &chat).len(), 1);
    sql(
        &e.db,
        "UPDATE chats SET status = 'idle' WHERE id = ?1",
        &[&chat],
    );
    // The next message attaches to the tagged chat.
    let next = place_async(&e.ctx, msg("hub-2", "and again"))
        .await
        .unwrap();
    assert_eq!(chat_of(&next), chat);
    assert_eq!(
        e.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(o, _)| o == "chat_create")
            .count(),
        1
    );
    // A message that already answered a question (remembered across a restart) is resent:
    // it is acknowledged and never becomes a prompt.
    let path = e.ctx.answered_path.clone();
    telegram::remember_answered(&path, &mut VecDeque::new(), "hub-3").unwrap();
    let restarted = Ctx {
        answered: Arc::new(Mutex::new(telegram::load_answered(&path))),
        ..e.ctx.clone()
    };
    let dup = place_async(&restarted, msg("hub-3", "2")).await.unwrap();
    assert_eq!(dup, Placed::Already);
    assert_eq!(subs(&e.db, &chat).len(), 2);
    // Pictures come in as the composer's do, stored and linked to the submission. One the chat
    // refuses (here an animated PNG) does not hold the message back: its text goes alone, with a
    // note saying why.
    use base64::Engine as _;
    let png = |animated: bool| {
        let chunk = |tag: &[u8], data: &[u8]| {
            let mut c = (data.len() as u32).to_be_bytes().to_vec();
            c.extend([tag, data, &[0; 4]].concat());
            c
        };
        let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
        b.extend(chunk(
            b"IHDR",
            &[&[0, 0, 0, 10, 0, 0, 0, 10][..], &[8, 6, 0, 0, 0]].concat(),
        ));
        if animated {
            b.extend(chunk(b"acTL", &[0; 8]));
        }
        b.extend(chunk(b"IDAT", &[0; 4]));
        crate::client::TelegramFile {
            name: "photo.png".into(),
            media_type: "image/png".into(),
            data: base64::engine::general_purpose::STANDARD.encode(b),
        }
    };
    for (id, animated) in [("hub-4", false), ("hub-5", true)] {
        let m = TelegramMessage {
            images: vec![png(animated)],
            ..msg(id, "what is this?")
        };
        place_async(&e.ctx, m).await.unwrap();
        let sid = telegram::submission_id(id);
        let (attached, text): (i64, String) =
            e.db.snapshot(|tx| {
                Ok::<_, rusqlite::Error>((
                    tx.query_row(
                        "SELECT count(*) FROM chat_attachments WHERE submission_id = ?1",
                        [&sid],
                        |r| r.get(0),
                    )?,
                    tx.query_row("SELECT text FROM submissions WHERE id = ?1", [&sid], |r| {
                        r.get(0)
                    })?,
                ))
            })
            .unwrap();
        assert_eq!(attached, i64::from(!animated), "{id}");
        assert_eq!(
            text.contains("could not be attached. Animated images"),
            animated,
            "{id}: {text}"
        );
    }
    // Any other file is saved where the agent can read it, under a name every Windows folder
    // takes, and listed for the agent beside the prompt.
    let file = |name: &str, bytes: &[u8]| crate::client::TelegramFile {
        name: name.into(),
        media_type: "application/octet-stream".into(),
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    };
    let long = format!("{}.tar.gz", "x".repeat(300));
    let dotted = format!("{}{}.pdf", "y".repeat(94), ".".repeat(6));
    let names = [
        ("report.pdf", "report.pdf".to_owned()),
        ("nul.txt", "_nul.txt".to_owned()),
        ("CON", "_CON".to_owned()),
        ("com1.log", "_com1.log".to_owned()),
        ("a/b\\c:d?.txt", "a_b_c_d_.txt".to_owned()),
        ("  trailing. . ", "trailing".to_owned()),
        ("..", "file".to_owned()),
        (long.as_str(), format!("{}.gz", "x".repeat(97))),
        // Cut inside a run of dots: the dots go too, never left before the extension.
        (dotted.as_str(), format!("{}.pdf", "y".repeat(94))),
    ];
    let m = TelegramMessage {
        files: names.iter().map(|(n, _)| file(n, n.as_bytes())).collect(),
        ..msg("hub-6", "[File] report.pdf, 4 bytes")
    };
    place_async(&e.ctx, m).await.unwrap();
    let sid = telegram::submission_id("hub-6");
    let (saved, context): (Vec<(String, String)>, String) =
        e.db.snapshot(|tx| {
            let mut st = tx.prepare(
                "SELECT name, target FROM chat_attachment_refs
                 WHERE submission_id = ?1 AND kind = 'file' ORDER BY rowid",
            )?;
            let rows = st
                .query_map([&sid], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let context = tx.query_row(
                "SELECT text FROM submission_context WHERE submission_id = ?1",
                [&sid],
                |r| r.get(0),
            )?;
            Ok::<_, rusqlite::Error>((rows, context))
        })
        .unwrap();
    assert_eq!(
        saved.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
        names.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>()
    );
    for ((sent, _), (name, target)) in names.iter().zip(&saved) {
        let path = std::path::Path::new(target);
        assert!(path.is_absolute(), "{target}");
        assert_eq!(path.file_name().unwrap().to_str(), Some(name.as_str()));
        assert_eq!(std::fs::read(path).unwrap(), sent.as_bytes(), "{target}");
        assert!(context.contains(target.as_str()), "{context}");
    }
    // A send that is refused as it stands (here: the chat was archived meanwhile) saves no files.
    let attachments = e.dir.path().join("prof").join("attachments");
    let count = || std::fs::read_dir(&attachments).unwrap().count();
    let before = count();
    let chat: String =
        e.db.snapshot(|tx| {
            tx.query_row(
                "SELECT chat_id FROM submissions WHERE id = ?1",
                [&sid],
                |r| r.get(0),
            )
        })
        .unwrap();
    sql(
        &e.db,
        "UPDATE chats SET archived = 1 WHERE id = ?1",
        &[&chat],
    );
    let later = uuid::Uuid::new_v4().to_string();
    let refused = host_send_with_attachments(
        &e.ctx.rt,
        HostSend {
            chat_id: &chat,
            submission_id: &later,
            text: "one more",
            origin: helm_chats::types::SubmissionOrigin::App,
            page: None,

            kind: None,
            wait: None,
        },
        &[],
        &[HostFile {
            name: "again.txt",
            bytes: b"again",
        }],
    );
    assert_eq!(refused.unwrap_err().code, "refused");
    assert_eq!(count(), before, "a refused send writes nothing");
    // The sweep removes the files nothing names once they are old, and nothing else: not a young
    // one (its send may still be running), not one a row names, not a stranger's file.
    let orphan = attachments.join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("x.txt"), b"x").unwrap();
    let stranger = attachments.join("notes.txt");
    std::fs::write(&stranger, b"mine").unwrap();
    let now = helm_core::now_ms();
    let sweep = |at: i64| helm_chats::submit::sweep_orphan_attachments(&e.db, &attachments, at);
    assert_eq!((sweep(now), orphan.exists()), (0, true), "young");
    assert_eq!((sweep(now + 2 * 3_600_000), orphan.exists()), (1, false));
    assert!(stranger.exists());
    assert_eq!(
        count(),
        before + 1,
        "every named file stays, and the stranger's"
    );
    drop(e.dir);
}

/// The model and effort saved for a new Telegram chat are passed to `chat_create`; when they are
/// not saved the call omits them, and the chat opens on the new-chat default as before.
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_model_and_effort_reach_the_new_telegram_chat() {
    for (model, effort) in [
        (Some("model-a"), Some("medium")),
        (Some("model-b"), None),
        (None, Some("high")),
        (None, None),
    ] {
        let e = env();
        let ctx = Ctx {
            new_chat_model: model.map(str::to_owned),
            new_chat_effort: effort.map(str::to_owned),
            ..e.ctx.clone()
        };
        let p = place_async(&ctx, msg("hub-m", "which model?"))
            .await
            .unwrap();
        assert!(matches!(p, Placed::Sent { ignored: None, .. }));
        let calls = e.ops.calls.lock().unwrap().clone();
        let (_, args) = calls.iter().find(|(o, _)| o == "chat_create").unwrap();
        assert_eq!(args.get("model").and_then(Value::as_str), model);
        assert_eq!(args.get("effort").and_then(Value::as_str), effort);
    }
}

/// A saved model the chats side refuses — its local server was removed from this machine, say —
/// must not leave the channel dark: `create` retries once without the model and effort, so the
/// chat opens on the app default and the message gets an answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_model_opens_the_chat_on_the_app_default() {
    let e = env();
    e.ops
        .refuse_named
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let ctx = Ctx {
        new_chat_model: Some("local/strata/gone-model".to_owned()),
        new_chat_effort: Some("high".to_owned()),
        ..e.ctx.clone()
    };
    let p = place_async(&ctx, msg("hub-m", "still answering?"))
        .await
        .unwrap();
    // The chat and the phone are told: the chat in its first message, the phone by the caller.
    let Placed::Sent { chat, ignored, .. } = p else {
        panic!("expected a placed message");
    };
    let why = ignored.expect("the refusal is told");
    assert!(
        why.contains("refused") && why.contains("the usual model"),
        "{why}"
    );
    let sent = subs(&e.db, &chat);
    assert!(
        sent[0].4.ends_with(&format!("[Helm] {why}")),
        "{}",
        sent[0].4
    );
    let calls = e.ops.calls.lock().unwrap().clone();
    let creates: Vec<&Value> = calls
        .iter()
        .filter(|(o, _)| o == "chat_create")
        .map(|(_, a)| a)
        .collect();
    assert_eq!(creates.len(), 2, "{calls:?}");
    assert_eq!(
        creates[0]["model"].as_str(),
        Some("local/strata/gone-model")
    );
    let bare = &creates[1];
    assert!(bare.get("model").is_none(), "{bare}");
    assert!(bare.get("effort").is_none(), "{bare}");
}

/// The round-trip the Settings → Hub pane relies on: what `relay_telegram_save` stored comes back
/// through the view, so a saved model and effort show in the pickers — and unset, blank, a value
/// outside the model list untouched, or a file written by an older Helm shows nothing, leaving the
/// pickers on App default.
#[tokio::test(flavor = "multi_thread")]
async fn the_telegram_settings_view_shows_the_saved_model_and_effort() {
    let e = env();
    let prof = e.dir.path().join("prof");
    let path = crate::people::telegram_paths(&prof, &e.ctx.profile_id).policy;
    let base = telegram::PolicyFile {
        max_age_hours: 6,
        max_tokens: 50_000,
        away_alerts: true,
        approvals: false,
        remote_answers: false,
        gate: true,
        asked_only: false,
        digest: true,
        digest_at: "18:00".into(),
        quiet: false,
        quiet_from: "23:00".into(),
        quiet_until: "10:30".into(),
        take_telegram: None,
        model: None,
        effort: None,
        board_id: None,
    };
    for (model, effort, shown) in [
        (
            Some("model-a"),
            Some("medium"),
            (Some("model-a"), Some("medium")),
        ),
        (Some("  "), Some("max"), (None, Some("max"))),
        (None, None, (None, None)),
    ] {
        telegram::save_policy(
            &path,
            telegram::PolicyFile {
                model: model.map(str::to_owned),
                effort: effort.map(str::to_owned),
                ..base.clone()
            },
        )
        .unwrap();
        let v = telegram_view(&e.db, &prof, &e.ctx.profile_id, T0);
        assert_eq!((v.model.as_deref(), v.effort.as_deref()), shown);
    }
    // A policy file written by an older Helm, with neither field, reads as unset.
    std::fs::write(
        &path,
        r#"{"maxAgeHours": 6, "maxTokens": 50000, "awayAlerts": true, "approvals": false}"#,
    )
    .unwrap();
    let v = telegram_view(&e.db, &prof, &e.ctx.profile_id, T0);
    assert_eq!((v.model.as_deref(), v.effort.as_deref()), (None, None));
    drop(e.dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_busy_chat_gets_a_steer_whatever_the_send_mode() {
    let e = env();
    let chat = chat_of(&place_async(&e.ctx, msg("a", "first")).await.unwrap());
    until_turned_down(&e, &chat, &telegram::submission_id("a")).await;
    sql(
        &e.db,
        "UPDATE chats SET status = 'running' WHERE id = ?1",
        &[&chat],
    );
    place_async(&e.ctx, msg("b", "steer me")).await.unwrap();
    let s = subs(&e.db, &chat);
    let b = s
        .iter()
        .find(|r| r.0 == telegram::submission_id("b"))
        .unwrap();
    assert_eq!(
        (b.1.as_str(), b.2.as_str()),
        ("telegram", "steer"),
        "asap: a steer, never a stop"
    );
    // An old stored "queue" mode changes nothing: it is still a steer, never a stop.
    until_turned_down(&e, &chat, &telegram::submission_id("b")).await;
    sql(
        &e.db,
        "UPDATE chats SET status = 'running' WHERE id = ?1",
        &[&chat],
    );
    e.db.write(|tx| {
        helm_core::prefs::set(
            tx,
            helm_core::prefs::SEND_BEHAVIOR,
            &json!({"mode": "queue"}),
        )
        .map_err(|_| rusqlite::Error::InvalidQuery)
    })
    .unwrap();
    place_async(&e.ctx, msg("c", "later please")).await.unwrap();
    let s = subs(&e.db, &chat);
    let c = s
        .iter()
        .find(|r| r.0 == telegram::submission_id("c"))
        .unwrap();
    assert_eq!(c.2.as_str(), "steer");
}

/// Trust boundary: a Telegram message never counts as the user's consent, through the real send
/// path. The refusal is "not answered": the row is never even read as the user's words. The
/// control flips the same row's stored origin to `typed` (and drops the brief note), and then
/// the same words do count, so the origin is what refuses it.
#[tokio::test(flavor = "multi_thread")]
async fn a_telegram_message_through_the_real_send_path_never_counts_as_consent() {
    let e = env();
    let chat = chat_of(&place_async(&e.ctx, msg("warm", "hi")).await.unwrap());
    let mut kinds = helm_consent::AllowKinds::new();
    kinds.register(helm_consent::kinds::test_kind());
    let target = json!({ "name": "alpha" });
    let asked = helm_core::now_ms() - 1_000;
    e.db.write::<_, helm_consent::Refusal>(|tx| {
        helm_consent::store::record_ask(tx, &kinds, &chat, "test_action", &target, asked)
    })
    .unwrap();
    sql(
        &e.db,
        "UPDATE chats SET status = 'idle' WHERE id = ?1",
        &[&chat],
    );
    place_async(&e.ctx, msg("yes", "Yes. Run the test action alpha."))
        .await
        .unwrap();
    let sid = telegram::submission_id("yes");
    let spend = |db: &Database| {
        db.write::<_, helm_consent::Refusal>(|tx| {
            helm_consent::store::spend_words(
                tx,
                &kinds,
                &chat,
                "test_action",
                &target,
                "t",
                helm_core::now_ms() + 1_000,
            )
        })
        .map(|_| ())
        .map_err(|r| r.0)
    };
    let refused = spend(&e.db).unwrap_err();
    assert!(refused.contains("not answered"), "{refused}");
    sql(
        &e.db,
        "UPDATE submission_meta SET origin = 'typed' WHERE submission_id = ?1",
        &[&sid],
    );
    // With the origin flipped the row is read at all: refused now only for the brief note it
    // carries (its length, or its extra line), and with the bare words it counts.
    let r = spend(&e.db).unwrap_err();
    assert!(
        r.contains("longer than") || r.contains("more than one line"),
        "{r}"
    );
    sql(
        &e.db,
        "UPDATE submissions SET text = 'Yes. Run the test action alpha.' WHERE id = ?1",
        &[&sid],
    );
    let r = spend(&e.db);
    assert!(r.is_ok(), "control: the same words typed do count: {r:?}");
}

/// One open board, `board-mobile`; every other id is no board.
struct OneBoard;

impl helm_chats::seams::ProjectGate for OneBoard {
    fn project_archived(
        &self,
        _tx: &rusqlite::Transaction<'_>,
        _id: &str,
    ) -> rusqlite::Result<bool> {
        Ok(false)
    }
    fn board(
        &self,
        _tx: &rusqlite::Transaction<'_>,
        id: &str,
    ) -> rusqlite::Result<Option<helm_chats::seams::BoardSummary>> {
        Ok(
            (id == "board-mobile").then(|| helm_chats::seams::BoardSummary {
                id: id.to_owned(),
                name: "Mobile".to_owned(),
                repo: None,
                folder_project_id: None,
                folder_path: None,
                archived: false,
                closed: false,
                stale: false,
            }),
        )
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relayed_outside_send_is_stored_as_another_chat_never_as_typed() {
    let e = env();
    let chat =
        e.db.write(|tx| helm_chats::store::create_chat(tx, "C:/w", None, None, 1))
            .unwrap();
    let mut services = helm_ipc::Services::new();
    services.insert(e.db.clone());
    services.insert(Arc::new(e.ctx.rt.clone()));
    services.insert(Arc::new(
        helm_core::profile::Profile::open(&e.dir.path().join("prof")).unwrap(),
    ));
    services.insert(Arc::new(helm_chats::seams::ProjectGates(Arc::new(
        OneBoard,
    ))));
    let exec = AppExecutor::default();
    exec.wire(crate::exec::Wiring {
        services: Arc::new(services),
        events: Arc::new(helm_ipc::NullSink),
        tools: Arc::new(
            helm_hosttools::HostTools::new(Arc::new(helm_hosttools::HostToolRegistry::new()))
                .with_ops(e.ops.clone()),
        ),
    });
    let call = crate::gate::admit(
        "app_send_message",
        &json!({"chatId": chat, "message": "from remote", "kind": "update", "mode": "queue"}),
    )
    .unwrap();
    use crate::client::Executor;
    let r = exec.run("remote", None, call).await.unwrap();
    assert_eq!(r["chatId"], json!(chat));
    let s = subs(&e.db, &chat);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].1, "other_chat", "stored as another agent's message");
    assert!(s[0].4.contains("from remote"));
    // On a model that costs money an outside agent needs the person's switch, as a chat does.
    e.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET provider = 'openrouter', model = 'a/b' WHERE id = ?1",
            [&chat],
        )
    })
    .unwrap();
    let args = json!({"chatId": chat, "message": "more", "kind": "update", "mode": "steer"});
    let call = crate::gate::admit("app_send_message", &args).unwrap();
    let no = exec.run("remote", None, call).await.unwrap_err();
    assert!(no.text.contains("chatsMayUse"), "{}", no.text);
    assert_eq!(subs(&e.db, &chat).len(), 1, "nothing was sent");

    // A chat started from the phone is the person's own, framed as their words; the same request
    // sent again answers with the same chat.
    e.db.write(|tx| {
        tx.execute_batch(
            "INSERT INTO profiles (id, name, colour, hub_person_id, is_home, created_at)
             VALUES ('p-sam', 'Sam', '', 'person-s', 0, 0);",
        )
    })
    .unwrap();
    let start = |key: &str| {
        let args = json!({"message": "Plan the trip", "title": "Trip", "requestKey": key});
        crate::gate::admit_remote("app_create_chat", &args).unwrap()
    };
    let person = Some("person-s");
    let first = exec.run("phone", person, start("k1")).await.unwrap();
    let again = exec.run("phone", person, start("k1")).await.unwrap();
    let other = exec.run("phone", person, start("k2")).await.unwrap();
    assert_eq!(first, again);
    assert_ne!(first["chatId"], other["chatId"]);
    assert_eq!(first["title"], "Trip");
    let id = first["chatId"].as_str().unwrap();
    assert_eq!(first["link"], format!("helm://chats/{id}"));
    let s = subs(&e.db, id);
    assert_eq!(s.len(), 1, "{s:?}");
    assert!(
        s[0].4
            .starts_with("[Message from Sam, on the hub's Remote page]"),
        "{}",
        s[0].4
    );
    assert!(s[0].4.ends_with("Plan the trip"));
    let theirs =
        e.db.snapshot(|tx| helm_profiles::store::profile_of_chat(tx, id))
            .unwrap()
            .unwrap();
    assert_eq!(theirs.id, "p-sam");
    let ops: Vec<String> = e
        .ops
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.0.clone())
        .collect();
    assert!(!ops.contains(&"chat_mute".to_owned()), "{ops:?}");

    // With no project named, the chat goes to the board that person's Telegram chats go to.
    let paths = crate::people::telegram_paths(&e.dir.path().join("prof"), "p-sam");
    std::fs::create_dir_all(paths.policy.parent().unwrap()).unwrap();
    let file = crate::telegram::PolicyFile {
        board_id: Some("board-mobile".to_owned()),
        ..Default::default()
    };
    std::fs::write(&paths.policy, serde_json::to_vec(&file).unwrap()).unwrap();
    exec.run("phone", person, start("k3")).await.unwrap();
    let made = e
        .ops
        .calls
        .lock()
        .unwrap()
        .iter()
        .rfind(|c| c.0 == "chat_create")
        .map(|c| c.1.clone())
        .unwrap();
    assert_eq!(made["boardId"], "board-mobile", "{made}");

    // One long message whole, which a page of the chat cuts short.
    let long = "word ".repeat(2_000);
    let row: i64 =
        e.db.write(|tx| {
            tx.execute(
                "INSERT INTO messages (chat_id, source_key, role, text, active, timestamp)
                 VALUES (?1, 'long', 'assistant', ?2, 1, 5)",
                rusqlite::params![id, long],
            )?;
            Ok::<_, rusqlite::Error>(tx.last_insert_rowid())
        })
        .unwrap();
    let read = |m: i64| {
        crate::gate::admit_remote("app_read_chat", &json!({"chatId": id, "messageId": m})).unwrap()
    };
    let r = exec.run("phone", person, read(row)).await.unwrap();
    assert_eq!(r["messages"][0]["text"], json!(long));
    assert_eq!(r["messages"][0]["truncated"], Value::Null);
    // Not the very next id: the chat may be writing its own next message meanwhile.
    assert!(exec.run("phone", person, read(row + 1_000)).await.is_err());
}

/// A chat some other PC runs, as this PC's copy knows it; the stand-in for the watcher answers
/// only what an outside call touches (list, read, send) and records the sends that cross.
const MIRRORED: &str = "0f0f0f0f-7777-8888-9999-000000000001";
const MIRRORED_ARCHIVED: &str = "0f0f0f0f-7777-8888-9999-000000000002";

#[derive(Default)]
struct FakeWatcher {
    sent: Mutex<Vec<helm_chats::types::ChatSendArgs>>,
    /// The person each send acted as (`None`: the default the sidebar decides).
    acted_as: Mutex<Vec<Option<String>>>,
}

impl helm_chats::remote::RemoteChats for FakeWatcher {
    fn owns(&self, chat_id: &str) -> Option<String> {
        matches!(chat_id, MIRRORED | MIRRORED_ARCHIVED).then(|| "dev-2".to_owned())
    }
    fn this_device(&self) -> String {
        "dev-1".to_owned()
    }
    fn device_name(&self, device_uid: &str) -> String {
        device_uid.to_owned()
    }
    fn page(
        &self,
        a: helm_chats::types::TranscriptPageArgs,
    ) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        assert_eq!(a.chat_id, MIRRORED, "only the living copy is paged");
        Box::pin(async move {
            Ok(json!({
                "messages": [{"id": 2, "role": "user", "text": "Over there.", "timestamp": 900}],
                "hasOlder": false,
            }))
        })
    }
    fn send(
        &self,
        a: helm_chats::types::ChatSendArgs,
    ) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        self.send_as(a, None)
    }
    fn send_as(
        &self,
        a: helm_chats::types::ChatSendArgs,
        person: Option<String>,
    ) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        self.sent.lock().unwrap().push(a);
        self.acted_as.lock().unwrap().push(person);
        Box::pin(async move { Ok(json!({"submission": {"state": "accepted"}, "chat": {}})) })
    }
    fn get(&self, _chat_id: String) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        Box::pin(async { panic!("not used") })
    }
    fn stop(&self, _chat_id: String) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        Box::pin(async { panic!("not used") })
    }
    fn chat_op(
        &self,
        _op: &str,
        _args: serde_json::Value,
    ) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        Box::pin(async { panic!("not used") })
    }
    fn answer(
        &self,
        _a: helm_chats::types::InteractionAnswerArgs,
    ) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        Box::pin(async { panic!("not used") })
    }
    fn set_model(
        &self,
        _a: helm_chats::types::ChatSetModelArgs,
    ) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        Box::pin(async { panic!("not used") })
    }
    fn rename(
        &self,
        _chat_id: String,
        _title: String,
    ) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        Box::pin(async { panic!("not used") })
    }
    fn archive(
        &self,
        _chat_id: String,
        _archived: bool,
    ) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        Box::pin(async { panic!("not used") })
    }
    fn draft_save(
        &self,
        _a: helm_chats::types::DraftSaveArgs,
    ) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        Box::pin(async { panic!("not used") })
    }
    fn catalogue(&self, _device_uid: String) -> helm_chats::remote::Fut<helm_chats::remote::Res> {
        Box::pin(async { panic!("not used") })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn outside_calls_reach_reads_and_sends_cross_to_another_pc() {
    let e = env();
    // Sam, linked to a hub person, and the other PC's chats as this PC's copies know them.
    e.db
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO profiles (id, name, colour, hub_person_id, is_home, created_at)
                 VALUES ('p-sam', 'Sam', '', 'person-s', 0, 0);
                 INSERT INTO mirror_chats (chat_id, device_uid, record, person_id, shared_with) VALUES
                   ('0f0f0f0f-7777-8888-9999-000000000001', 'dev-2',
                    '{\"title\":\"On the laptop\",\"archived\":false,\"status\":\"idle\",\"updatedAt\":900,\"createdAt\":800,\"harness\":\"claude\",\"pinned\":false,\"muted\":false}',
                    'person-s', '[]'),
                   ('0f0f0f0f-7777-8888-9999-000000000002', 'dev-2',
                    '{\"title\":\"Archived there\",\"archived\":true,\"status\":\"idle\",\"updatedAt\":800,\"createdAt\":800,\"harness\":\"claude\",\"pinned\":false,\"muted\":false}',
                    'person-s', '[]');",
            )
        })
        .unwrap();
    let watcher = Arc::new(FakeWatcher::default());
    let slot = helm_chats::remote::RemoteSlot::default();
    slot.attach(watcher.clone());
    let mut services = helm_ipc::Services::new();
    services.insert(e.db.clone());
    services.insert(Arc::new(e.ctx.rt.clone()));
    services.insert(Arc::new(slot));
    let mut reg = helm_hosttools::HostToolRegistry::new();
    helm_chats::tools::register_host_tools(&mut reg);
    let exec = AppExecutor::default();
    exec.wire(crate::exec::Wiring {
        services: Arc::new(services),
        events: Arc::new(helm_ipc::NullSink),
        tools: Arc::new(helm_hosttools::HostTools::new(Arc::new(reg))),
    });
    use crate::client::Executor;
    // A listing for Sam with the other PCs in scope shows their chat there; the home person,
    // whose copies own nothing, does not. Nothing limits which PC is asked; what a listing
    // shows is the acting person's view.
    let call =
        crate::gate::admit("app_list_chats", &json!({"person": "any", "device": "any"})).unwrap();
    let r = exec.run("remote", Some("person-s"), call).await.unwrap();
    let ids: Vec<&str> = r["chats"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["chatId"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&MIRRORED), "{ids:?}");
    // With no person named, the list is the acting person's own, counted before paging; the
    // caller's own `person` is theirs to ask for, and `any` is not narrowed back.
    let call = crate::gate::admit("app_list_chats", &json!({"device": "any"})).unwrap();
    let r = exec.run("remote", Some("person-s"), call).await.unwrap();
    assert!(
        r["chats"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["chatId"] == MIRRORED),
        "{r}"
    );
    let call = crate::gate::admit("app_list_chats", &json!({"device": "any"})).unwrap();
    let r = exec.run("remote", None, call).await.unwrap();
    assert!(
        !r["chats"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["chatId"] == MIRRORED),
        "the home person's copies hold nothing of it: {r}"
    );
    // An outside read of that chat answers from the copy and the watcher's page.
    let call = crate::gate::admit("app_read_chat", &json!({"chatId": MIRRORED})).unwrap();
    let r = exec.run("remote", None, call).await.unwrap();
    assert_eq!(r["chat"]["title"], "On the laptop");
    assert_eq!(r["messages"][0]["text"], "Over there.");
    // A send for Sam crosses, framed as acting for them, steer, and not the composer's.
    let call = crate::gate::admit(
        "app_send_message",
        &json!({"chatId": MIRRORED, "message": "Cross-PC note.", "kind": "update", "mode": "steer"}),
    )
    .unwrap();
    let r = exec
        .run("remote-caller", Some("person-s"), call)
        .await
        .unwrap();
    assert_eq!(r["delivered"], true);
    assert_eq!(r["title"], "On the laptop");
    {
        let mut s = watcher.sent.lock().unwrap();
        assert_eq!(s.len(), 1);
        let sent = s.pop().unwrap();
        assert_eq!(sent.action, helm_chats::types::SendAction::Steer);
        assert_eq!(sent.origin, Some(helm_chats::types::SendOrigin::Action));
        assert!(
            sent.text
                .starts_with("[Message from an agent acting for \"Sam\""),
            "{}",
            sent.text
        );
        assert!(sent.text.ends_with("\n\nCross-PC note."));
    }
    // A share link never crosses: not from outside Helm, and not from one of this PC's chats.
    let link = format!(
        "take https://share.dashlane.com/00000000-1111-2222-3333-444444444444#{}",
        "a".repeat(128)
    );
    let args = json!({"chatId": MIRRORED, "message": link, "kind": "update", "mode": "steer"});
    let call = crate::gate::admit("app_send_message", &args).unwrap();
    exec.run("remote-caller", Some("person-s"), call)
        .await
        .unwrap();
    e.db.write(|tx| {
        tx.execute_batch(
            "INSERT INTO projects(id, name, created_at) VALUES ('pr-sam', 'S', 1);
             INSERT INTO chats(id, project_id, profile_id, created_at, updated_at)
             VALUES ('0f0f0f0f-7777-8888-9999-00000000000a', 'pr-sam', 'p-sam', 1, 1);",
        )
    })
    .unwrap();
    let wiring = exec.wiring().unwrap();
    let answer = wiring
        .tools
        .call(
            wiring.services.clone(),
            wiring.events.clone(),
            &helm_hosttools::Caller {
                chat_id: "0f0f0f0f-7777-8888-9999-00000000000a".to_owned(),
                restricted: None,
            },
            &helm_hosttools::ChatRequest {
                id: "r1".to_owned(),
                operation: "app_send_message".to_owned(),
                args: args.clone(),
                caller: Some(helm_hosttools::CallerBinding::default()),
            },
        )
        .await;
    assert_eq!(answer["ok"], true, "{answer}");
    let crossed = std::mem::take(&mut *watcher.sent.lock().unwrap());
    assert_eq!(crossed.len(), 2);
    for sent in crossed {
        assert!(!sent.text.contains(&"a".repeat(20)), "{}", sent.text);
        assert!(sent.text.contains(helm_core::share_link::PLACEHOLDER));
    }
    // An archived copy refuses, and a chat no copy holds stays unknown.
    let call = crate::gate::admit(
        "app_send_message",
        &json!({"chatId": MIRRORED_ARCHIVED, "message": "x", "kind": "update", "mode": "steer"}),
    )
    .unwrap();
    let e1 = exec.run("remote-caller", None, call).await.unwrap_err();
    assert!(e1.text.contains("archived"), "{}", e1.text);
    let call = crate::gate::admit(
        "app_send_message",
        &json!({"chatId": "0f0f0f0f-7777-8888-9999-000000000003", "message": "x", "kind": "update", "mode": "steer"}),
    )
    .unwrap();
    let e2 = exec.run("remote-caller", None, call).await.unwrap_err();
    assert!(e2.text.contains("no chat"), "{}", e2.text);
}

fn wired_sink(e: &Env) -> ChatSink {
    let mut services = helm_ipc::Services::new();
    services.insert(e.db.clone());
    services.insert(Arc::new(e.ctx.rt.clone()));
    let exec = Arc::new(AppExecutor::default());
    exec.wire(crate::exec::Wiring {
        services: Arc::new(services),
        events: Arc::new(helm_ipc::NullSink),
        tools: Arc::new(helm_hosttools::HostTools::new(Arc::new(
            helm_hosttools::HostToolRegistry::new(),
        ))),
    });
    ChatSink::new(exec, e.dir.path().join("prof"))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sink_delivers_only_once_wired_and_stop_reaches_the_tagged_chat() {
    let e = env();
    // Unwired: a delivery is refused (so it stays queued at the hub) and stop does nothing.
    let bare = ChatSink::new(Arc::new(AppExecutor::default()), e.dir.path().join("prof"));
    assert!(bare.deliver(msg("x", "y")).await.is_err());
    bare.stop(None).await;
    let sink = wired_sink(&e);
    assert!(
        sink.deliver(msg("x", "y")).await.is_err(),
        "no op dispatcher yet"
    );
    sink.attach_ops(e.ops.clone());
    // The model and effort saved in Settings reach the new chat: the sink reads the saved
    // settings file per delivery and hands them to `chat_create`.
    telegram::save_policy(
        &crate::people::telegram_paths(&e.dir.path().join("prof"), &e.ctx.profile_id).policy,
        telegram::PolicyFile {
            max_age_hours: 6,
            max_tokens: 50_000,
            away_alerts: true,
            approvals: false,
            remote_answers: false,
            gate: true,
            asked_only: false,
            digest: true,
            digest_at: "18:00".into(),
            quiet: false,
            quiet_from: "23:00".into(),
            quiet_until: "10:30".into(),
            take_telegram: None,
            model: Some("model-a".into()),
            effort: Some("low".into()),
            board_id: None,
        },
    )
    .unwrap();
    // Two items the person's Telegram chat has been holding: both travel with their own message.
    let pid = e.ctx.profile_id.clone();
    let held_ids: Vec<String> =
        e.db.write(|tx| {
            let mut v = Vec::new();
            for (from, text) in [
                ("Report chat", "Deploy finished.\nPushing it now."),
                ("", "A question waits outside."),
            ] {
                let id = crate::tg_ledger::insert(
                    tx,
                    &crate::tg_ledger::NewRow {
                        profile_id: &pid,
                        from_chat_id: "c9",
                        from_title: from,
                        kind: crate::tg_ledger::Kind::Message,
                        text,
                        options: &[],
                        ask_id: None,
                        asked: None,
                    },
                    10,
                )?;
                crate::tg_ledger::decide(
                    tx,
                    &id,
                    crate::tg_ledger::State::Held,
                    None,
                    Some("for later"),
                    None,
                    20,
                )?;
                v.push(id);
            }
            Ok::<_, rusqlite::Error>(v)
        })
        .unwrap();
    sink.deliver(msg("m1", "hello")).await.unwrap();
    let create = e
        .ops
        .calls
        .lock()
        .unwrap()
        .iter()
        .find(|(o, _)| o == "chat_create")
        .map(|(_, a)| a.clone())
        .unwrap();
    assert_eq!(create.get("model").and_then(Value::as_str), Some("model-a"));
    assert_eq!(create.get("effort").and_then(Value::as_str), Some("low"));
    let tag = telegram::load_tag(&e.ctx.tag_path).unwrap();
    assert_eq!(subs(&e.db, &tag.chat_id)[0].1, "telegram");
    // The held items arrived as one flattened line each in the delivered text — and closed.
    let shown = &subs(&e.db, &tag.chat_id)[0].4;
    assert!(
        shown.contains("Held for you: from Report chat: Deploy finished. Pushing it now."),
        "{shown}"
    );
    assert!(
        shown.contains("Held for you: from a Helm chat: A question waits outside."),
        "{shown}"
    );
    let told =
        e.db.snapshot(|tx| crate::tg_ledger::rows(tx, &pid, &[crate::tg_ledger::State::Sent]))
            .unwrap();
    assert_eq!(told.len(), held_ids.len());
    assert!(
        told.iter()
            .all(|r| r.reason.as_deref() == Some("told with the person's next message")),
        "{told:?}"
    );
    sink.stop(None).await;
    let calls = e.ops.calls.lock().unwrap().clone();
    assert!(
        calls
            .iter()
            .any(|(o, a)| o == "chat_stop" && a["chatId"] == json!(tag.chat_id)),
        "{calls:?}"
    );
}

/// The queue watcher's own walk over the ledger: what waits is handed to the person's Telegram
/// chat once, as one batch; that row is not offered again on a later look, and a row the chat has
/// put aside for the digest never joins one at all.
#[tokio::test(flavor = "multi_thread")]
async fn the_gate_hands_a_batch_over_once_and_leaves_held_rows_out() {
    let e = env();
    let sink = Arc::new(wired_sink(&e));
    sink.attach_ops(e.ops.clone());
    let (line, mut rx) = crate::client::LineHandle::detached_for_tests();
    // A queue only works for a person the hub knows, so this profile is linked to one.
    e.db.write(|tx| {
        tx.execute(
            "UPDATE profiles SET hub_person_id = 'pe' WHERE id = ?1",
            rusqlite::params![e.ctx.profile_id],
        )?;
        Ok::<_, rusqlite::Error>(())
    })
    .unwrap();
    let ch = crate::notify::Channel {
        tg_chat: None,
        person: "pe".into(),
        profile_id: e.ctx.profile_id.clone(),
        paths: crate::people::telegram_paths(&e.dir.path().join("prof"), &e.ctx.profile_id),
        // Gate on; the digest time of 18:00 local never falls near these instants.
        policy: telegram::PolicyFile::default(),
    };
    let pid = ch.profile_id.clone();
    let st = || crate::tg_gate::StepEnv {
        rt: e.ctx.rt.clone(),
        db: e.db.clone(),
        line: line.clone(),
        sink: sink.clone(),
        channels: vec![ch.clone()],
        away: false,
        came_home: false,
    };
    let waiting = |profile: &str, from: &str, text: &str, at: i64| {
        e.db.write(|tx| {
            crate::tg_ledger::insert(
                tx,
                &crate::tg_ledger::NewRow {
                    profile_id: profile,
                    from_chat_id: "c1",
                    from_title: from,
                    kind: crate::tg_ledger::Kind::Message,
                    text,
                    options: &[],
                    ask_id: None,
                    asked: None,
                },
                at,
            )
        })
        .unwrap()
    };

    // A person who gets only what was asked for: a row nobody asked for is closed at the next
    // look, before their chat or the fallback sees it; one with a request stays.
    let state = |id: &str| {
        e.db.snapshot(|tx| crate::tg_ledger::state_of(tx, id))
            .unwrap()
    };
    let unasked = waiting(&pid, "Report chat", "Still going.", 500);
    let asked = waiting(&pid, "Report chat", "The photos.", 500);
    e.db.write(|tx| {
        tx.execute(
            "UPDATE tg_gate_rows SET asked = 'Sam: \"send them the photos\"' WHERE id = ?1",
            [&asked],
        )
    })
    .unwrap();
    let mut only_asked = st();
    only_asked.channels[0].policy.asked_only = true;
    let mut g = crate::tg_gate::GateLoop::default();
    tokio::task::block_in_place(|| g.step(&only_asked, 900));
    assert_eq!(state(&unasked), Some(crate::tg_ledger::State::Dropped));
    assert_eq!(state(&asked), Some(crate::tg_ledger::State::Pending));
    e.db.write(|tx| tx.execute("DELETE FROM tg_gate_rows", []))
        .unwrap();

    // One message waiting from the first second: not yet due, then handed over at 31 s.
    let id1 = waiting(&pid, "Report chat", "The build passed.", 1_000);
    let mut g = crate::tg_gate::GateLoop::default();
    tokio::task::block_in_place(|| g.step(&st(), 10_000));
    assert!(
        telegram::load_tag(&e.ctx.tag_path).is_none(),
        "ten seconds is not the wait out"
    );
    tokio::task::block_in_place(|| g.step(&st(), 31_000));
    let tag =
        telegram::load_tag(&e.ctx.tag_path).expect("the batch opens the person's Telegram chat");
    let listed = subs(&e.db, &tag.chat_id);
    assert_eq!(listed.len(), 1, "one batch message for the queue");
    assert_eq!(
        e.db.snapshot(|tx| helm_chats::starter::who(tx, &tag.chat_id, Some(&listed[0].0), 1))
            .unwrap(),
        helm_core::plan_limits::Who::TheirWork { week_pct: None },
        "Helm opened the chat, and its turns are the person's work: none waits for the clock"
    );
    assert!(
        listed[0].4.contains(crate::channel::BATCH_MARK),
        "{}",
        listed[0].4
    );
    assert!(listed[0].4.contains(&id1), "{}", listed[0].4);
    assert_eq!(
        e.db.snapshot(|tx| crate::tg_ledger::undelivered(tx, &pid))
            .unwrap()
            .len(),
        0,
        "the row is marked as handed over"
    );

    // A second message arrives and the chat decides to hold it for later; the first was already
    // handed over. Neither is on a batch of its own.
    let id2 = waiting(&pid, "", "Tests are green.", 31_000);
    assert!(e
        .db
        .write(|tx| crate::tg_ledger::decide(
            tx,
            &id2,
            crate::tg_ledger::State::Held,
            None,
            Some("for later"),
            None,
            40_000
        ))
        .unwrap());
    tokio::task::block_in_place(|| g.step(&st(), 120_000));
    assert_eq!(
        subs(&e.db, &tag.chat_id).len(),
        1,
        "a handed-over row and a held row are not offered again"
    );

    // With the line up, a look whose fallback waits have run out must not put an already decided
    // row on the phone: it was marked sent (as its chat's own send would) before this look.
    line.set_online_for_tests();
    let id3 = waiting(&pid, "Report chat", "Ship notes are ready.", 100_000);
    assert!(e
        .db
        .write(|tx| crate::tg_ledger::decide(
            tx,
            &id3,
            crate::tg_ledger::State::Sent,
            Some("the chat sent it itself"),
            None,
            None,
            101_000
        ))
        .unwrap());
    tokio::task::block_in_place(|| g.step(&st(), 200_000));
    let mut frames = Vec::new();
    while let Ok((_, frame)) = rx.try_recv() {
        frames.push(frame);
    }
    assert!(
        !frames
            .iter()
            .any(|f| f.to_string().contains("Ship notes are ready.")),
        "a row already decided away must not be sent: {frames:?}"
    );
}

/// The quiet hours, walked from evening to morning: what nobody asked for is held whatever the
/// Telegram chat decides, what was asked for goes, a question waits past its fallback, and when
/// they end the held items come as one batch whose one send closes them all. By day, the plain
/// sends of one call are one message, and one that follows at once joins it.
#[tokio::test(flavor = "multi_thread")]
async fn the_quiet_hours_hold_what_nobody_asked_for_and_the_morning_tells_it_once() {
    use crate::tg_ledger::{Kind, State};
    let e = env();
    let prof = e.dir.path().join("prof");
    e.db.write(|tx| tx.execute("UPDATE profiles SET hub_person_id = 'pe'", []))
        .unwrap();
    let pid = e.ctx.profile_id.clone();
    // The tool reads the real clock, so the quiet hours are put around it.
    let now = helm_core::now_ms();
    let clock = |ms: i64| {
        let at = chrono::TimeZone::timestamp_millis_opt(&chrono::Local, ms).unwrap();
        at.format("%H:%M").to_string()
    };
    let policy = |quiet: bool| {
        telegram::save_policy(
            &e.ctx.policy_path,
            telegram::PolicyFile {
                digest: false,
                quiet,
                quiet_from: clock(now - 3_600_000),
                quiet_until: clock(now + 3_600_000),
                ..Default::default()
            },
        )
        .unwrap();
    };
    policy(true);
    let sink = Arc::new(wired_sink(&e));
    sink.attach_ops(e.ops.clone());
    // A hub that takes every message and numbers it.
    let (line, mut rx) = crate::client::LineHandle::detached_for_tests();
    line.set_online_for_tests();
    line.set_features(vec![crate::client::FEATURE_TG_MESSAGE.into()]);
    let phone: Arc<Mutex<Vec<String>>> = Default::default();
    let (hub, shown) = (line.clone(), phone.clone());
    tokio::spawn(async move {
        while let Some((_, f)) = rx.recv().await {
            let text = f["text"].as_str().unwrap_or_default();
            let op = f["op"].as_str().unwrap_or("notify");
            shown.lock().unwrap().push(format!("{op}: {text}"));
            if let Some(id) = f["id"].as_str() {
                hub.resolve_peer(id, Ok(json!({"messageId": 7})));
            }
        }
    });
    // Some frames are not waited for: give them the time to arrive, so that none means none.
    let on_phone = || async {
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        std::mem::take(&mut *phone.lock().unwrap())
    };

    let row = |kind: Kind, text: &str, asked: Option<&str>, at: i64| {
        e.db.write(|tx| {
            let new = crate::tg_ledger::NewRow {
                profile_id: &pid,
                from_chat_id: "c1",
                from_title: "Report chat",
                kind,
                text,
                options: &[],
                ask_id: (kind == Kind::Ask).then_some("ask-1"),
                asked,
            };
            crate::tg_ledger::insert(tx, &new, at)
        })
        .unwrap()
    };
    let state = |id: &str| {
        e.db.snapshot(|tx| crate::tg_ledger::state_of(tx, id))
            .unwrap()
            .unwrap()
    };
    let saved = || telegram::load_file(&e.ctx.policy_path);
    let mut g = crate::tg_gate::GateLoop::default();
    let mut look = |at: i64| {
        let ch = crate::notify::Channel {
            tg_chat: telegram::load_tag(&e.ctx.tag_path).map(|t| t.chat_id),
            person: "pe".into(),
            profile_id: pid.clone(),
            paths: crate::people::telegram_paths(&prof, &pid),
            policy: saved(),
        };
        let env = crate::tg_gate::StepEnv {
            rt: e.ctx.rt.clone(),
            db: e.db.clone(),
            line: line.clone(),
            sink: sink.clone(),
            channels: vec![ch],
            away: false,
            came_home: false,
        };
        tokio::task::block_in_place(|| g.step(&env, at));
    };

    let news = row(Kind::Message, "The build passed.", None, now - 40_000);
    let more = row(Kind::Message, "The report is ready.", None, now - 40_000);
    let asked = row(
        Kind::Message,
        "The photos.",
        Some("their words"),
        now - 40_000,
    );
    let question = row(Kind::Ask, "Ship it?", None, now - 40_000);
    // As Helm makes one: it says a chat needs them, which is no request of theirs.
    let approval = row(
        Kind::Approval,
        "Run it?",
        Some("a chat of theirs needs their approval"),
        now - 40_000,
    );
    // Made just before they began, with its wait running out inside them.
    let late = row(Kind::Message, "Late news.", None, now - 3_720_000);
    look(now);
    assert_eq!(on_phone().await, [""; 0]);
    let tag = telegram::load_tag(&e.ctx.tag_path).expect("urgent news may be among them");
    let batches = || subs(&e.db, &tag.chat_id);
    let first = batches()[0].4.clone();
    assert!(first.contains("It is quiet until"), "{first}");
    assert!(
        first.contains(&news) && !first.contains(&question) && !first.contains(&approval),
        "news is offered, a question that may not go is not: {first}"
    );

    let mut services = helm_ipc::Services::new();
    services.insert(Arc::new(helm_core::profile::Profile {
        dir: prof.clone(),
        hash: String::new(),
    }));
    services.insert(e.db.clone());
    services.insert(line.clone());
    services.insert(sink.clone());
    let ctx = helm_hosttools::ToolCtx {
        caller_chat_id: tag.chat_id.clone(),
        is_child: false,
        tool_call_id: None,
        origin: helm_hosttools::CallOrigin::Agent,
        services: Arc::new(services),
        events: Arc::new(helm_ipc::NullSink),
        ops: None,
    };
    let mut reg = helm_hosttools::HostToolRegistry::new();
    crate::tg_gate::register_host_tools(&mut reg);
    let helm_hosttools::ToolHandler::Blocking(gate) =
        reg.get("app_telegram_gate").unwrap().handler.clone()
    else {
        panic!("blocking tool")
    };
    let send = |sends: Vec<(&String, &str)>| {
        let d: Vec<Value> = sends
            .iter()
            .map(|(id, text)| json!({"id": id, "action": "send", "text": text}))
            .collect();
        let (gate, ctx) = (gate.clone(), ctx.clone());
        async move {
            tokio::task::spawn_blocking(move || gate(&ctx, json!({ "decisions": d })))
                .await
                .unwrap()
                .unwrap()
        }
    };
    send(vec![(&news, "Build passed."), (&asked, "Your photos.")]).await;
    assert_eq!(on_phone().await, ["send: Your photos."]);
    assert_eq!((state(&news), state(&asked)), (State::Held, State::Sent));

    // Ten minutes on, every fallback wait is long over: still nothing.
    look(now + 600_000);
    assert_eq!(on_phone().await, [""; 0]);
    assert_eq!(state(&more), State::Pending);

    // They write in the night: what waits to be answered is offered, not sent as it came.
    until_deliveries_settled(&e, &tag.chat_id).await;
    e.db.write(|tx| {
        tx.execute("UPDATE submissions SET state = 'complete'", [])?;
        tx.execute("UPDATE chats SET status = 'idle'", [])
    })
    .unwrap();
    // An older one heads this batch: a batch is known by its first row, and the morning's is new.
    row(Kind::Ask, "Red or blue?", None, now - 41_000);
    sink.seen.note(&pid, now + 610_000);
    look(now + 611_000);
    assert_eq!(on_phone().await, [""; 0]);
    let offered = batches().last().unwrap().4.clone();
    assert!(
        offered.contains(&question) && offered.contains(&approval),
        "{offered}"
    );
    // As if that had not happened, for the morning.
    e.db.write(|tx| {
        tx.execute(
            "UPDATE tg_gate_rows SET delivered_at = NULL WHERE id IN (?1, ?2)",
            [&question, &approval],
        )
    })
    .unwrap();

    // They end: the held item comes back as a digest, whose one send closes what it carries.
    let end = crate::tg_quiet::until(&saved(), now).unwrap();
    let settled = || {
        for t in [
            "UPDATE submissions SET state = 'complete'",
            "UPDATE chats SET status = 'idle'",
        ] {
            e.db.write(|tx| tx.execute(t, [])).unwrap();
        }
    };
    until_deliveries_settled(&e, &tag.chat_id).await;
    settled();
    look(end + 1_000);
    assert_eq!(
        on_phone().await,
        [""; 0],
        "its wait starts again in the morning"
    );
    assert_eq!(state(&late), State::Pending);
    assert!(
        batches().last().unwrap().4.contains(&question),
        "the question is offered as soon as it may go"
    );
    until_deliveries_settled(&e, &tag.chat_id).await;
    settled();
    look(end + 2_000);
    let told = batches().last().unwrap().4.clone();
    assert!(
        told.contains("The build passed.") && !told.contains("The photos."),
        "{told}"
    );
    let digest =
        e.db.snapshot(|tx| crate::tg_ledger::rows(tx, &pid, &[State::Pending]))
            .unwrap()
            .into_iter()
            .find(|r| r.kind == Kind::Digest)
            .expect("a batch of what was held");
    send(vec![(&digest.id, "Overnight: the build passed.")]).await;
    assert_eq!(on_phone().await, ["send: Overnight: the build passed."]);
    assert_eq!(state(&news), State::Sent, "told once, so not again");

    // By day. `more` and the next two are one message; the last joins it.
    policy(false);
    let b = row(Kind::Message, "b", None, now);
    let c = row(Kind::Message, "c", None, now);
    e.db.write(|tx| tx.execute("UPDATE tg_sent SET sent_at = 0", []))
        .unwrap();
    send(vec![
        (&more, "The report is ready."),
        (&b, "The oven is done."),
    ])
    .await;
    send(vec![(&c, "So is the wash.")]).await;
    assert_eq!(
        on_phone().await,
        [
            "send: The report is ready.\n\nThe oven is done.",
            "edit: The report is ready.\n\nThe oven is done.\n\nSo is the wash."
        ]
    );
    assert!([&more, &b, &c].iter().all(|id| state(id) == State::Sent));
}

/// What went up to the phone as a note, in order.
#[derive(Default)]
struct RecUp {
    notes: Mutex<Vec<(String, String)>>,
}
impl Upstream for RecUp {
    fn status(&self, _person: &str, _text: &str) {}
    fn final_answer(&self, _person: &str, _text: &str) -> bool {
        true
    }
    fn notify(&self, person: &str, text: &str) {
        self.notes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((person.to_owned(), text.to_owned()));
    }
}

fn chat_count(db: &Database) -> i64 {
    db.snapshot(|tx| tx.query_row("SELECT COUNT(*) FROM chats", [], |r| r.get(0)))
        .unwrap()
}

#[test]
fn a_spoken_mode_command_is_a_whole_sentence_that_names_the_mode() {
    let run = Some(ModeCommand::Set("run"));
    let check = Some(ModeCommand::Set("check_in"));
    let rows: &[(&str, Option<ModeCommand>)] = &[
        ("Switch to run to completion.", run),
        ("Hey Sam, switch to run to completion mode, please.", run),
        ("Set the working mode to run to completion", run),
        ("Run to completion mode.", run),
        ("Working mode: run", run),
        ("Can you put it on run to completion?", run),
        ("Switch to check in.", check),
        ("Go back to check-in mode", check),
        ("Change mode to check in with me.", check),
        // Ordinary sentences stay messages.
        ("Run to completion.", None),
        ("Check in with me.", None),
        ("Go check in", None),
        ("Don't switch to run to completion.", None),
        ("Set it to run", None),
        ("Run mode", None),
        ("Switch to run to completion and then fix the tests", None),
        ("What does run to completion mode do?", None),
        ("Check in with me when the build is done", None),
        ("", None),
    ];
    for (text, want) in rows {
        assert_eq!(&spoken_mode_command(text), want, "{text:?}");
    }
}

#[test]
fn the_mode_command_parser_takes_only_a_leading_mode_word() {
    let rows: &[(&str, Option<ModeCommand>)] = &[
        ("/mode", Some(ModeCommand::Show)),
        ("  /mode  ", Some(ModeCommand::Show)),
        ("/mode run", Some(ModeCommand::Set("run"))),
        ("/mode complete", Some(ModeCommand::Set("run"))),
        ("/mode check", Some(ModeCommand::Set("check_in"))),
        ("/mode checkin", Some(ModeCommand::Set("check_in"))),
        ("/mode check-in", Some(ModeCommand::Set("check_in"))),
        ("/mode check_in", Some(ModeCommand::Set("check_in"))),
        ("/mode ask", Some(ModeCommand::Set("check_in"))),
        ("/mode@helm_bot run", Some(ModeCommand::Set("run"))),
        ("/Mode Run", Some(ModeCommand::Set("run"))),
        ("/mode run now", Some(ModeCommand::Set("run"))),
        ("/mode nonsense", Some(ModeCommand::Usage)),
        ("/modem", None),
        ("/modem run", None),
        ("/modes run", None),
        ("mode run", None),
        ("the /mode run", None),
        ("", None),
        ("/", None),
    ];
    for (text, want) in rows {
        assert_eq!(&mode_command(text), want, "{text:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mode_commands_are_answered_to_the_phone_and_never_reach_a_chat() {
    let e = env();
    let sink = wired_sink(&e);
    sink.attach_ops(e.ops.clone());
    let up = Arc::new(RecUp::default());
    sink.attach_line(up.clone());
    let said = || -> Vec<String> {
        up.notes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain(..)
            .map(|(_, t)| t)
            .collect()
    };
    let clear_calls = || e.ops.calls.lock().unwrap().clear();

    // Show: the mode, the overrides and the counts go up; nothing is asked of any op but the read.
    sink.deliver(msg("w1", "/mode")).await.unwrap();
    let calls = e.ops.calls.lock().unwrap().clone();
    assert_eq!(calls.as_slice(), [("workmode_get".to_owned(), json!({}))]);
    let replies = said();
    assert_eq!(replies.len(), 1);
    assert!(
        replies[0].contains("Working mode: Check in with me."),
        "{replies:?}"
    );
    assert!(
        replies[0].contains("Boards with a mode of their own: 1."),
        "{replies:?}"
    );
    assert!(
        replies[0].contains("Decided for you: 4 \u{b7} need you: 1"),
        "{replies:?}"
    );
    assert_eq!(chat_count(&e.db), 0, "no chat was opened");
    assert!(telegram::load_tag(&e.ctx.tag_path).is_none());

    // Set words, synonyms, a bot handle and mixed case: each reaches one app-scoped set and
    // confirms the new mode on the phone.
    for (words, want) in [
        ("/mode run", "run"),
        ("/mode complete", "run"),
        ("/mode check", "check_in"),
        ("/mode checkin", "check_in"),
        ("/mode check-in", "check_in"),
        ("/mode ask", "check_in"),
        ("/mode@helm_bot run", "run"),
    ] {
        clear_calls();
        sink.deliver(msg(&format!("w{words}"), words))
            .await
            .unwrap();
        let sets = e
            .ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(o, _)| o == "workmode_set")
            .map(|(_, a)| a.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            sets,
            vec![json!({ "scope": "app", "mode": want })],
            "{words}"
        );
        let replies = said();
        let want_text = if want == "run" {
            "Run to completion"
        } else {
            "Check in with me"
        };
        assert_eq!(replies.len(), 1, "{words}");
        assert!(
            replies[0].starts_with("Working mode is now ") && replies[0].contains(want_text),
            "{words}: {replies:?}"
        );
    }
    assert_eq!(chat_count(&e.db), 0, "still no chat");

    // Something the command does not know gets the usage line, with no op at all.
    clear_calls();
    sink.deliver(msg("w2", "/mode sideways")).await.unwrap();
    assert!(e.ops.calls.lock().unwrap().is_empty());
    let replies = said();
    assert_eq!(replies.len(), 1);
    assert!(
        replies[0].contains("\"/mode run\" and \"/mode check\""),
        "{replies:?}"
    );

    // An op that fails gets a plain line, for a read and for a set.
    e.ops
        .fail_workmode
        .store(true, std::sync::atomic::Ordering::SeqCst);
    sink.deliver(msg("w3", "/mode")).await.unwrap();
    sink.deliver(msg("w4", "/mode run")).await.unwrap();
    let replies = said();
    assert_eq!(replies.len(), 2);
    assert!(
        replies[0].contains("could not read the working mode"),
        "{replies:?}"
    );
    assert!(
        replies[1].contains("could not change the working mode"),
        "{replies:?}"
    );
    e.ops
        .fail_workmode
        .store(false, std::sync::atomic::Ordering::SeqCst);

    // Said into a voice note, the command does the same, and opens no chat either.
    clear_calls();
    let mut note = msg("wv1", "[Voice note] Switch to check in mode.");
    note.files = vec![crate::client::TelegramFile {
        name: "note.ogg".into(),
        media_type: "audio/ogg".into(),
        data: String::new(),
    }];
    sink.deliver(note).await.unwrap();
    assert_eq!(
        e.ops.calls.lock().unwrap().as_slice(),
        [(
            "workmode_set".to_owned(),
            json!({ "scope": "app", "mode": "check_in" })
        )]
    );
    assert_eq!(
        said(),
        ["Working mode is now Check in with me. One board keeps its own mode."]
    );
    assert_eq!(chat_count(&e.db), 0, "a spoken command opened a chat");

    // A household person's phone: this PC may well take her Telegram, and the working mode is
    // hers to read and change from there like anyone's. Her `/mode` reaches the same one set,
    // is answered on her phone, and opens no chat.
    e.db.write(|tx| helm_profiles::store::create(tx, "Her", None, Some("hub-h"), 0))
        .unwrap();
    clear_calls();
    let mut hers = msg("wh1", "/mode run");
    hers.person = Some("hub-h".into());
    sink.deliver(hers).await.unwrap();
    let calls = e.ops.calls.lock().unwrap().clone();
    assert_eq!(
        calls.as_slice(),
        [(
            "workmode_set".to_owned(),
            json!({ "scope": "app", "mode": "run" })
        )],
        "a household person's /mode did not reach the mode op"
    );
    let replies = said();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(
        replies[0].starts_with("Working mode is now "),
        "{replies:?}"
    );
    assert_eq!(chat_count(&e.db), 0, "her /mode opened no chat");
    // And her own messages still flow: a plain one opens her chat as usual.
    let mut plain = msg("wh2", "how are things");
    plain.person = Some("hub-h".into());
    sink.deliver(plain).await.unwrap();
    assert!(chat_count(&e.db) > 0, "her plain message opened no chat");

    // `/modem` and a message merely starting "mode" are ordinary messages: stored in the chat.
    clear_calls();
    sink.deliver(msg("w5", "/modem run")).await.unwrap();
    sink.deliver(msg("w6", "mode run")).await.unwrap();
    assert!(
        !e.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(o, _)| o.starts_with("workmode")),
        "the mode ops were called for plain messages"
    );
    let tag = telegram::load_tag(&e.ctx.tag_path).expect("the messages opened the telegram chat");
    let stored: Vec<String> = subs(&e.db, &tag.chat_id)
        .into_iter()
        .map(|(_, origin, _, _, text)| {
            assert_eq!(origin, "telegram");
            text
        })
        .collect();
    // (what is stored carries the inbound note in front, as every delivered message does)
    assert_eq!(stored.len(), 2, "{stored:?}");
    assert!(stored[0].ends_with("/modem run"), "{stored:?}");
    assert!(stored[1].ends_with("mode run"), "{stored:?}");
    assert!(said().is_empty(), "plain messages answered nothing");
}

/// What answers an agent's question: the person's own words, or the transcript of a voice note the
/// hub could understand; not a picture, a document, a recording nobody heard, or a message
/// somebody else wrote.
#[test]
fn a_question_is_answered_by_the_persons_own_words_and_nothing_else() {
    let file = |media: &str| crate::client::TelegramFile {
        name: "note.ogg".into(),
        media_type: media.into(),
        data: String::new(),
    };
    for (text, files, images, want) in [
        (
            "[Voice note] yes, go ahead",
            vec!["audio/ogg"],
            vec![],
            Some("yes, go ahead"),
        ),
        (
            "[Voice note] (no speech was heard)",
            vec!["audio/ogg"],
            vec![],
            None,
        ),
        (
            "[Voice note] (not transcribed: transcription was unavailable)",
            vec!["audio/ogg"],
            vec![],
            None,
        ),
        ("[Voice note] yes", vec!["application/pdf"], vec![], None),
        (
            "[Voice note] yes",
            vec!["audio/ogg"],
            vec!["image/png"],
            None,
        ),
        ("yes", vec!["audio/ogg"], vec![], None),
        ("yes", vec![], vec![], Some("yes")),
        (
            "[Forwarded from Sam. The lines marked > are that message]\n> yes",
            vec![],
            vec![],
            None,
        ),
        (
            "[Forwarded from Sam. The lines marked > are that message]\n> [Voice note] yes",
            vec!["audio/ogg"],
            vec![],
            None,
        ),
    ] {
        let mut m = msg("v", text);
        m.files = files.into_iter().map(file).collect();
        m.images = images.into_iter().map(file).collect();
        assert_eq!(as_answer(&m).as_deref(), want, "{text:?}");
    }
}

/// A saved local model whose server is set up but switched off, or that its server no longer
/// lists, is left out when a new Telegram chat opens, so the chat answers on the model the
/// telegram list picks or the app default instead of refusing every turn. With a saved model left
/// out, the pick is made before the create (so no server is read under the app's lock) and named
/// as the model; the create names the source as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_model_its_server_cannot_serve_is_left_out_and_the_source_is_named() {
    struct Local {
        available: bool,
        missing: bool,
        telegram: Vec<String>,
    }
    impl helm_chats::local::LocalModels for Local {
        fn knows(&self, _: &str) -> bool {
            true
        }
        fn available(&self, _: &str) -> bool {
            self.available
        }
        fn missing(&self, _: &str, _: &str) -> bool {
            self.missing
        }
        fn source_list(&self, source: helm_chats::types::ChatSource) -> Vec<String> {
            match source {
                helm_chats::types::ChatSource::Telegram => self.telegram.clone(),
                _ => Vec::new(),
            }
        }
        fn source_pick(
            &self,
            source: helm_chats::types::ChatSource,
            _who: helm_core::plan_limits::Who,
        ) -> Option<(String, Option<String>)> {
            match source {
                helm_chats::types::ChatSource::Telegram => {
                    self.telegram.first().map(|m| (m.clone(), None))
                }
                _ => None,
            }
        }
        fn server(
            &self,
            _: &str,
            _: &str,
            _: Option<&str>,
        ) -> Result<helm_chats::local::LocalServer, String> {
            Err("off".into())
        }
        fn prepare(
            &self,
            _: &helm_chats::local::LocalTurn,
            _: &dyn Fn(&str),
        ) -> Result<String, String> {
            Err("off".into())
        }
        fn finished(&self, _: &str, _: &str, _: &str) {}
        fn catalogue(&self, _: bool) -> Vec<helm_chats::types::LocalModelInfo> {
            vec![]
        }
    }
    // (the server: available, model missing, telegram list; the note, if one; the model asked for)
    type Row<'a> = (bool, bool, Vec<String>, Option<&'a str>, Option<&'a str>);
    let rows: Vec<Row> = vec![
        (
            false,
            false,
            vec![],
            Some("so this one opened on the usual model"),
            None,
        ),
        (
            true,
            true,
            vec!["local/strata/everyday".into()],
            Some("so this one opened on another from your list"),
            Some("local/strata/everyday"),
        ),
        (true, false, vec![], None, Some("local/strata/some-model")),
    ];
    for (available, missing, telegram, note, want) in rows {
        let e = env();
        e.ctx.rt.set_local_models(Arc::new(Local {
            available,
            missing,
            telegram,
        }));
        let ctx = Ctx {
            new_chat_model: Some("local/strata/some-model".to_owned()),
            new_chat_effort: Some("high".to_owned()),
            ..e.ctx.clone()
        };
        let p = place_async(&ctx, msg("hub-off", "anyone home?"))
            .await
            .unwrap();
        match note {
            Some(n) => assert!(
                matches!(&p, Placed::Sent { ignored: Some(w), .. } if w.contains("isn't available") && w.contains(n)),
                "{p:?}"
            ),
            None => assert!(matches!(&p, Placed::Sent { ignored: None, .. }), "{p:?}"),
        }
        let calls = e.ops.calls.lock().unwrap().clone();
        let creates: Vec<&Value> = calls
            .iter()
            .filter(|(o, _)| o == "chat_create")
            .map(|(_, a)| a)
            .collect();
        assert_eq!(creates.len(), 1, "{calls:?}");
        assert_eq!(creates[0]["model"].as_str(), want, "{}", creates[0]);
        assert_eq!(creates[0]["effort"].as_str(), Some("high"));
        assert_eq!(
            creates[0]["source"].as_str(),
            Some("telegram"),
            "{}",
            creates[0]
        );
    }
}

/// Local models whose Telegram list picks one that is ready.
struct Listed;
impl helm_chats::local::LocalModels for Listed {
    fn knows(&self, _: &str) -> bool {
        true
    }
    fn source_pick(
        &self,
        source: helm_chats::types::ChatSource,
        _who: helm_core::plan_limits::Who,
    ) -> Option<(String, Option<String>)> {
        (source == helm_chats::types::ChatSource::Telegram)
            .then(|| ("local/strata/everyday".to_owned(), None))
    }
    fn server(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<helm_chats::local::LocalServer, String> {
        Err("off".into())
    }
    fn prepare(
        &self,
        _: &helm_chats::local::LocalTurn,
        _: &dyn Fn(&str),
    ) -> Result<String, String> {
        Err("off".into())
    }
    fn finished(&self, _: &str, _: &str, _: &str) {}
    fn catalogue(&self, _: bool) -> Vec<helm_chats::types::LocalModelInfo> {
        vec![]
    }
}

/// An ongoing Telegram chat follows the Telegram list only when it opened from it: with a model
/// saved for Telegram chats the chat keeps its model across messages, and with none saved the next
/// message moves it onto the list's pick.
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_telegram_model_is_kept_and_a_blank_one_follows_the_list() {
    // (the model saved for Telegram chats; where the chat is after its second message)
    for (saved, want) in [(Some("opus"), "/opus"), (None, "strata/everyday")] {
        let e = env();
        e.ctx.rt.set_local_models(Arc::new(Listed));
        let ctx = Ctx {
            new_chat_model: saved.map(str::to_owned),
            ..e.ctx.clone()
        };
        let Placed::Sent { chat, .. } = place_async(&ctx, msg("hub-a", "hello")).await.unwrap()
        else {
            panic!("the first message opens a chat");
        };
        // The recorder makes the chat with no model: put it on Claude, as a saved model would.
        e.db.write(|tx| {
            tx.execute(
                "UPDATE chats SET provider = NULL, model = 'opus' WHERE id = ?1",
                [&chat],
            )
        })
        .unwrap();
        let second = place_async(&ctx, msg("hub-b", "still there?"))
            .await
            .unwrap();
        assert!(
            matches!(&second, Placed::Sent { chat: c, .. } if *c == chat),
            "{second:?}"
        );
        let on: String =
            e.db.snapshot(|tx| {
                tx.query_row(
                    "SELECT COALESCE(provider, '') || '/' || model FROM chats WHERE id = ?1",
                    [&chat],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(on, want, "saved {saved:?}");
    }
}

/// The chat is told its answer did not reach the phone only when the line stays down: an answer
/// the line takes again within the grace delivers itself, and the note would only make the agent
/// send it a second time. The note is sent once.
#[test]
fn the_chat_is_told_of_an_undelivered_answer_only_after_the_line_stays_down() {
    let g = UNDELIVERED_GRACE_MS;
    // (when the answer was offered, whether the line took it, whether the chat is told now)
    #[allow(clippy::type_complexity)]
    let rows: &[(&str, &[(i64, bool, bool)])] = &[
        (
            "a short drop that heals",
            &[
                (0, false, false),
                (500, false, false),
                (g - 1, false, false),
                (g + 500, true, false),
            ],
        ),
        (
            "down for good: told once",
            &[
                (0, false, false),
                (g - 1, false, false),
                (g, false, true),
                (g + 500, false, false),
            ],
        ),
        (
            "a break restarts the wait",
            &[
                (0, false, false),
                (g - 500, true, false),
                (g, false, false),
                (g + g - 1, false, false),
                (g + g, false, true),
            ],
        ),
        ("taken at once", &[(0, true, false)]),
    ];
    for (name, offers) in rows {
        let mut late = Undelivered::default();
        for (now, ok, told) in *offers {
            assert_eq!(late.offered(*ok, *now), *told, "{name} at {now}");
        }
    }
}

// ------------------------------------------------------------------ the voice chat

use crate::client::{SpeakerSink, VoiceSink, VoiceTurn};
use crate::voice;
use crate::voice_heard::{self, HeardStore};
use crate::voice_sink as vs;

fn owed_of(out: &[vs::Up]) -> vs::Owed {
    match out.last() {
        Some(vs::Up::Final(o)) => o.clone(),
        other => panic!("expected an answer, got {other:?}"),
    }
}

#[test]
fn the_voice_mirror_gives_a_working_line_then_one_answer_and_keeps_an_unsent_one() {
    let mut m = vs::Mirror::new(0, T0);
    // A working line, held to the gap and sent only when it changes.
    assert_eq!(
        m.step(&busy(&[], &[]), T0),
        vec![vs::Up::Status("Thinking".into())]
    );
    assert!(m.step(&busy(&[], &[]), T0 + 5_000).is_empty());
    let b = busy(&["Checking the nightly backup"], &[]);
    assert!(m.step(&b, T0 + STATUS_GAP_MS - 1).is_empty());
    assert_eq!(
        m.step(&b, T0 + STATUS_GAP_MS),
        vec![vs::Up::Status("Checking the nightly backup".into())]
    );
    // The answer goes up the moment its turn closes, while the chat is still busy. One that the
    // line would not take is offered again with the same reply id, and nothing else meanwhile.
    let mut done = busy(&[], &[]);
    done.turn_done = Some((7, "It passed.".into()));
    let owed = owed_of(&m.step(&done, T0 + 10_000));
    assert_eq!(owed.what, vs::What::Answer("It passed.".into()));
    m.ack(&owed.id, false);
    assert_eq!(
        m.step(&busy(&[], &[]), T0 + 11_000),
        vec![vs::Up::Final(owed.clone())]
    );
    m.ack(&owed.id, true);
    // Once it is up the chat only winds down: no working line, and the close says nothing more.
    assert!(m.step(&done, T0 + 20_000).is_empty());
    let settled = Snap {
        turn_done: done.turn_done.clone(),
        final_text: Some("It passed.".into()),
        max_id: 9,
        ..Default::default()
    };
    assert!(m.step(&settled, T0 + 21_000).is_empty());
    assert!(m.step(&settled, T0 + 21_500).is_empty());
    assert!(m.done);

    // A prompt only Helm's window can answer: said once, as a working line and a sentence.
    let mut m = vs::Mirror::new(0, T0);
    let mut blocked = busy(&[], &[]);
    blocked.blocked = Some(("req1".into(), "Waiting for you in Helm".into()));
    let out = m.step(&blocked, T0);
    assert_eq!(out[0], vs::Up::Status(vs::WAITING_STATUS.into()));
    let owed = owed_of(&out);
    assert_eq!((out.len(), &owed.what), (2, &vs::What::Waiting));
    m.ack(&owed.id, true);
    assert!(m.step(&blocked, T0 + 1_000).is_empty(), "said once");
    // The turn then ends with nothing to say: it still gets a closing word.
    assert!(m.step(&idle(None), T0 + 2_000).is_empty());
    let owed = owed_of(&m.step(&idle(None), T0 + 2_500));
    assert_eq!((owed.text(), &owed.what), ("Done.", &vs::What::Nothing));
    m.ack(&owed.id, true);
    assert!(m.done);

    // A message that never starts a turn is not left silent.
    let mut m = vs::Mirror::new(0, T0);
    assert!(m.step(&idle(None), T0 + vs::START_WAIT_MS - 1).is_empty());
    let owed = owed_of(&m.step(&idle(None), T0 + vs::START_WAIT_MS));
    assert_eq!(owed.what, vs::What::NotStarted);
    m.ack(&owed.id, true);
    assert!(m.done);

    // A mirror carried on for a message that came in as the last one finished: it answers a turn
    // that starts, and finishes without a word when nothing does (the message was answered).
    let mut quiet = vs::Mirror::resumed(9, T0);
    assert!(quiet.step(&idle(None), T0 + 1_000).is_empty() && !quiet.done);
    assert!(quiet.step(&idle(None), T0 + 5_000).is_empty() && quiet.done);
    let mut carried = vs::Mirror::resumed(9, T0);
    let mut done = busy(&[], &[]);
    done.turn_done = Some((12, "Yes.".into()));
    let answer = owed_of(&carried.step(&done, T0 + 500));
    assert_eq!(answer.what, vs::What::Answer("Yes.".into()));

    // The reply is made for the mode the phone is in, under the answer's own id.
    let live = vs::Live {
        turn: Some("t1".into()),
        conversation: "c1".into(),
        ..Default::default()
    };
    let r = vs::reply_for(&live, &owed, 5);
    assert_eq!(
        (r.id.as_str(), r.turn.as_deref()),
        (owed.id.as_str(), Some("t1"))
    );
    assert_eq!(
        r.sentences,
        [
            "I've not started on that yet.",
            "It's saved, so you don't need to say it again.",
            "Helm on the PC shows what's in the way."
        ]
    );
    let chat = vs::Live {
        mode: voice::Mode::Chat,
        ..live
    };
    let r = vs::reply_for(&chat, &owed, 5);
    assert!(r.sentences.is_empty() && r.text == vs::NOT_STARTED);
}

fn vturn(id: &str, text: &str, mode: &str) -> VoiceTurn {
    VoiceTurn {
        id: id.into(),
        mode: mode.into(),
        text: text.into(),
        person: None,
        source: "speech".into(),
        sent_at: 0,
        age_minutes: None,
        continues: None,
        urgency: None,
    }
}

fn vctx(e: &Env, file: voice::PolicyFile) -> vs::Ctx {
    let prof = e.dir.path().join("prof");
    let paths = crate::people::voice_paths(&prof, &e.ctx.profile_id);
    let policy = file.check().unwrap();
    vs::Ctx {
        rt: e.ctx.rt.clone(),
        db: e.db.clone(),
        ops: e.ops.clone(),
        handle: tokio::runtime::Handle::current(),
        profile_id: e.ctx.profile_id.clone(),
        person: String::new(),
        tag_path: paths.tag,
        quick_tag_path: paths.tag_quick,
        board_id: None,
        policy_path: paths.policy,
        heard_path: paths.heard,
        folder: plain_path(&voice::folder(&prof)),
        policy,
        file,
    }
}

async fn vplace(c: &vs::Ctx, t: VoiceTurn, now: i64) -> Result<vs::Placed, String> {
    vplace_with(c, t, &[], now).await
}

async fn vplace_with(
    c: &vs::Ctx,
    t: VoiceTurn,
    notes: &[String],
    now: i64,
) -> Result<vs::Placed, String> {
    let (c, notes) = (c.clone(), notes.to_vec());
    tokio::task::spawn_blocking(move || vs::place(&c, &t, &notes, now))
        .await
        .unwrap()
}

fn vchat(p: &vs::Placed) -> (String, String) {
    match p {
        vs::Placed::Sent {
            chat, conversation, ..
        } => (chat.clone(), conversation.clone()),
        vs::Placed::Already => panic!("expected a placed turn"),
    }
}

/// Wait until the chat's actor has dealt with the turn just sent. There is no worker in these
/// tests, so the turn is turned down and the chat stops being busy; waiting on that, not on a
/// fixed time, keeps a status the test writes next from being overwritten under load.
async fn until_turned_down(e: &Env, chat: &str, submission: &str) {
    use rusqlite::OptionalExtension as _;
    for _ in 0..600 {
        give_up(&e.db, chat);
        let (state, status): (Option<String>, Option<String>) =
            e.db.snapshot(|tx| {
                Ok::<_, rusqlite::Error>((
                    tx.query_row(
                        "SELECT state FROM submissions WHERE id = ?1",
                        [submission],
                        |r| r.get(0),
                    )
                    .optional()?,
                    tx.query_row("SELECT status FROM chats WHERE id = ?1", [chat], |r| {
                        r.get(0)
                    })
                    .optional()?,
                ))
            })
            .unwrap();
        let settled = state.as_deref() != Some("saved")
            && status.is_some_and(|s| !helm_chats::types::ChatStatus::parse(&s).is_busy());
        if settled {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the chat never dealt with the turn");
}

fn set_idle(e: &Env, chat: &str) {
    sql(
        &e.db,
        "UPDATE chats SET status = 'idle' WHERE id = ?1",
        &[&chat],
    );
}

/// Wait until every message sent to the chat has left its still-being-delivered states. A
/// stand-down's submission id is stamped with the wall clock (unknowable in advance), so what a
/// test can wait on is the state itself: once nothing is mid-delivery, a status the test writes
/// next cannot be overwritten under load by the delivery finishing late.
async fn until_deliveries_settled(e: &Env, chat: &str) {
    for _ in 0..600 {
        give_up(&e.db, chat);
        let pending =
            e.db.snapshot(|tx| {
                tx.query_row(
                    "SELECT COUNT(*) FROM submissions
                     WHERE chat_id = ?1
                       AND state IN ('saved', 'dispatching', 'accepted', 'delivered')",
                    [chat],
                    |r| r.get::<_, i64>(0),
                )
            })
            .unwrap();
        if pending == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("a message in the chat never finished delivery");
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_turns_enter_one_chat_with_origin_voice_its_mode_note_and_a_new_chat_after_idle() {
    let e = env();
    let c = vctx(&e, voice::PolicyFile::default());
    let t0 = helm_core::now_ms();

    // The first turn starts "Phone voice <profile name> <date>" on the saved model and effort.
    let p = vplace(
        &c,
        vturn("t1", "Synthetic question one.", "conversation"),
        t0,
    )
    .await
    .unwrap();
    let (chat, conversation) = vchat(&p);
    let calls = e.ops.calls.lock().unwrap().clone();
    assert_eq!(calls[0].0, "chat_create");
    assert_eq!(calls[0].1["model"], "sonnet");
    assert_eq!(calls[0].1["effort"], "low");
    assert!(
        calls[0].1["cwd"].as_str().unwrap().ends_with("voice"),
        "{calls:?}"
    );
    let title: String =
        e.db.snapshot(|tx| {
            tx.query_row("SELECT title FROM chats WHERE id = ?1", [&chat], |r| {
                r.get(0)
            })
        })
        .unwrap();
    let who =
        e.db.snapshot(|tx| helm_profiles::store::home(tx))
            .unwrap()
            .unwrap()
            .name;
    assert!(title.starts_with(&format!("Phone voice {who} ")), "{title}");
    let s = subs(&e.db, &chat);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].0, voice::submission_id("t1"));
    assert_eq!(s[0].1, "voice", "never the user's typed words");
    assert!(
        s[0].4.starts_with(
            "[Voice · conversation: speak it, short, no markup]\nSynthetic question one."
        ),
        "{}",
        s[0].4
    );
    assert_eq!(conversation.len(), 16);

    // The hub resends it while its turn runs (Helm restarted before the acknowledgement): stored
    // once, and the turn is watched. Once the turn is over, there is nothing more to do.
    until_turned_down(&e, &chat, &voice::submission_id("t1")).await;
    sql(
        &e.db,
        "UPDATE chats SET status = 'running' WHERE id = ?1",
        &[&chat],
    );
    let running = vplace(
        &c,
        vturn("t1", "Synthetic question one.", "conversation"),
        t0 + 1,
    )
    .await
    .unwrap();
    assert_eq!(vchat(&running), (chat.clone(), conversation.clone()));
    set_idle(&e, &chat);
    assert_eq!(
        vplace(
            &c,
            vturn("t1", "Synthetic question one.", "conversation"),
            t0 + 1
        )
        .await
        .unwrap(),
        vs::Placed::Already
    );
    assert_eq!(subs(&e.db, &chat).len(), 1);

    // The next turn goes to the same chat and conversation: its mode and its lateness.
    let mut t2 = vturn("t2", "Synthetic question two.", "chat");
    t2.age_minutes = Some(5);
    t2.continues = Some("t1".into());
    let p = vplace(&c, t2, t0 + 60_000).await.unwrap();
    assert_eq!(vchat(&p), (chat.clone(), conversation.clone()));
    let s = subs(&e.db, &chat);
    assert_eq!(s.len(), 2);
    let second = s
        .iter()
        .find(|r| r.0 == voice::submission_id("t2"))
        .unwrap();
    assert_eq!(
        second.4,
        "[Voice · chat: read on screen, formatting fine · continuing what they just said]\n(sent 5 min ago, queued while Helm was offline)\nSynthetic question two."
    );

    // What the phone did not hear rides along on the next message, once, and only in the
    // conversation it belongs to.
    set_idle(&e, &chat);
    let store = HeardStore::new(
        crate::people::voice_paths(&e.dir.path().join("prof"), &e.ctx.profile_id).heard,
    );
    let spoken = "Sure thing, the build finished and everything looks fine today.";
    store.sent("rA", &conversation, spoken, 5, t0 + 70_000);
    store.sent("rB", "another-conversation", "Elsewhere.", 1, t0 + 70_000);
    store.report(
        &[
            json!({"reply": "rA", "state": "partial", "sentence": 2, "at": 1}),
            json!({"reply": "rB", "state": "none", "at": 1}),
        ],
        t0 + 80_000,
    );
    let pending = store.pending(Some(&conversation), t0 + 90_000);
    let p = vplace_with(
        &c,
        vturn("t2b", "Synthetic question two b.", "conversation"),
        &pending.lines,
        t0 + 90_000,
    )
    .await
    .unwrap();
    assert_eq!(vchat(&p), (chat.clone(), conversation.clone()));
    store.clear(&pending.ids, t0 + 90_000);
    let carried = subs(&e.db, &chat)
        .into_iter()
        .find(|r| r.0 == voice::submission_id("t2b"))
        .unwrap();
    assert_eq!(
        carried.4,
        "[Voice · conversation: speak it, short, no markup]\n[Not heard by the user: your reply \"Sure thing, the build finished and everything looks…\" stopped after sentence 2 of 5]\nSynthetic question two b."
    );
    assert_eq!(
        store.pending(Some(&conversation), t0 + 91_000),
        voice_heard::Pending::default()
    );

    // Idle for longer than the limit: a new chat and conversation. A
    // limit the user has set applies from the next turn.
    set_idle(&e, &chat);
    let c = vctx(
        &e,
        voice::PolicyFile {
            model: String::new(),
            effort: "high".into(),
            idle_minutes: 30,
            ..Default::default()
        },
    );
    let p = vplace(
        &c,
        vturn("t3", "Synthetic question three.", "conversation"),
        t0 + 60_000 + 31 * 60_000,
    )
    .await
    .unwrap();
    let (chat3, conversation3) = vchat(&p);
    assert_ne!(chat3, chat);
    assert_ne!(conversation3, conversation);
    assert!(subs(&e.db, &chat3)[0].4.starts_with("[Voice · "));
    let calls = e.ops.calls.lock().unwrap().clone();
    let last = &calls.iter().rfind(|(o, _)| o == "chat_create").unwrap().1;
    assert_eq!(
        last["model"],
        crate::voice::FALLBACK_MODEL,
        "blank model and no voice list: the voice line's quick Claude model, {last}"
    );
    assert_eq!(last["effort"], "high");
}

/// A line that takes nothing, for sinks whose mirror is not what is being looked at.
struct Rec;
impl vs::VoiceUpstream for Rec {
    fn status(&self, _person: &str, _turn: &str, _text: &str) {}
    fn reply(&self, _person: &str, _reply: &voice::Reply) -> bool {
        false
    }
}

/// A line that takes every reply and keeps it.
#[derive(Default)]
struct Takes(Mutex<Vec<Value>>);
impl vs::VoiceUpstream for Takes {
    fn status(&self, _person: &str, _turn: &str, _text: &str) {}
    fn reply(&self, _person: &str, reply: &voice::Reply) -> bool {
        self.0.lock().unwrap().push(reply.frame());
        true
    }
}

fn wired_voice(e: &Env) -> vs::ChatVoice {
    wired_voice_with(e, Arc::new(helm_ipc::NullSink))
}

fn wired_voice_with(e: &Env, events: Arc<dyn helm_ipc::EventSink>) -> vs::ChatVoice {
    let mut services = helm_ipc::Services::new();
    services.insert(e.db.clone());
    services.insert(Arc::new(e.ctx.rt.clone()));
    let exec = Arc::new(AppExecutor::default());
    exec.wire(crate::exec::Wiring {
        services: Arc::new(services),
        events,
        tools: Arc::new(helm_hosttools::HostTools::new(Arc::new(
            helm_hosttools::HostToolRegistry::new(),
        ))),
    });
    vs::ChatVoice::new(exec, e.dir.path().join("prof"))
}

/// The models and efforts offered for a person, as the line saw them.
type Offered = (String, Vec<(String, String)>, Vec<String>);

/// A line that records what is sent up about the AI choice.
#[derive(Default)]
struct AiRec {
    sets: Mutex<Vec<(String, crate::ai_sync::Report)>>,
    options: Mutex<Vec<Offered>>,
}
impl vs::VoiceUpstream for AiRec {
    fn status(&self, _person: &str, _turn: &str, _text: &str) {}
    fn reply(&self, _person: &str, _reply: &voice::Reply) -> bool {
        false
    }
    fn ai_set(&self, person: &str, report: &crate::ai_sync::Report) -> bool {
        self.sets
            .lock()
            .unwrap()
            .push((person.to_owned(), report.clone()));
        true
    }
    fn ai_options(&self, person: &str, options: &[(String, String)], efforts: &[String]) -> bool {
        self.options
            .lock()
            .unwrap()
            .push((person.to_owned(), options.to_vec(), efforts.to_vec()));
        true
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hubs_ai_choice_reaches_both_policy_files_and_a_change_made_here_is_reported_once() {
    use crate::ai_sync::HubChoice;
    let e = env();
    let events = Arc::new(helm_ipc::RecordingSink::default());
    let v = wired_voice_with(&e, events.clone());
    let rec = Arc::new(AiRec::default());
    v.attach_ops(e.ops.clone());
    v.attach_line(rec.clone());
    let dir = e.dir.path().join("prof");
    let voice_path = crate::people::voice_paths(&dir, &e.ctx.profile_id).policy;
    let telegram_path = crate::people::telegram_paths(&dir, &e.ctx.profile_id).policy;
    let choice = |model: &str, at| HubChoice {
        model: Some(model.into()),
        effort: Some("high".into()),
        updated_at: at,
    };
    let sets = || rec.sets.lock().unwrap().clone();

    // The hub's choice lands in both files, Settings is told, and nothing goes back up.
    v.ai_choice(None, choice("sonnet", 50)).await;
    let f = voice::load_file(&voice_path);
    assert_eq!((f.model.as_str(), f.effort.as_str()), ("sonnet", "high"));
    let t = crate::telegram::load_file(&telegram_path);
    assert_eq!(
        (t.model.as_deref(), t.effort.as_deref()),
        (Some("sonnet"), Some("high"))
    );
    assert_eq!(events.kinds(), ["relay_voice", "relay_telegram"]);
    assert!(sets().is_empty());

    // A change made here is reported once, for the line's own person.
    let mut f = voice::load_file(&voice_path);
    f.model = "opus".into();
    voice::save_policy(&voice_path, &f).unwrap();
    v.ai_changed(&e.ctx.profile_id);
    v.ai_changed(&e.ctx.profile_id);
    let sent = sets();
    assert_eq!(sent.len(), 1);
    let (who, report) = &sent[0];
    assert_eq!(
        (
            who.as_str(),
            report.model.as_deref(),
            report.effort.as_deref()
        ),
        ("", Some("opus"), Some("high"))
    );

    // A hub that never took the report is told again; once it holds the choice it is not.
    v.ai_choice(None, choice("sonnet", 50)).await;
    assert_eq!(sets().len(), 2);
    v.ai_choice(None, choice("opus", 60)).await;
    assert_eq!(sets().len(), 2);
    assert_eq!(voice::load_file(&voice_path).model, "opus");

    // A new line offers the models this PC's picker lists.
    v.line_up();
    for _ in 0..200 {
        if !rec.options.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        *rec.options.lock().unwrap(),
        [(
            String::new(),
            vec![("opus".to_owned(), "Opus".to_owned())],
            vec!["low".to_owned(), "high".to_owned()]
        )]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_voice_sink_delivers_only_once_wired_and_stop_presence_and_fresh_act_on_the_tag() {
    let e = env();
    // Unwired: a delivery is refused, so the hub keeps the turn.
    let bare = vs::ChatVoice::new(Arc::new(AppExecutor::default()), e.dir.path().join("prof"));
    assert!(bare.deliver(vturn("x", "y", "chat")).await.is_err());
    let v = wired_voice(&e);
    assert!(
        v.deliver(vturn("x", "y", "chat")).await.is_err(),
        "no ops yet"
    );

    v.attach_ops(e.ops.clone());
    v.attach_line(Arc::new(Rec));
    v.deliver(vturn("t1", "Synthetic question one.", "chat"))
        .await
        .unwrap();
    let live = v.live();
    assert_eq!(live.turn.as_deref(), Some("t1"));
    assert_eq!(
        (live.mode, live.conversation.len()),
        (voice::Mode::Chat, 16)
    );
    // A spoken working-mode command is answered to the phone and reaches no chat.
    let chats = chat_count(&e.db);
    let spoken = wired_voice(&e);
    let takes = Arc::new(Takes::default());
    spoken.attach_ops(e.ops.clone());
    spoken.attach_line(takes.clone());
    spoken
        .deliver(vturn("m1", "Switch to run to completion.", "conversation"))
        .await
        .unwrap();
    let answered = takes.0.lock().unwrap().clone();
    assert_eq!(answered.len(), 1);
    assert_eq!(answered[0]["turn"], "m1");
    assert!(answered[0]["text"]
        .as_str()
        .unwrap()
        .starts_with("Working mode is now Run to completion."));
    assert_eq!(chat_count(&e.db), chats);
    let tag_path = crate::people::voice_paths(&e.dir.path().join("prof"), &e.ctx.profile_id).tag;
    let tag = voice::load_tag(&tag_path).unwrap();
    assert_eq!(tag.conversation, live.conversation);

    // Stop acts only on the turn being answered, and on the tagged chat.
    let stops = || {
        e.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(o, _)| o == "chat_stop")
            .map(|(_, a)| a.clone())
            .collect::<Vec<_>>()
    };
    v.stop(None, "an-older-turn".into()).await;
    assert!(stops().is_empty());
    v.stop(None, "t1".into()).await;
    assert_eq!(stops(), vec![json!({ "chatId": tag.chat_id })]);

    // The phone's screen is remembered; a fresh start drops the tag.
    v.presence(None, true, "chat");
    let live = v.live();
    assert_eq!(
        (live.presence_live, live.presence_mode),
        (true, voice::Mode::Chat)
    );
    // What the phone reports having heard is kept for the next message, and wakes nothing: a
    // report about an answer this PC sent counts, one about another does not.
    let store = HeardStore::new(
        crate::people::voice_paths(&e.dir.path().join("prof"), &e.ctx.profile_id).heard,
    );
    let said = helm_core::now_ms();
    store.sent("rX", &live.conversation, "Hello there, friend.", 3, said);
    v.heard(
        None,
        vec![
            json!({"reply": "rX", "state": "partial", "sentence": 2, "at": 1}),
            json!({"reply": "rY", "state": "none", "at": 1}),
        ],
    )
    .await;
    assert_eq!(
        store.pending(Some(&live.conversation), said).lines,
        ["[Not heard by the user: your reply \"Hello there, friend.\" stopped after sentence 2 of 3]"]
    );
    v.fresh(None).await;
    assert!(voice::load_tag(&tag_path).is_none());

    // What Settings shows: the saved policy, and no chat once the tag is gone.
    let view = vs::voice_view(
        &e.db,
        &e.dir.path().join("prof"),
        &e.ctx.profile_id,
        helm_core::now_ms(),
    );
    assert!(view.chat.is_none());
    assert_eq!((view.model.as_str(), view.idle_minutes), ("", 240));
}

// ------------------------------------------------------------------ whose answer, and what to show

use crate::voice_show::{Attachment, Kind, Shown};
use crate::voice_watch;
use helm_chats::types::{AttentionKind, AttentionRow, AttentionSummary, SubmissionOrigin};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

fn starter(origin: SubmissionOrigin, text: &str) -> vs::Starter {
    vs::Starter {
        origin,
        text: text.into(),
    }
}

#[test]
fn an_answer_goes_where_the_message_that_began_the_exchange_says() {
    use vs::Route::{Phone, Silent};
    use SubmissionOrigin::{App, OtherChat, Typed, Voice};
    let titles = |id: &str| (id == "c-build").then(|| "Build".to_owned());
    let news = |about: Option<&str>| vs::Route::News {
        about: about.map(str::to_owned),
    };
    let wait_build = "[Wait finished] Wait w1 on chat c-build: chat idle.\nThis message is from Helm's wait watcher.";
    let wait_file = "[Wait finished] Wait w2 on file C:/w/out.txt: file changed.\nDetail: x";
    let wait_gone = "[Wait finished] Wait w3 on chat c-gone: chat idle.";
    let other = "[Message from another chat: \"Docs: \"v2\" notes\" (c-docs)]\nSent by another Helm chat.\n\nIt passed.";
    let one = "[Attention] Build: Waiting for an approval\n(This came from Helm's watcher.)";
    let two = "[Attention] Build: Waiting\n[Attention] Docs: Looks unfinished\n(This came from Helm's watcher.)";
    // (the messages of the exchange, who it is for while none are in the transcript, the route)
    let rows: Vec<(Vec<vs::Starter>, vs::Route, vs::Route)> = vec![
        (vec![], Phone, Phone),
        (vec![], Silent, Silent),
        (vec![], news(None), news(None)),
        (vec![starter(Voice, "hello")], Silent, Phone),
        (vec![starter(Typed, "hi")], Phone, Silent),
        (vec![starter(App, wait_build)], Silent, news(Some("Build"))),
        (vec![starter(App, wait_file)], Silent, news(None)),
        (vec![starter(App, wait_gone)], Silent, news(None)),
        (
            vec![starter(OtherChat, other)],
            Silent,
            news(Some("Docs: \"v2\" notes")),
        ),
        (vec![starter(App, one)], Silent, news(Some("Build"))),
        (vec![starter(App, two)], Silent, news(None)),
        // The app's other notes to itself, and typed words that only look like news, are not news.
        (
            vec![starter(
                App,
                "[Helm] Your last reply did not reach the phone.",
            )],
            Phone,
            Silent,
        ),
        (vec![starter(Typed, wait_build)], Phone, Silent),
        // The phone wins over everything; otherwise the latest news names the chat.
        (
            vec![starter(App, wait_build), starter(Voice, "hello")],
            Silent,
            Phone,
        ),
        (
            vec![starter(Typed, "hi"), starter(App, wait_build)],
            Silent,
            news(Some("Build")),
        ),
        (
            vec![starter(App, wait_build), starter(OtherChat, other)],
            Silent,
            news(Some("Docs: \"v2\" notes")),
        ),
    ];
    for (i, (began, fallback, want)) in rows.into_iter().enumerate() {
        assert_eq!(vs::route_of(&began, &fallback, &titles), want, "row {i}");
    }

    // What becomes of an answer: news says nothing when the chat says `[quiet]` or has nothing to
    // say, but a prompt only Helm's window can answer is still worth telling.
    let answer = |t: &str| vs::What::Answer(t.into());
    let build = news(Some("Build"));
    let told = Some("Build".to_owned());
    let rows: Vec<(vs::Route, vs::What, vs::Delivery)> = vec![
        (Phone, answer("Hi."), vs::Delivery::Phone),
        (Phone, vs::What::Nothing, vs::Delivery::Phone),
        (Silent, answer("Hi."), vs::Delivery::Skip),
        (Silent, vs::What::Waiting, vs::Delivery::Skip),
        (
            build.clone(),
            answer("It passed."),
            vs::Delivery::News(told.clone()),
        ),
        (build.clone(), answer(" [Quiet]\n"), vs::Delivery::Skip),
        (build.clone(), answer("[ QUIET ]"), vs::Delivery::Skip),
        (
            build,
            answer("[quiet] but not only"),
            vs::Delivery::News(told),
        ),
        (news(None), vs::What::Waiting, vs::Delivery::News(None)),
        (news(None), vs::What::Nothing, vs::Delivery::Skip),
        (news(None), vs::What::NotStarted, vs::Delivery::Skip),
    ];
    for (i, (route, what, want)) in rows.into_iter().enumerate() {
        let owed = vs::Owed::unrowed("r", what);
        assert_eq!(vs::decide(&route, &owed), want, "row {i}");
    }
}

/// A line that records what goes up, and can be down.
#[derive(Default)]
struct Wire {
    sent: Mutex<Vec<Value>>,
    up: AtomicBool,
}

impl vs::VoiceUpstream for Wire {
    fn status(&self, _person: &str, turn: &str, text: &str) {
        self.sent
            .lock()
            .unwrap()
            .push(json!({ "status": text, "turn": turn }));
    }
    fn reply(&self, _person: &str, reply: &voice::Reply) -> bool {
        let up = self.up.load(AtomicOrdering::SeqCst);
        if up {
            self.sent.lock().unwrap().push(reply.frame());
        }
        up
    }
    fn attachment(&self, _person: &str, frame: &Value) -> bool {
        let up = self.up.load(AtomicOrdering::SeqCst);
        if up {
            self.sent.lock().unwrap().push(frame.clone());
        }
        up
    }
}

#[test]
fn things_to_show_go_up_before_the_answer_and_stay_claimed_until_it_is_sent() {
    use vs::Route::{Phone, Silent};
    let wire = Arc::new(Wire::default());
    let shown = Arc::new(Shown::default());
    let item = |t: &str| Attachment {
        kind: Kind::Link,
        title: t.into(),
        media_type: None,
        data: None,
        markdown: None,
        url: Some("https://example.com".into()),
    };
    let heard_dir = tempfile::tempdir().unwrap();
    let heard = HeardStore::at(heard_dir.path());
    let mut out = vs::Outbox::new(wire.clone(), String::new(), shown.clone(), "chat1".into())
        .with_heard(heard.clone());
    let live = vs::Live {
        turn: Some("t1".into()),
        conversation: "c1".into(),
        ..Default::default()
    };
    let sent = || wire.sent.lock().unwrap().clone();
    let kinds = |v: &[Value]| -> Vec<String> {
        v.iter()
            .map(|f| f["type"].as_str().unwrap_or("status").to_owned())
            .collect()
    };
    shown.add("chat1", item("one")).unwrap();
    shown.add("chat1", item("two")).unwrap();
    shown.add("other", item("elsewhere")).unwrap();

    // The line is down: nothing goes, the answer stays owed and its things stay claimed, so one
    // queued meanwhile belongs to the next answer.
    let owed = vs::Owed::unrowed("r1", vs::What::Answer("Here it is.".into()));
    assert!(!out.send(&Phone, &live, None, &owed, 5));
    assert!(sent().is_empty());
    shown.add("chat1", item("late")).unwrap();
    wire.up.store(true, AtomicOrdering::SeqCst);
    assert!(out.send(&Phone, &live, None, &owed, 6));
    let got = sent();
    assert_eq!(
        kinds(&got),
        ["voice_attachment", "voice_attachment", "voice_final"]
    );
    assert_eq!(
        (
            got[0]["reply"].as_str(),
            got[0]["n"].as_i64(),
            got[0]["title"].as_str()
        ),
        (Some("r1"), Some(1), Some("one"))
    );
    assert_eq!(
        (got[1]["n"].as_i64(), got[1]["title"].as_str()),
        (Some(2), Some("two"))
    );
    assert_eq!(
        (
            got[2]["id"].as_str(),
            got[2]["turn"].as_str(),
            got[2]["attachments"].as_i64()
        ),
        (Some("r1"), Some("t1"), Some(2))
    );

    // The next turn's answer takes what was queued since; another chat's queue is not touched.
    let live = vs::Live {
        turn: Some("t2".into()),
        ..live
    };
    let next = vs::Owed::unrowed("r2", vs::What::Answer("Next.".into()));
    assert!(out.send(&Phone, &live, None, &next, 7));
    let got = sent();
    assert_eq!(kinds(&got[3..]), ["voice_attachment", "voice_final"]);
    assert_eq!(
        (got[3]["title"].as_str(), got[3]["reply"].as_str()),
        (Some("late"), Some("r2"))
    );
    assert_eq!(got[4]["attachments"].as_i64(), Some(1));
    assert_eq!(shown.count("other"), 1);

    // A turn has one `voice_final`: a second answer for it (it said it was waiting on an
    // approval, then finished) goes up as news about the voice chat.
    out.set_title(Some("Voice 2026-01-01".into()));
    let later = vs::Owed::unrowed("r2b", vs::What::Answer("Approved and done.".into()));
    assert!(out.send(&Phone, &live, Some("c1"), &later, 7));
    let f = sent().pop().unwrap();
    assert_eq!(
        (f["type"].as_str(), f["turn"].clone(), f["text"].as_str()),
        (
            Some("voice_notify"),
            Value::Null,
            Some("Approved and done.")
        )
    );
    assert_eq!(f["about"], json!({ "chat": "Voice 2026-01-01" }));
    wire.sent.lock().unwrap().pop();

    // An answer that is not going up empties the queue and sends nothing.
    shown.add("chat1", item("never")).unwrap();
    assert!(out.send(&Silent, &live, None, &next, 8));
    assert_eq!((shown.count("chat1"), sent().len()), (0, 5));

    // News: no turn, the mode the phone's screen is in, the chat's own conversation, and the chat
    // it is about. `[quiet]` says nothing.
    let screen = vs::Live {
        presence_mode: voice::Mode::Chat,
        conversation: "old".into(),
        ..live.clone()
    };
    let route = vs::Route::News {
        about: Some("Build".into()),
    };
    let news = vs::Owed::unrowed("r3", vs::What::Answer("It passed.".into()));
    assert!(out.send(&route, &screen, Some("c2"), &news, 9));
    let f = sent().pop().unwrap();
    assert_eq!(f["type"], "voice_notify");
    assert_eq!(
        (
            f["turn"].clone(),
            f["mode"].as_str(),
            f["conversation"].as_str(),
            f["text"].as_str()
        ),
        (Value::Null, Some("chat"), Some("c2"), Some("It passed."))
    );
    assert_eq!(f["about"], json!({ "chat": "Build" }));
    let quiet = vs::Owed::unrowed("r4", vs::What::Answer("[quiet]".into()));
    assert!(out.send(&route, &screen, Some("c2"), &quiet, 10));
    assert_eq!(sent().len(), 6);

    // The working line is the phone's own turn's alone.
    out.status(&Phone, &live, "Thinking");
    out.status(&route, &live, "Thinking");
    out.status(&Phone, &vs::Live::default(), "Thinking");
    assert_eq!(sent().len(), 7);
    assert_eq!(sent()[6], json!({ "status": "Thinking", "turn": "t2" }));

    // Every spoken answer that is offered is noted for the phone's report, under the conversation
    // it went up in: the first (offered twice, sent once) and the next. An answer read on screen
    // (the news above went up in chat mode), one that never went up (`[quiet]`, or not for the
    // phone) and one this PC never made are not.
    let reports = [
        json!({"reply": "r1", "state": "none", "at": 1}),
        json!({"reply": "r2", "state": "all", "at": 1}),
        json!({"reply": "r3", "state": "none", "at": 1}),
        json!({"reply": "r4", "state": "none", "at": 1}),
    ];
    assert_eq!(heard.report(&reports, 20), 2);
    let here = heard.pending(Some("c1"), 20);
    assert_eq!(
        here.lines,
        ["[Not heard by the user: your reply \"Here it is.\" was never played]"]
    );
    assert_eq!(here.ids, ["r1"]);
    assert!(heard.pending(Some("c2"), 20).lines.is_empty());
}

/// What the Spanish layer was told of the answers that went up: person, reply id, chat, row, text.
type Note = (String, String, String, Option<i64>, String);

#[derive(Default)]
struct Told(Mutex<Vec<Note>>);

impl vs::PhoneNotes for Told {
    fn reply(&self, person: &str, id: &str, chat: &str, row: Option<i64>, text: &str) {
        self.0
            .lock()
            .unwrap()
            .push((person.into(), id.into(), chat.into(), row, text.into()));
    }
}

#[test]
fn an_answer_is_told_to_the_spanish_layer_once_it_is_up_and_only_when_it_has_words() {
    use vs::Route::{Phone, Silent};
    let wire = Arc::new(Wire::default());
    let told = Arc::new(Told::default());
    let mut out = vs::Outbox::new(
        wire.clone(),
        "4".into(),
        Arc::new(Shown::default()),
        "chat1".into(),
    )
    .with_notes(told.clone());
    let live = vs::Live {
        turn: Some("t1".into()),
        conversation: "c1".into(),
        ..Default::default()
    };
    let mut m = vs::Mirror::new(0, T0);
    let mut done = busy(&[], &[]);
    done.turn_done = Some((7, "It passed.".into()));
    let owed = owed_of(&m.step(&done, T0 + 10_000));

    // The line is down: it did not go up, so the layer is told nothing.
    assert!(!out.send(&Phone, &live, None, &owed, 5));
    assert!(told.0.lock().unwrap().is_empty());
    // Up: told once, with the row it answers and the text the phone shows.
    wire.up.store(true, AtomicOrdering::SeqCst);
    assert!(out.send(&Phone, &live, None, &owed, 6));
    let row = (
        "4".to_owned(),
        owed.id.clone(),
        "chat1".to_owned(),
        Some(7),
        "It passed.".to_owned(),
    );
    assert_eq!(*told.0.lock().unwrap(), std::slice::from_ref(&row));

    // Not told: the working sentences, an answer that goes nowhere, and one that says nothing.
    let waiting = vs::Owed::unrowed("w1", vs::What::Waiting);
    let nothing = vs::Owed::unrowed("w2", vs::What::Nothing);
    let words = vs::Owed::unrowed("w3", vs::What::Answer("Typed in Helm.".into()));
    assert!(out.send(&Phone, &live, None, &waiting, 7));
    assert!(out.send(&Phone, &live, None, &nothing, 8));
    assert!(out.send(&Silent, &live, None, &words, 9));
    assert_eq!(told.0.lock().unwrap().len(), 1);

    // News with words in it is shown on the phone too; with no row it names none.
    let route = vs::Route::News { about: None };
    let news = vs::Owed::unrowed("n1", vs::What::Answer("Build finished.".into()));
    assert!(out.send(&route, &live, Some("c1"), &news, 10));
    let got = told.0.lock().unwrap().clone();
    assert_eq!(got.len(), 2);
    assert_eq!(
        (got[1].1.as_str(), got[1].3, got[1].4.as_str()),
        ("n1", None, "Build finished.")
    );
}

fn a_note(chat: &str) -> voice_watch::Note {
    let empty = AttentionSummary {
        badge: 0,
        busy: 0,
        needs_you: vec![],
        running: vec![],
        unread: vec![],
        finished: vec![],
        stalled: vec![],
        flagged: vec![],
        muted: vec![],
        asks: vec![],
        triage: vec![],
        revision: 1,
    };
    let mut full = empty.clone();
    full.revision = 2;
    full.needs_you.push(AttentionRow {
        chat_id: chat.into(),
        title: "Build".into(),
        project: "p".into(),
        kind: AttentionKind::Approval,
        reason: "Waiting for an approval".into(),
        profile_id: String::new(),
        filed: false,
    });
    let mut w = voice_watch::Watch::default();
    w.summary(&empty, Some("v"), 0);
    w.summary(&full, Some("v"), 1);
    w.due(1 + voice_watch::COALESCE_MS).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn notes_enter_the_voice_chat_as_the_apps_words_and_the_rows_say_what_began_a_turn() {
    let e = env();
    let prof = e.dir.path().join("prof");
    let v = wired_voice(&e);
    v.attach_ops(e.ops.clone());
    v.attach_line(Arc::new(Rec));
    let note = a_note("c-build");
    let now = helm_core::now_ms();

    // No voice chat yet: nobody to tell.
    assert_eq!(v.deliver_note(&note, now).await, vs::Noted::Skipped);
    assert_eq!(v.active_chat(now).await, None);
    assert_eq!(v.watch_level(), voice::WatchLevel::Flags);

    // The phone's first turn starts the chat and the tag.
    v.deliver(vturn("t1", "Synthetic question one.", "conversation"))
        .await
        .unwrap();
    let tag = voice::load_tag(&crate::people::voice_paths(&prof, &e.ctx.profile_id).tag).unwrap();
    let chat = tag.chat_id.clone();
    assert!(v.is_voice_chat(&chat) && !v.is_voice_chat("c-other"));
    set_idle(&e, &chat);
    assert_eq!(v.active_chat(now).await.as_deref(), Some(chat.as_str()));
    // Idle for longer than the limit, nobody is told.
    let later = now + 5 * 3_600_000;
    assert_eq!(v.active_chat(later).await, None);
    assert_eq!(v.deliver_note(&note, later).await, vs::Noted::Skipped);

    // The note goes in as the app's message, once however often it is delivered, and the phone's
    // idle time does not move.
    assert_eq!(v.deliver_note(&note, now).await, vs::Noted::Sent);
    let _ = v.deliver_note(&note, now).await;
    let s = subs(&e.db, &chat);
    assert_eq!(s.len(), 2);
    let n = s
        .iter()
        .find(|r| r.0 == voice::note_submission_id(&note.key))
        .unwrap();
    assert_eq!(n.1, "app");
    assert!(
        n.4.starts_with("[Attention] Build: Waiting for an approval"),
        "{}",
        n.4
    );
    assert_eq!(
        voice::load_tag(&crate::people::voice_paths(&prof, &e.ctx.profile_id).tag)
            .unwrap()
            .last_turn_at,
        tag.last_turn_at
    );

    // The transcript's user rows say how each message entered, in order, after any row. The rows
    // are written here, once the chat has dealt with both messages, over any row the chat
    // wrote for them itself.
    until_turned_down(&e, &chat, &voice::submission_id("t1")).await;
    until_turned_down(&e, &chat, &voice::note_submission_id(&note.key)).await;
    sql(&e.db, "DELETE FROM messages WHERE chat_id = ?1", &[&chat]);
    for (sid, text) in [
        (voice::submission_id("t1"), "asked"),
        (voice::note_submission_id(&note.key), "noted"),
    ] {
        sql(
            &e.db,
            "INSERT INTO messages(chat_id, source_key, role, text, timestamp)
             VALUES (?1, ?2, 'user', ?3, 1)
             ON CONFLICT(chat_id, source_key) DO UPDATE SET text = excluded.text",
            &[&chat, &format!("u:{sid}"), &text],
        );
        if text == "asked" {
            assert_eq!(
                vs::starters(&e.db, &chat, 0),
                vec![starter(SubmissionOrigin::Voice, "asked")]
            );
        }
    }
    let all = vs::starters(&e.db, &chat, 0);
    assert_eq!(
        all.iter()
            .map(|s| (s.origin, s.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (SubmissionOrigin::Voice, "asked"),
            (SubmissionOrigin::App, "noted")
        ]
    );
    assert_eq!(vs::starters(&e.db, &chat, max_row(&e.db, &chat)), vec![]);

    // A turn that starts after the last answer began an exchange nobody on the phone waits on.
    assert_eq!(vs::last_answer_row(&e.db, &chat), 0);
    for (key, reason) in [
        ("a:1", "tool_use"),
        ("a:2", "end_turn"),
        ("a:3", "tool_use"),
    ] {
        sql(
            &e.db,
            "INSERT INTO messages(chat_id, source_key, role, text, timestamp, details)
             VALUES (?1, ?2, 'assistant', 'x', 1, ?3)",
            &[&chat, &key, &format!("{{\"stopReason\":\"{reason}\"}}")],
        );
    }
    let ended: i64 =
        e.db.snapshot(|tx| {
            tx.query_row(
                "SELECT id FROM messages WHERE chat_id = ?1 AND source_key = 'a:2'",
                [&chat],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(vs::last_answer_row(&e.db, &chat), ended);
}

// ------------------------------------------------------------------ one channel per person

/// Two people on one PC: each one's Telegram frame lands in their own profile, under their own
/// policy and tag; a stranger's is refused; an away alert and a Remote-page answer follow the
/// chat's owner; and changing "take it on this PC" tells the hub at once.
#[tokio::test(flavor = "multi_thread")]
async fn each_person_has_their_own_channel_from_frame_to_alert() {
    use helm_profiles::store::{self, Patch};
    let e = env();
    let prof = e.dir.path().join("prof");
    let beta =
        e.db.write(|tx| -> Result<String, store::ProfileError> {
            let home = store::home(tx)?.expect("made at open");
            store::update(
                tx,
                &home.id,
                Patch {
                    hub_person_id: Some(Some("person-a".into())),
                    ..Default::default()
                },
            )?;
            Ok(store::create(tx, "Beta", None, Some("person-b"), 2)?.id)
        })
        .unwrap();
    let alpha = e.ctx.profile_id.clone();
    let file = |model: Option<&str>, remote_answers: bool| telegram::PolicyFile {
        max_age_hours: 6,
        max_tokens: 50_000,
        away_alerts: true,
        approvals: false,
        remote_answers,
        gate: true,
        asked_only: false,
        digest: true,
        digest_at: "18:00".into(),
        quiet: false,
        quiet_from: "23:00".into(),
        quiet_until: "10:30".into(),
        take_telegram: None,
        model: model.map(str::to_owned),
        effort: None,
        board_id: None,
    };
    telegram::save_policy(
        &crate::people::telegram_paths(&prof, &beta).policy,
        file(Some("model-b"), true),
    )
    .unwrap();
    telegram::save_policy(
        &crate::people::telegram_paths(&prof, &alpha).policy,
        file(None, false),
    )
    .unwrap();

    let sink = wired_sink(&e);
    sink.attach_ops(e.ops.clone());
    let from = |person: &str, id: &str| TelegramMessage {
        person: Some(person.to_owned()),
        ..msg(id, "hello")
    };
    sink.deliver(from("person-a", "a1")).await.unwrap();
    sink.deliver(from("person-b", "b1")).await.unwrap();
    assert!(
        sink.deliver(from("person-z", "z1")).await.is_err(),
        "a person nobody here acts for"
    );
    let calls = e.ops.calls.lock().unwrap().clone();
    let created: Vec<&Value> = calls
        .iter()
        .filter(|(o, _)| o == "chat_create")
        .map(|(_, a)| a)
        .collect();
    assert_eq!(created.len(), 2);
    assert_eq!(created[0].get("model"), None, "A's policy has no model");
    assert_eq!(created[1]["model"], "model-b", "B's own policy applies");
    let assigned: Vec<String> = calls
        .iter()
        .filter(|(o, _)| o == "profiles_assign_chats")
        .map(|(_, a)| a["profileId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(assigned, [alpha.clone(), beta.clone()]);
    let tag = |pid: &str| {
        telegram::load_tag(&crate::people::telegram_paths(&prof, pid).tag)
            .expect("each person has their own tag")
            .chat_id
    };
    let (chat_a, chat_b) = (tag(&alpha), tag(&beta));
    assert_ne!(chat_a, chat_b);

    // The chats now belong to their people (the fake op above only recorded the assignment): an
    // alert for one goes to that person's phone, and only that person's Remote switch counts.
    for (chat, pid) in [(&chat_a, &alpha), (&chat_b, &beta)] {
        sql(
            &e.db,
            "UPDATE chats SET profile_id = ?2 WHERE id = ?1",
            &[chat, pid],
        );
    }
    for (chat, person) in [(&chat_a, "person-a"), (&chat_b, "person-b")] {
        let ch = crate::notify::owner_channel(&e.db, &prof, chat).unwrap();
        assert_eq!(ch.person, person, "the alert carries the owner's person");
    }
    let policy_a = crate::people::telegram_paths(&prof, &alpha).policy;
    for (chat, open) in [(&chat_a, false), (&chat_b, true)] {
        assert_eq!(
            crate::remote::owner_switch(&prof, &e.db, chat, &policy_a),
            open,
            "the owner's switch decides, not the caller's"
        );
    }

    // "Take it on this PC" is said to the hub when it changes, and not when it does not.
    let mut services = helm_ipc::Services::new();
    services.insert(e.db.clone());
    services.insert(Arc::new(helm_core::profile::Profile {
        dir: prof.clone(),
        hash: String::new(),
    }));
    let events = Arc::new(helm_ipc::RecordingSink::default());
    let ctx = helm_ipc::OpCtx {
        services: Arc::new(services),
        events: events.clone(),
    };
    let mut args = serde_json::to_value(file(None, false)).unwrap();
    args["profileId"] = json!(beta);
    args["takeTelegram"] = json!(true);
    crate::telegram_save(&ctx, args.clone()).unwrap();
    crate::telegram_save(&ctx, args).unwrap();
    assert_eq!(events.kinds(), ["device_changed"]);

    // Saving what the settings screen was shown, with another setting changed, chooses nothing:
    // a profile nobody chose for still steps in, and a choice made stays made.
    for chosen in [None, Some(true), Some(false)] {
        let paths = crate::people::telegram_paths(&prof, &beta);
        let kept = telegram::PolicyFile {
            take_telegram: chosen,
            ..file(None, false)
        };
        telegram::save_policy(&paths.policy, kept).unwrap();
        let mut view = crate::telegram_get(&ctx, json!({"profileId": beta})).unwrap();
        assert_eq!(view["homeProfile"], json!(false));
        let fields = view.as_object_mut().unwrap();
        fields.remove("chat");
        fields.remove("homeProfile");
        view["awayAlerts"] = json!(false);
        view["profileId"] = json!(beta);
        crate::telegram_save(&ctx, view).unwrap();
        let saved = telegram::load_file(&paths.policy);
        assert_eq!((saved.away_alerts, saved.take_telegram), (false, chosen));
    }
}

// -------------------------------------------------------------- the room speaker's sink

/// A line that records what the speaker lane is told, and can be down.
#[derive(Default)]
struct SpWire {
    sent: Mutex<Vec<Value>>,
    up: AtomicBool,
}

impl crate::speaker_sink::SpeakerUpstream for SpWire {
    fn status(&self, _person: &str, turn: &str, text: &str) {
        self.sent
            .lock()
            .unwrap()
            .push(json!({ "status": text, "turn": turn }));
    }
    fn reply(&self, _person: &str, reply: &voice::Reply) -> bool {
        let up = self.up.load(AtomicOrdering::SeqCst);
        if up {
            self.sent.lock().unwrap().push(reply.frame());
        }
        up
    }
}

fn srec(id: &str, session: &str, leftover: &[&str]) -> crate::client::SpeakerRecord {
    crate::client::SpeakerRecord {
        id: id.into(),
        device: Some("desk".into()),
        room: Some("kitchen".into()),
        area: None,
        session: session.into(),
        started_at: 1_000,
        text: "Turn the lamp on.".into(),
        answer: "Done.".into(),
        kind: "answer".into(),
        tools: vec![crate::client::RecordedTool {
            name: "light_on".into(),
            summary: "kitchen lamp".into(),
            ok: true,
        }],
        leftover: leftover.iter().map(|l| (*l).to_owned()).collect(),
        model: Some("small".into()),
        person: None,
    }
}

fn sturn(id: &str, text: &str, session: &str) -> crate::client::SpeakerTurn {
    crate::client::SpeakerTurn {
        id: id.into(),
        text: text.into(),
        device: None,
        room: Some("kitchen".into()),
        area: None,
        session: session.into(),
        sent_at: 0,
        person: None,
        context: None,
        escalated: false,
        urgency: None,
    }
}

fn wired_speaker(e: &Env) -> crate::speaker_sink::HouseSpeaker {
    let mut services = helm_ipc::Services::new();
    services.insert(e.db.clone());
    services.insert(Arc::new(e.ctx.rt.clone()));
    let exec = Arc::new(AppExecutor::default());
    exec.wire(crate::exec::Wiring {
        services: Arc::new(services),
        events: Arc::new(helm_ipc::NullSink),
        tools: Arc::new(helm_hosttools::HostTools::new(Arc::new(
            helm_hosttools::HostToolRegistry::new(),
        ))),
    });
    crate::speaker_sink::HouseSpeaker::new(exec, e.dir.path().join("prof"))
}

/// Waits for the mirror's look cycle to settle, up to about ten seconds.
async fn waits(until: impl Fn() -> bool) -> bool {
    for _ in 0..40 {
        if until() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    until()
}

#[tokio::test(flavor = "multi_thread")]
async fn one_talk_one_speaker_chat_whose_answer_goes_up_once_and_the_hub_s_word_ends_it() {
    let e = env();
    let dir = e.dir.path().join("prof");
    let paths = crate::speaker::paths(&dir, &e.ctx.profile_id);
    // The saved settings name the model and effort a new speaker chat opens with.
    crate::speaker::save_policy(
        &paths.policy,
        &crate::speaker::PolicyFile {
            model: "sonnet".into(),
            effort: "low".into(),
            ..Default::default()
        },
    )
    .unwrap();

    // Unwired: a delivery is refused, so the hub keeps the turn.
    let bare =
        crate::speaker_sink::HouseSpeaker::new(Arc::new(AppExecutor::default()), dir.clone());
    assert!(bare.deliver(sturn("x", "y", "s-1")).await.is_err());
    let s = wired_speaker(&e);
    assert!(
        s.deliver(sturn("x", "y", "s-1")).await.is_err(),
        "no ops yet"
    );

    s.attach_ops(e.ops.clone());
    let wire = Arc::new(SpWire::default());
    s.attach_line(wire.clone());
    s.deliver(sturn("t1", "What time is it?", "s-1"))
        .await
        .unwrap();

    // One talk, one chat, named for the room it was spoken in; the words carry the channel note
    // and are stored with the speaker origin, never as typed.
    let talks = crate::speaker::load_talks(&paths.chats);
    assert_eq!(talks.talks.len(), 1);
    let chat = talks.talks[0].chat_id.clone();
    let title: String =
        e.db.snapshot(|tx| {
            tx.query_row("SELECT title FROM chats WHERE id = ?1", [&chat], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert!(title.starts_with("HA speaker kitchen voice "), "{title}");
    let made = e
        .ops
        .calls
        .lock()
        .unwrap()
        .iter()
        .rfind(|(o, _)| o == "chat_create")
        .unwrap()
        .1
        .clone();
    assert_eq!(made["model"], "sonnet", "the saved model opens the chat");
    assert_eq!(made["effort"], "low");
    let rows = subs(&e.db, &chat);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, "speaker", "never the user's typed words");
    assert!(rows[0].4.starts_with("[Speaker · kitchen · "), "{rows:?}");

    // The answer goes up once the transcript has an end-of-turn row: one `voice_final` for the
    // turn, its words, in the mode that is spoken.
    wait_quiet(&e.db, &crate::speaker::submission_id("t1")).await;
    wire.up.store(true, AtomicOrdering::SeqCst);
    sql(
        &e.db,
        "UPDATE chats SET status = 'idle', error = NULL WHERE id = ?1",
        &[&chat],
    );
    e.db
        .write(|tx| {
            tx.execute(
                "INSERT INTO messages(chat_id, source_key, role, text, status, timestamp, details)
                 VALUES (?1, 'm:a', 'assistant', 'It is twenty past seven.', 'complete', 2000, '{\"stopReason\":\"end_turn\"}')",
                rusqlite::params![&chat],
            )
        })
        .unwrap();
    let spoken = |turn: &str| {
        wire.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|f| {
                f["type"].as_str() == Some("voice_final") && f["turn"].as_str() == Some(turn)
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    assert!(
        waits(|| !spoken("t1").is_empty()).await,
        "the answer reaches the speaker: {:?}",
        wire.sent.lock().unwrap().clone()
    );
    // A spoken working-mode command is answered at the speaker and reaches no chat.
    let chats = chat_count(&e.db);
    s.deliver(sturn("m1", "Switch to check in mode.", "s-mode"))
        .await
        .unwrap();
    assert!(spoken("m1")[0]["text"]
        .as_str()
        .unwrap()
        .starts_with("Working mode is now Check in with me."));
    assert_eq!(chat_count(&e.db), chats);
    // A turn the hub sends again while its answer is on its way stores nothing new and answers
    // nothing twice.
    s.deliver(sturn("t1", "What time is it?", "s-1"))
        .await
        .unwrap();
    let settled = |n: usize| {
        Box::pin(async move {
            tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
            spoken("t1").len() == n
        })
    };
    assert!(settled(1).await, "one answer per turn: {:?}", spoken("t1"));
    let final_frame = &spoken("t1")[0];
    assert_eq!(final_frame["text"], "It is twenty past seven.");
    assert_eq!(final_frame["mode"], "conversation");
    assert_eq!(final_frame["id"], crate::speaker::submission_id("t1"));

    // The next turn of the same talk goes to the same chat; another speaker's talk gets a chat of
    // its own, and its turn is answered there.
    s.deliver(sturn("t2", "And the weather?", "s-1"))
        .await
        .unwrap();
    s.deliver(sturn("t3", "Lights off.", "s-2")).await.unwrap();
    let talks = crate::speaker::load_talks(&paths.chats);
    assert_eq!(talks.talks.len(), 2);
    let other = talks
        .talks
        .iter()
        .find(|t| t.session == "s-2")
        .unwrap()
        .chat_id
        .clone();
    assert_ne!(other, chat);
    assert_eq!(subs(&e.db, &chat).len(), 2, "the resend stored nothing new");
    assert_eq!(subs(&e.db, &other).len(), 1);

    nothing_waits(&e.db, &chat).await;
    // The hub says the talk is over: the chat is put away, and what was last said there may be
    // named to the next talk on that speaker.
    s.talk_closed(None, "s-1".to_owned()).await;
    let talks = crate::speaker::load_talks(&paths.chats);
    assert_eq!(talks.talks.len(), 1);
    assert_eq!(
        talks.previous.as_ref().unwrap().gist,
        "It is twenty past seven."
    );
    assert!(e
        .ops
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|(o, a)| o == "chat_archive" && a["chatId"] == chat.as_str()));
    // A talk this PC never had changes nothing.
    s.talk_closed(None, "never-seen".to_owned()).await;
    assert_eq!(crate::speaker::load_talks(&paths.chats).talks.len(), 1);

    // Settings shows the open talk and what is saved; Start over ends them all.
    let view = crate::speaker_sink::speaker_view(&e.db, &dir, &e.ctx.profile_id);
    assert_eq!(view.talks.len(), 1);
    assert_eq!(view.model, "sonnet");
    // A blank picker choice (App default) stays a plain string, never null, and the next save
    // that hands it straight back is still accepted.
    crate::speaker::save_policy(
        &paths.policy,
        &crate::speaker::PolicyFile {
            model: "".into(),
            effort: "".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let blank = crate::speaker_sink::speaker_view(&e.db, &dir, &e.ctx.profile_id);
    assert_eq!(
        blank.model, "",
        "blank stays a string the form can send back"
    );
    assert_eq!(blank.effort, "");
    let mut back = crate::speaker::load_file(&paths.policy);
    back.take_speaker = Some(false);
    crate::speaker_sink::save(&dir, &e.ctx.profile_id, &back).unwrap();
    assert_eq!(
        crate::speaker::load_file(&paths.policy).take_speaker,
        Some(false),
        "saving after App default still works"
    );
    assert!(view.take_speaker, "the home profile takes it by default");
    assert_eq!(view.previous_hours, 12);
    assert_eq!(s.reset(&e.ctx.profile_id).await.unwrap(), 1);
    assert!(
        crate::speaker_sink::speaker_view(&e.db, &dir, &e.ctx.profile_id)
            .talks
            .is_empty()
    );
}

/// A chat left `interrupted` by a previous turn does not have that old stop spoken as the next
/// turn's answer: the mirror waits for the new turn's own rows, and speaks its answer when it
/// arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_left_interrupted_speaks_the_new_turn_answer_not_the_old_stop() {
    let e = env();
    let dir = e.dir.path().join("prof");
    let s = wired_speaker(&e);
    s.attach_ops(e.ops.clone());
    let wire = Arc::new(SpWire::default());
    s.attach_line(wire.clone());
    wire.up.store(true, AtomicOrdering::SeqCst);
    // The first turn never ran: its failed worker leaves the chat stopped, and that stop stays.
    s.deliver(sturn("old", "old turn", "s-1")).await.unwrap();
    wait_quiet(&e.db, &crate::speaker::submission_id("old")).await;
    let paths = crate::speaker::paths(&dir, &e.ctx.profile_id);
    let chat = crate::speaker::load_talks(&paths.chats).talks[0]
        .chat_id
        .clone();
    // The failed start shows up on the chat itself: wait for that write rather than a fixed
    // pause, so a loaded test binary cannot read the chat mid-reaction.
    let stop_left = || {
        e.db.snapshot(|tx| {
            tx.query_row("SELECT error FROM chats WHERE id = ?1", [&chat], |r| {
                r.get::<_, Option<String>>(0)
            })
        })
        .unwrap_or(None)
    };
    assert!(
        waits(|| stop_left().as_deref() == Some("no worker in this test")).await,
        "the old turn left its stop on the chat: {:?}",
        stop_left()
    );
    // The next turn of the same talk goes to the same chat. Its worker runs and answers at once:
    // idle and the end-turn row, as a real run leaves them.
    s.deliver(sturn("t9", "what time is it now", "s-1"))
        .await
        .unwrap();
    wait_quiet(&e.db, &crate::speaker::submission_id("t9")).await;
    sql(
        &e.db,
        "UPDATE chats SET status = 'idle', error = NULL WHERE id = ?1",
        &[&chat],
    );
    e.db
        .write(|tx| {
            tx.execute(
                "INSERT INTO messages(chat_id, source_key, role, text, status, timestamp, details)
                 VALUES (?1, 'm:a2', 'assistant', 'It is twenty past nine.', 'complete', 3000, '{\"stopReason\":\"end_turn\"}')",
                rusqlite::params![&chat],
            )
        })
        .unwrap();
    let spoken = || {
        wire.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|f| {
                f["type"].as_str() == Some("voice_final") && f["turn"].as_str() == Some("t9")
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    assert!(
        waits(|| !spoken().is_empty()).await,
        "the answer reaches the speaker: {:?}",
        wire.sent.lock().unwrap().clone()
    );
    // What is spoken is this turn's answer — never the stop the old turn left behind.
    assert!(
        waits(|| spoken().len() == 1).await,
        "the answer goes up once: {:?}",
        wire.sent.lock().unwrap().clone()
    );
    assert_eq!(spoken()[0]["text"], "It is twenty past nine.");
    // The old turn's own mirror may say its own stop; nothing spoken for t9 ever carries it.
    assert!(
        wire.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|f| f["turn"].as_str() == Some("t9"))
            .all(|f| !f.to_string().contains("no worker")),
        "the old stop is never spoken for this turn: {:?}",
        wire.sent.lock().unwrap().clone()
    );
}

#[test]
fn what_a_speaker_turn_settles_on_is_said_in_words() {
    // A stop with no answer in the transcript is said in its own words; an error row never is.
    let s = Snap {
        stopped: Some(Stop::Error("The model server stopped.".into())),
        ..Default::default()
    };
    assert_eq!(
        crate::speaker_sink::answer_of(&s),
        Stop::Error("The model server stopped.".into()).last_word()
    );
    // A stop sitting next to an answer already written to the transcript loses: the answer goes
    // up first, as the phone mirror sends its unsent answers before a stop.
    let s = Snap {
        stopped: Some(Stop::Error("The model server stopped.".into())),
        turn_done: Some((9, "The kitchen lights are off.".into())),
        final_text: Some("The kitchen lights are off.".into()),
        ..Default::default()
    };
    assert_eq!(
        crate::speaker_sink::answer_of(&s),
        "The kitchen lights are off."
    );
    let s = Snap {
        turn_done: Some((9, "The kitchen lights are off.".into())),
        final_text: Some("The kitchen lights are off.".into()),
        ..Default::default()
    };
    assert_eq!(
        crate::speaker_sink::answer_of(&s),
        "The kitchen lights are off."
    );
    let s = Snap {
        final_text: Some("  ".into()),
        ..Default::default()
    };
    assert_eq!(
        crate::speaker_sink::answer_of(&s),
        crate::voice_sink::NOTHING_TO_SAY
    );
    let s = Snap::default();
    assert_eq!(
        crate::speaker_sink::answer_of(&s),
        crate::voice_sink::NOTHING_TO_SAY
    );
}

/// A recorded exchange is written into its talk's chat as a transcript, with no model run and no
/// answer sent up; the chat is made on the board the settings name; the same record twice stores
/// one; a handed-over turn lands in the same chat with what was said before it; and a talk that
/// left something open (a record's note, or an attention flag) is kept when it ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_exchange_is_written_without_a_model_and_open_talks_are_kept() {
    let e = env();
    let dir = e.dir.path().join("prof");
    let paths = crate::speaker::paths(&dir, &e.ctx.profile_id);
    crate::speaker::save_policy(
        &paths.policy,
        &crate::speaker::PolicyFile {
            board_id: Some("board-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let s = wired_speaker(&e);
    s.attach_ops(e.ops.clone());
    let wire = Arc::new(SpWire::default());
    s.attach_line(wire.clone());
    let transcript = |chat: &str| -> Vec<(String, String, Option<String>)> {
        e.db.snapshot(|tx| {
            let mut st = tx.prepare(
                "SELECT role, text, json_extract(details, '$.origin') FROM messages
                 WHERE chat_id = ?1 ORDER BY id",
            )?;
            let rows = st
                .query_map([chat], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, rusqlite::Error>(rows)
        })
        .unwrap()
    };
    let chat_of = |session: &str| crate::speaker::find(&paths.chats, session).unwrap().chat_id;

    s.record(srec("r1", "s-1", &[])).await.unwrap();
    let chat = chat_of("s-1");
    let made = e
        .ops
        .calls
        .lock()
        .unwrap()
        .iter()
        .rfind(|(o, _)| o == "chat_create")
        .unwrap()
        .1
        .clone();
    assert_eq!(
        made["boardId"], "board-1",
        "the chosen board takes the chat"
    );
    // The question as a speaker message, a line on what was done, the spoken answer: no run, so
    // nothing is said up the line and no worker was asked.
    let rows = transcript(&chat);
    let roles: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(roles, ["user", "context", "assistant"], "{rows:?}");
    assert!(rows[0].1.starts_with("[Speaker · kitchen · "), "{rows:?}");
    assert!(rows[0].1.ends_with("Turn the lamp on."), "{rows:?}");
    assert_eq!(rows[0].2.as_deref(), Some("speaker"), "never as typed");
    assert_eq!(rows[1].1, "The speaker used: kitchen lamp.");
    assert_eq!(rows[2].1, "Done.");
    let stored = subs(&e.db, &chat);
    assert_eq!((stored.len(), stored[0].1.as_str()), (1, "speaker"));
    assert_eq!(stored[0].3, "complete");
    assert!(wire.sent.lock().unwrap().is_empty());

    // The hub sends it again (its acknowledgement was lost): nothing is written twice. A second
    // record of the same talk joins the same chat.
    s.record(srec("r1", "s-1", &[])).await.unwrap();
    assert_eq!(transcript(&chat).len(), 3);
    s.record(srec("r2", "s-1", &[])).await.unwrap();
    assert_eq!(transcript(&chat).len(), 6);
    assert_eq!(chat_of("s-1"), chat);

    // A turn the speaker handed over lands in that same chat, with what it said just before.
    let mut handed = sturn("t1", "And the bedroom?", "s-1");
    handed.context = Some("Turn the lamp on. Done.".into());
    handed.escalated = true;
    s.deliver(handed).await.unwrap();
    let said = subs(&e.db, &chat);
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(
        said[2].4.contains(
            "[Said on the speaker just before: Turn the lamp on. Done.]\nAnd the bedroom?"
        ),
        "{:?}",
        said[2].4
    );

    // Let the handed-over turn settle first: a message still on its way keeps the chat open.
    nothing_waits(&e.db, &chat).await;

    // The talk ends with nothing open: its chat is put away.
    s.talk_closed(None, "s-1".to_owned()).await;
    let archived = |chat: &str| {
        e.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(o, a)| o == "chat_archive" && a["chatId"] == chat)
    };
    assert!(archived(&chat));

    // A record that left something open keeps its chat, and says what is open.
    s.record(srec("r3", "s-2", &["Buy a new bulb"]))
        .await
        .unwrap();
    let kept = chat_of("s-2");
    assert!(transcript(&kept)[1]
        .1
        .ends_with("Left open: Buy a new bulb."));
    s.talk_closed(None, "s-2".to_owned()).await;
    assert!(!archived(&kept), "a talk with something left open stays");
    assert!(
        crate::speaker::find(&paths.chats, "s-2").is_none(),
        "the talk itself is over"
    );

    // So does a chat whose agent flagged something for the user.
    s.record(srec("r4", "s-3", &[])).await.unwrap();
    let flagged = chat_of("s-3");
    sql(
        &e.db,
        "INSERT INTO chat_flags(chat_id, question, reason, created_at) VALUES (?1, 'Which bulb?', 'asked', 1)",
        &[&flagged],
    );
    s.talk_closed(None, "s-3".to_owned()).await;
    assert!(!archived(&flagged), "an open flag keeps the chat");

    // The settings view tells Settings what is chosen.
    let view = crate::speaker_sink::speaker_view(&e.db, &dir, &e.ctx.profile_id);
    assert_eq!((view.board_id.as_str(), view.lean), ("board-1", false));
}

/// The phone's urgency picks the lane: a quick turn opens its own chat (its own tag file) on the
/// quick model, beside the deep one; each lane's first fresh message names the other lane's live
/// chat, and neither tag disturbs the other's.
#[tokio::test(flavor = "multi_thread")]
async fn a_quick_voice_turn_opens_its_own_chat_on_the_quick_model_beside_the_deep_one() {
    let e = env();
    let prof = e.dir.path().join("prof");
    let paths = crate::people::voice_paths(&prof, &e.ctx.profile_id);
    let c = vctx(
        &e,
        voice::PolicyFile {
            // The deep lane on the app default (the model field blank), the quick lane named.
            model: String::new(),
            effort: String::new(),
            quick_model: "local/small/quick-one".into(),
            ..Default::default()
        },
    );
    let p1 = vplace(
        &c,
        vturn("t1", "What is the weather?", "conversation"),
        1_000,
    )
    .await
    .unwrap();
    let deep = vchat(&p1).0;
    // The pointer line names what the other lane last answered. These tests run no model, so
    // seed the deep chat's one assistant row — in a real lane it answers long before the phone
    // switches over, and a pointer with nothing to point at is correctly no pointer.
    sql(
        &e.db,
        "INSERT INTO messages(chat_id, source_key, role, text, status, timestamp) \
         VALUES (?1, 'a1', 'assistant', 'Sunny in the living room.', 'complete', 2000)",
        &[&deep],
    );
    let mut q = vturn("t2", "And in the kitchen?", "conversation");
    q.urgency = Some("quick".into());
    let p2 = vplace(&c, q, 2_000).await.unwrap();
    let quick = vchat(&p2).0;
    assert_ne!(quick, deep, "one chat per lane");

    // The tags: the deep file still names the deep chat, the quick file the quick one.
    let deep_tag = crate::voice::load_tag(&paths.tag).expect("deep tag");
    let quick_tag = crate::voice::load_tag(&paths.tag_quick).expect("quick tag");
    assert_eq!(deep_tag.chat_id, deep);
    assert_eq!(quick_tag.chat_id, quick);

    // The quick chat opened on the quick model; the deep one, its model blank and no voice list
    // set, on the voice line's quick Claude model.
    let calls = e.ops.calls.lock().unwrap().clone();
    let creates: Vec<&serde_json::Value> = calls
        .iter()
        .filter(|(o, _)| o == "chat_create")
        .map(|(_, a)| a)
        .collect();
    assert_eq!(creates.len(), 2);
    assert_eq!(
        creates[1].get("model").and_then(Value::as_str),
        Some("local/small/quick-one")
    );
    assert_eq!(
        creates[0].get("model").and_then(Value::as_str),
        Some(crate::voice::FALLBACK_MODEL)
    );

    // The quick chat's first message points at the live deep one.
    let said = subs(&e.db, &quick);
    assert_eq!(said.len(), 1);
    assert!(
        said[0].4.contains("[The phone's other voice chat"),
        "{:?}",
        said[0].4
    );

    // A second quick turn stays in the quick chat; the deep tag never moved.
    let mut q2 = vturn("t3", "Kitchen too?", "conversation");
    q2.urgency = Some("QUICK".into());
    let p3 = vplace(&c, q2, 3_000).await.unwrap();
    assert_eq!(vchat(&p3).0, quick);
    assert_eq!(
        subs(&e.db, &quick).len(),
        2,
        "one pointer line, then the plain turn"
    );
    assert!(!subs(&e.db, &quick)[1].4.contains("other voice chat"));
}

/// A kept speaker chat puts itself away once nothing holds it and it has been quiet: clearing the
/// leftover flag and ageing the chat past half an hour lets the next delivery sweep archive it.
/// A message the person types in it takes it out of the kept list instead, without archiving.
#[tokio::test(flavor = "multi_thread")]
async fn a_kept_speaker_chat_archives_when_its_leftovers_clear_or_a_typed_message_frees_it() {
    let e = env();
    let dir = e.dir.path().join("prof");
    let paths = crate::speaker::paths(&dir, &e.ctx.profile_id);
    let s = wired_speaker(&e);
    s.attach_ops(e.ops.clone());
    let wire = Arc::new(SpWire::default());
    s.attach_line(wire.clone());
    let archived = |chat: &str| {
        e.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(o, a)| o == "chat_archive" && a["chatId"] == chat)
    };
    let kept_ids = || -> Vec<String> {
        crate::speaker::load_talks(&paths.chats)
            .kept
            .iter()
            .map(|k| k.chat_id.clone())
            .collect()
    };

    // A record with something left over, closed: the flag holds it, so it is kept, not archived.
    s.record(srec("r9", "s-9", &["Check the front door"]))
        .await
        .unwrap();
    let held = crate::speaker::find(&paths.chats, "s-9").unwrap().chat_id;
    s.talk_closed(None, "s-9".to_owned()).await;
    assert!(!archived(&held), "the leftover flag holds the chat");
    assert_eq!(kept_ids(), [held.as_str()]);

    // The person dealt with it (the flag is gone) and half an hour of quiet passes: the next
    // delivery's sweep puts the chat away.
    sql(&e.db, "DELETE FROM chat_flags WHERE chat_id = ?1", &[&held]);
    let old = helm_core::now_ms() - 31 * 60_000;
    sql(
        &e.db,
        "UPDATE chats SET updated_at = ?2 WHERE id = ?1",
        &[&held, &old],
    );
    sql(
        &e.db,
        "UPDATE chat_activity SET last_activity_at = ?2 WHERE chat_id = ?1",
        &[&held, &old],
    );
    let mut talks = crate::speaker::load_talks(&paths.chats);
    talks.kept[0].closed_at = old;
    crate::speaker::save_talks(&paths.chats, &talks).unwrap();
    s.deliver(sturn("tt", "new talk please", "s-10"))
        .await
        .unwrap();
    assert!(
        waits(|| archived(&held)).await,
        "the quiet kept chat goes away"
    );
    assert_eq!(kept_ids(), Vec::<String>::new());

    // A typed message in a kept chat makes it an ordinary chat: dropped from the list, not
    // archived, whatever the clock says.
    s.record(srec("r10", "s-11", &["Water the garden"]))
        .await
        .unwrap();
    let typed = crate::speaker::find(&paths.chats, "s-11").unwrap().chat_id;
    s.talk_closed(None, "s-11".to_owned()).await;
    assert_eq!(kept_ids(), [typed.as_str()]);
    sql(
        &e.db,
        "DELETE FROM chat_flags WHERE chat_id = ?1",
        &[&typed],
    );
    let nowish = helm_core::now_ms();
    sql(
        &e.db,
        "INSERT INTO submissions (id, chat_id, text, state, created_at)
         VALUES ('tp-1', ?1, 'I already did', 'complete', ?2)",
        &[&typed, &nowish],
    );
    sql(
        &e.db,
        "INSERT INTO submission_meta (submission_id, origin) VALUES ('tp-1', 'typed')",
        &[],
    );
    s.deliver(sturn("tt2", "one more talk", "s-12"))
        .await
        .unwrap();
    assert_eq!(
        kept_ids(),
        Vec::<String>::new(),
        "the typed message frees it"
    );
    assert!(!archived(&typed), "and it is never archived for that");
}

// ------------------------------------------------------ live-work guards on the speech channels

/// Wait until the live actor of `chat` no longer holds a background job.
async fn until_no_job(e: &Env, chat: &str) {
    for _ in 0..600 {
        if !e.ctx.rt.holds_live_work(chat) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the live actor never let go of the job");
}

/// Give `chat` a live worker: an App task it answers to completion, deliveries settled, then a
/// background job left running. Returns the worker so the test can end the job later.
async fn start_work(e: &Env, sp: &Arc<LiveSpawner>, chat: &str) -> LiveWorker {
    let sid = crate::telegram::submission_id(&format!("test/keep-job/{chat}"));
    host_send(
        &e.ctx.rt,
        HostSend {
            chat_id: chat,
            submission_id: &sid,
            text: "keep this running please",
            origin: helm_chats::types::SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    let mut w = next_worker(sp).await;
    w.run_turn(&format!("m-job-{chat}")).await;
    until_deliveries_settled(e, chat).await;
    until_idle(e, chat).await;
    w.start_job().await;
    until_holds_job(e, chat).await;
    w
}

/// A speaker talk whose chat has grown past its roll size does not roll over while its worker
/// still runs a background job: that job would die with the worker an archive closes. The turn
/// goes to the current chat, and once the work is done the next turn rolls as usual.
#[tokio::test(flavor = "multi_thread")]
async fn a_speaker_chat_past_its_roll_size_waits_for_a_live_job_to_roll() {
    let sp = Arc::new(LiveSpawner::default());
    let e = live_env(&sp);
    let dir = e.dir.path().join("prof");
    let paths = crate::speaker::paths(&dir, &e.ctx.profile_id);
    crate::speaker::save_policy(
        &paths.policy,
        &crate::speaker::PolicyFile {
            deep_roll_at: 4_000,
            ..Default::default()
        },
    )
    .unwrap();
    let s = wired_speaker(&e);
    s.attach_ops(e.ops.clone());
    let wire = Arc::new(SpWire::default());
    s.attach_line(wire.clone());
    let creates = || {
        e.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(o, _)| o == "chat_create")
            .count()
    };
    let links = |id: &str| -> (Option<String>, Option<String>, Option<String>, i64) {
        e.db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT stack_id, prev_session_id, next_session_id, archived FROM chats WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            })
            .unwrap()
    };

    // The first turn opens the talk's chat; its worker answers and starts a job no query can see.
    s.deliver(sturn("t1", "First thing.", "s-1")).await.unwrap();
    let chat = crate::speaker::find(&paths.chats, "s-1").unwrap().chat_id;
    let mut w = next_worker(&sp).await;
    w.run_turn("m-spk-1").await;
    until_deliveries_settled(&e, &chat).await;
    until_idle(&e, &chat).await;
    w.start_job().await;
    until_holds_job(&e, &chat).await;

    // Past its roll size now (first reading 100 tokens, latest 30,000 — clear of the floor room
    // above the first). The next turn must still land in this chat: no successor opens and
    // nothing links, because of the live job — every read alone says the chat is idle and due.
    for (key, tokens, at) in [
        ("m:seed-first", 100i64, 3_000),
        ("m:seed-big", 30_000, 4_000),
    ] {
        let key = key.to_owned();
        let details = format!(
            "{{\"usage\":{{\"inputTokens\":{tokens},\"cacheReadTokens\":0,\"cacheWriteTokens\":0}}}}"
        );
        sql(
            &e.db,
            "INSERT INTO messages(chat_id, source_key, role, text, status, timestamp, details)
             VALUES (?1, ?2, 'assistant', 'Working.', 'complete', ?3, ?4)",
            &[&chat, &key, &at, &details],
        );
    }
    s.deliver(sturn("t2", "Second thing.", "s-1"))
        .await
        .unwrap();
    assert_eq!(
        crate::speaker::find(&paths.chats, "s-1").unwrap().chat_id,
        chat,
        "the talk stays in the job-holding chat"
    );
    assert_eq!(creates(), 1, "the held roll opened no successor");
    assert_eq!(links(&chat), (None, None, None, 0), "and nothing linked");
    assert_eq!(
        subs(&e.db, &chat).len(),
        2,
        "the turn went to the current chat"
    );

    // The held turn is answered in its own chat: a delivery left pending would hold the next
    // roll for a different reason than the job.
    w.run_turn_again("m-spk-2").await;
    until_deliveries_settled(&e, &chat).await;
    until_idle(&e, &chat).await;

    // The job ends: the next turn rolls for real — a fresh linked successor takes the talk over.
    w.emit(json!({"type": "background_tasks", "tasks": []}))
        .await;
    until_no_job(&e, &chat).await;
    s.deliver(sturn("t3", "Third thing.", "s-1")).await.unwrap();
    let rolled = crate::speaker::find(&paths.chats, "s-1").unwrap().chat_id;
    assert_ne!(rolled, chat, "the talk rolls once the work is done");
    assert_eq!(creates(), 2, "the successor opened");
    assert_eq!(
        links(&chat),
        (Some(chat.clone()), None, Some(rolled.clone()), 1)
    );
    assert_eq!(
        links(&rolled),
        (Some(chat.clone()), Some(chat), None, 0),
        "the successor carries the stack on, open"
    );
}

/// A voice chat grown past its roll size keeps working in place while its worker runs a job: the
/// roll over that would archive it waits for the work, then completes on the next turn.
#[tokio::test(flavor = "multi_thread")]
async fn a_voice_chat_past_its_roll_size_waits_for_a_live_job_to_roll() {
    let sp = Arc::new(LiveSpawner::default());
    let e = live_env(&sp);
    let c = vctx(
        &e,
        voice::PolicyFile {
            deep_roll_at: 4_000,
            ..Default::default()
        },
    );
    let t0 = helm_core::now_ms();
    let creates = || {
        e.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(o, _)| o == "chat_create")
            .count()
    };
    let links = |id: &str| -> (Option<String>, Option<String>, Option<String>, i64) {
        e.db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT stack_id, prev_session_id, next_session_id, archived FROM chats WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            })
            .unwrap()
    };

    let p = vplace(&c, vturn("t1", "One.", "conversation"), t0)
        .await
        .unwrap();
    let chat = vchat(&p).0;
    let mut w = next_worker(&sp).await;
    w.run_turn("m-voice-1").await;
    until_deliveries_settled(&e, &chat).await;
    until_idle(&e, &chat).await;
    w.start_job().await;
    until_holds_job(&e, &chat).await;

    // Grown past the roll size (first reading 100, latest 30,000); the job alone holds the roll.
    for (key, tokens, at) in [
        ("m:seed-first", 100i64, 3_000),
        ("m:seed-big", 30_000, 4_000),
    ] {
        let key = key.to_owned();
        let details = format!(
            "{{\"usage\":{{\"inputTokens\":{tokens},\"cacheReadTokens\":0,\"cacheWriteTokens\":0}}}}"
        );
        sql(
            &e.db,
            "INSERT INTO messages(chat_id, source_key, role, text, status, timestamp, details)
             VALUES (?1, ?2, 'assistant', 'Working.', 'complete', ?3, ?4)",
            &[&chat, &key, &at, &details],
        );
    }
    let p2 = vplace(&c, vturn("t2", "Two.", "conversation"), t0 + 1_000)
        .await
        .unwrap();
    assert_eq!(vchat(&p2).0, chat, "the job-holding chat keeps the turn");
    assert_eq!(creates(), 1, "no successor opened for it");
    assert_eq!(links(&chat), (None, None, None, 0));

    // Answer that held turn where it landed — a delivery left pending would hold the next roll
    // for a different reason than the job.
    w.run_turn_again("m-voice-2").await;
    until_deliveries_settled(&e, &chat).await;
    until_idle(&e, &chat).await;

    // Job done: the next turn rolls.
    w.emit(json!({"type": "background_tasks", "tasks": []}))
        .await;
    until_no_job(&e, &chat).await;
    let p3 = vplace(&c, vturn("t3", "Three.", "conversation"), t0 + 2_000)
        .await
        .unwrap();
    let rolled = vchat(&p3).0;
    assert_ne!(rolled, chat, "the lane rolls once the work is done");
    assert_eq!(creates(), 2);
    assert_eq!(
        links(&chat),
        (Some(chat.clone()), None, Some(rolled.clone()), 1)
    );
}

/// What only a live worker knows — a background job it started — holds a kept speaker chat open
/// all the way through: not the close puts it away, not either sweep; Start over re-keeps it
/// instead of archiving. And once the work ends, the ordinary quiet sweep takes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_job_holds_a_kept_speaker_chat_through_close_sweep_and_start_over() {
    let sp = Arc::new(LiveSpawner::default());
    let e = live_env(&sp);
    let dir = e.dir.path().join("prof");
    let paths = crate::speaker::paths(&dir, &e.ctx.profile_id);
    let s = wired_speaker(&e);
    s.attach_ops(e.ops.clone());
    let wire = Arc::new(SpWire::default());
    s.attach_line(wire.clone());
    let archived = |chat: &str| {
        e.ops
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(o, a)| o == "chat_archive" && a["chatId"] == chat)
    };
    let kept_ids = || -> Vec<String> {
        crate::speaker::load_talks(&paths.chats)
            .kept
            .iter()
            .map(|k| k.chat_id.clone())
            .collect()
    };
    // A kept chat (leftover flag, closed) whose worker now runs a job: the flag goes and it sits
    // quiet past the sweep's wait — still no archive while the job holds it.
    s.record(srec("r9", "s-9", &["Check the front door"]))
        .await
        .unwrap();
    let kept1 = crate::speaker::find(&paths.chats, "s-9").unwrap().chat_id;
    s.talk_closed(None, "s-9".to_owned()).await;
    assert_eq!(kept_ids(), [kept1.as_str()]);
    let w1 = start_work(&e, &sp, &kept1).await;
    sql(
        &e.db,
        "DELETE FROM chat_flags WHERE chat_id = ?1",
        &[&kept1],
    );

    // A second talk closes over the live job alone (no flag): its chat is kept rather than put
    // away — that hold counts exactly like a running turn for the close.
    s.record(srec("r10", "s-10", &[])).await.unwrap();
    let kept2 = crate::speaker::find(&paths.chats, "s-10").unwrap().chat_id;
    let w2 = start_work(&e, &sp, &kept2).await;
    s.talk_closed(None, "s-10".to_owned()).await;
    assert!(
        !archived(&kept2),
        "the close does not archive a job-holding chat"
    );
    assert!(
        kept_ids().contains(&kept2),
        "it joins the kept list instead"
    );

    // Age both past the quiet wait and let a delivery sweep look: neither goes while the jobs run.
    let old = helm_core::now_ms() - 31 * 60_000;
    for id in [&kept1, &kept2] {
        sql(
            &e.db,
            "UPDATE chats SET updated_at = ?2 WHERE id = ?1",
            &[id, &old],
        );
        sql(
            &e.db,
            "UPDATE chat_activity SET last_activity_at = ?2 WHERE chat_id = ?1",
            &[id, &old],
        );
    }
    let mut talks = crate::speaker::load_talks(&paths.chats);
    for k in talks.kept.iter_mut() {
        k.closed_at = old;
    }
    crate::speaker::save_talks(&paths.chats, &talks).unwrap();
    s.deliver(sturn("tt", "a new talk", "s-11")).await.unwrap();
    assert!(!archived(&kept1) && !archived(&kept2), "the sweeps hold");

    // Start over ends every talk but must not cut live work either: both chats are re-kept and
    // neither archive goes.
    let ended = s.reset(&e.ctx.profile_id).await.unwrap();
    assert!(ended >= 1);
    assert!(
        !archived(&kept1) && !archived(&kept2),
        "Start over archives neither"
    );
    let mut both_kept = kept_ids();
    both_kept.sort();
    let mut pair = vec![kept1.clone(), kept2.clone()];
    pair.sort();
    assert_eq!(both_kept, pair, "and re-keeps them for the sweep");

    // The re-keep stamps a fresh close time; age it past the quiet wait again, as a chat that
    // has truly sat idle would read.
    let mut talks = crate::speaker::load_talks(&paths.chats);
    for k in talks.kept.iter_mut() {
        k.closed_at = old;
    }
    crate::speaker::save_talks(&paths.chats, &talks).unwrap();

    // The jobs end; from here on every guard stands aside and the quiet sweep puts both away.
    w1.emit(json!({"type": "background_tasks", "tasks": []}))
        .await;
    w2.emit(json!({"type": "background_tasks", "tasks": []}))
        .await;
    until_no_job(&e, &kept1).await;
    until_no_job(&e, &kept2).await;
    // The actor may have touched the chats' activity while it took the job's last news: age them
    // again so the sweep reads long-quiet chats.
    for id in [&kept1, &kept2] {
        sql(
            &e.db,
            "UPDATE chats SET updated_at = ?2 WHERE id = ?1",
            &[id, &old],
        );
        sql(
            &e.db,
            "UPDATE chat_activity SET last_activity_at = ?2 WHERE chat_id = ?1",
            &[id, &old],
        );
    }
    s.deliver(sturn("tt2", "last talk", "s-13")).await.unwrap();
    assert!(
        archived(&kept1) && archived(&kept2),
        "the sweep puts them away"
    );
    assert_eq!(kept_ids(), Vec::<String>::new());
}

// ------------------------------------------------------------------ Telegram groups

fn group_msg(id: &str, group: &str, n: i64, text: &str, mentioned: bool) -> GroupMessage {
    GroupMessage {
        id: id.into(),
        person: None,
        group_id: group.into(),
        group_title: "The team".into(),
        message_id: n,
        from: crate::client::GroupSender {
            id: 42,
            name: "Sam".into(),
            username: None,
            person: None,
        },
        text: text.into(),
        sent_at: T0,
        age_minutes: None,
        mentioned,
        reply_to: None,
    }
}

/// A group's messages through the real sink: an unmentioned one in mention mode opens nothing;
/// the mention opens the group's own chat, named for it and in its folder, as a Telegram message
/// that carries what was said before; the next lands in the same chat, a resend is stored once,
/// two quick first messages of another group make one chat, and a group that is not set up is
/// only remembered.
#[tokio::test(flavor = "multi_thread")]
async fn group_messages_reach_one_chat_per_group_through_the_sink() {
    use crate::tg_groups::{self, GroupMode, TelegramGroup};
    let e = env();
    let prof = e.dir.path().join("prof");
    let pid = e.ctx.profile_id.clone();
    let sink = wired_sink(&e);
    sink.attach_ops(e.ops.clone());
    let g = |id: &str, mode: GroupMode| TelegramGroup {
        group_id: id.into(),
        name: "Team".into(),
        mode,
        instructions: String::new(),
        enabled: true,
        memory_and_board: false,
        note_log: None,
    };
    tg_groups::save_groups(
        &tg_groups::groups_path(&prof, &pid),
        &[
            g("-100", GroupMode::Mention),
            g("-200", GroupMode::Listen),
            g("-400", GroupMode::Archive),
            g("-450", GroupMode::Capture),
        ],
    )
    .unwrap();
    let chats_in = |gid: &str| -> Vec<(String, String)> {
        let folder = plain_path(&tg_groups::folder(&prof, &pid, gid));
        e.db.snapshot(|tx| {
            let mut st = tx.prepare(
                "SELECT c.id, COALESCE(c.title, '') FROM chats c JOIN projects p ON p.id = c.project_id
                 WHERE p.path = ?1",
            )?;
            let rows = st
                .query_map([&folder], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, rusqlite::Error>(rows)
        })
        .unwrap()
    };

    sink.deliver_group(group_msg("a", "-100", 1, "lunch at noon?", false))
        .await
        .unwrap();
    assert!(chats_in("-100").is_empty(), "no turn without a mention");
    sink.deliver_group(group_msg("b", "-100", 2, "@helm_bot what did I miss", true))
        .await
        .unwrap();
    let chats = chats_in("-100");
    assert_eq!(chats.len(), 1);
    let (chat, title) = chats[0].clone();
    assert_eq!(title, "Team · Telegram group");
    let s = subs(&e.db, &chat);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].1, "telegram", "never typed, never consent");
    assert!(s[0].4.contains("Sam: lunch at noon?"), "{}", s[0].4);
    assert!(s[0].4.ends_with("@helm_bot what did I miss"), "{}", s[0].4);
    sink.deliver_group(group_msg("c", "-100", 3, "@helm_bot thanks", true))
        .await
        .unwrap();
    sink.deliver_group(group_msg("c", "-100", 3, "@helm_bot thanks", true))
        .await
        .unwrap();
    assert_eq!(chats_in("-100").len(), 1, "the same chat");
    assert_eq!(subs(&e.db, &chat).len(), 2, "a resend is stored once");

    // Two first messages at once: one chat.
    let (x, y) = tokio::join!(
        sink.deliver_group(group_msg("d", "-200", 1, "one", false)),
        sink.deliver_group(group_msg("e", "-200", 2, "two", false)),
    );
    x.unwrap();
    y.unwrap();
    let chats = chats_in("-200");
    assert_eq!(chats.len(), 1);
    assert_eq!(subs(&e.db, &chats[0].0).len(), 2);

    // An archive group: every message is kept in its chat as a user row; no turn starts and a
    // resend stores nothing new. The stored words are found by a full-text query, the way a
    // person's chat search finds them.
    sink.deliver_group(group_msg("g1", "-400", 1, "the report is ready", false))
        .await
        .unwrap();
    sink.deliver_group(group_msg(
        "g2",
        "-400",
        2,
        "pineapple is on the list",
        false,
    ))
    .await
    .unwrap();
    sink.deliver_group(group_msg(
        "g2",
        "-400",
        2,
        "pineapple is on the list",
        false,
    ))
    .await
    .unwrap();
    let chats4 = chats_in("-400");
    assert_eq!(chats4.len(), 1, "one chat for the archive group");
    let (chat4, title4) = chats4[0].clone();
    assert_eq!(title4, "Team · Telegram group");
    let s4 = subs(&e.db, &chat4);
    assert_eq!(s4.len(), 2, "two messages, and the resend stored once");
    assert!(
        s4.iter().all(|s| s.3 == "complete"),
        "no turn was left dispatching: {s4:?}"
    );
    assert!(
        s4.iter().all(|s| s.1 == "telegram"),
        "stored as telegram rows"
    );
    let hits =
        e.db.snapshot(|tx| helm_chats::search_source::matching(tx, "pineapple", 10, false))
            .unwrap();
    assert!(
        hits.iter().any(|h| h.chat_id == chat4 && h.role == "user"),
        "the stored words are searchable: {hits:?}"
    );

    // The modes that only capture or keep messages write all day: their chats stay out of the
    // chat list, and the modes that answer do not.
    sink.deliver_group(group_msg("k1", "-450", 1, "kept for the record", false))
        .await
        .unwrap();
    let chats450 = chats_in("-450");
    assert_eq!(chats450.len(), 1);
    let flag = |id: &str| -> bool {
        e.db.snapshot(|tx| {
            tx.query_row("SELECT list_hidden FROM chats WHERE id = ?1", [id], |r| {
                r.get::<_, bool>(0)
            })
        })
        .unwrap()
    };
    assert!(flag(&chat4), "the archive group's chat is out of the list");
    assert!(
        flag(&chats450[0].0),
        "the capture group's chat is out of the list"
    );
    assert!(!flag(&chat), "a mention group's chat is listed");
    assert!(!flag(&chats[0].0), "a listen group's chat is listed");

    // One hidden before the flag existed is put in line at start.
    e.db.write(|tx| helm_chats::store::set_list_hidden(tx, &chat4, false))
        .unwrap();
    tg_groups::sync_all_hidden(&e.db, &prof);
    assert!(flag(&chat4), "hidden at start, with no message");

    // A save that changes a mode puts the chat back in the list.
    let relisted = [
        g("-100", GroupMode::Mention),
        g("-200", GroupMode::Listen),
        g("-400", GroupMode::Listen),
        g("-450", GroupMode::Listen),
    ];
    tg_groups::save_groups(&tg_groups::groups_path(&prof, &pid), &relisted).unwrap();
    tg_groups::sync_hidden(&e.db, &prof, &pid, &relisted);
    assert!(!flag(&chat4), "a listen group's chat is listed again");

    // Not set up here: acknowledged, no chat, and offered in Settings.
    sink.deliver_group(group_msg("f", "-300", 1, "hello?", true))
        .await
        .unwrap();
    assert!(chats_in("-300").is_empty());
    let view = tg_groups::view(&e.db, &prof, &pid);
    assert_eq!(
        view.seen
            .iter()
            .map(|s| s.group_id.as_str())
            .collect::<Vec<_>>(),
        ["-300"]
    );
    assert_eq!(view.chats.len(), 4);
    // Each group's chat was muted once, when it was made, so its turns raise no toasts.
    let mut muted: Vec<Value> = e
        .ops
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(op, _)| op == "chat_mute")
        .map(|(_, a)| a.clone())
        .collect();
    muted.sort_by_key(|a| a["chatId"].as_str().unwrap_or_default().to_owned());
    let mut want: Vec<Value> = view
        .chats
        .iter()
        .map(|c| json!({ "chatId": c.chat_id, "muted": true }))
        .collect();
    want.sort_by_key(|a| a["chatId"].as_str().unwrap_or_default().to_owned());
    assert_eq!(muted, want);
}

/// A group's chat belongs to whoever wrote the message that opened it, with their own Telegram
/// settings, and is shown to another member once they write in it. Someone the hub does not know
/// leaves it with the person the group is set up for. The chat then follows the Telegram model
/// list, unless the person it belongs to saved a model.
#[tokio::test(flavor = "multi_thread")]
async fn a_group_chat_is_the_first_writers_and_shared_with_the_next() {
    use crate::tg_groups::{self, GroupMode, TelegramGroup};
    let e = env();
    e.ctx.rt.set_local_models(Arc::new(Listed));
    let prof = e.dir.path().join("prof");
    let home = e.ctx.profile_id.clone();
    e.db.write(|tx| {
        tx.execute_batch(
            "UPDATE profiles SET hub_person_id = 'person-h' WHERE is_home = 1;
             INSERT INTO profiles (id, name, colour, hub_person_id, is_home, created_at)
             VALUES ('p-sam', 'Sam', '', 'person-s', 0, 0);",
        )
    })
    .unwrap();
    telegram::save_policy(
        &crate::people::telegram_paths(&prof, "p-sam").policy,
        telegram::PolicyFile {
            model: Some("opus".into()),
            board_id: Some("b-sam".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let sink = wired_sink(&e);
    sink.attach_ops(e.ops.clone());
    let ids = ["-501", "-502", "-503", "-504"];
    let groups = ids.map(|id| TelegramGroup {
        group_id: id.into(),
        name: "Team".into(),
        mode: if id == "-504" {
            GroupMode::Archive
        } else {
            GroupMode::Mention
        },
        instructions: String::new(),
        enabled: true,
        memory_and_board: false,
        note_log: None,
    });
    tg_groups::save_groups(&tg_groups::groups_path(&prof, &home), &groups).unwrap();
    let (h, s) = (Some("person-h"), Some("person-s"));
    // (the group; who writes and whether it is to the bot; whose chat it is, who else has it, and
    // the model it is on in the end)
    #[allow(clippy::type_complexity)]
    let rows: [(&str, &[(Option<&str>, bool)], &str, &[&str], &str); 4] = [
        // Sam opens it, on the model Sam saved; the other member joins in.
        (
            "-501",
            &[(s, true), (s, true), (h, true)],
            "p-sam",
            &[&home],
            "/opus",
        ),
        // A stranger opens it; the words Sam said before without the bot come along.
        (
            "-502",
            &[(s, false), (None, true)],
            &home,
            &["p-sam"],
            "/opus",
        ),
        // The home person's own, with no model saved: its second message follows the list.
        (
            "-503",
            &[(h, true), (h, true)],
            &home,
            &[],
            "strata/everyday",
        ),
        (
            "-504",
            &[(s, false), (h, false)],
            "p-sam",
            &[&home],
            "/opus",
        ),
    ];
    for (group, said, owner, shown, model) in rows {
        for (n, (who, to_bot)) in said.iter().enumerate() {
            let n = n as i64 + 1;
            let mut m = group_msg(&format!("{group}/{n}"), group, n, "hello", *to_bot);
            m.from.person = who.map(str::to_owned);
            sink.deliver_group(m).await.unwrap();
            // The recorder makes the chat with no model: put a new one on Claude.
            e.db.write(|tx| {
                tx.execute(
                    "UPDATE chats SET provider = NULL, model = 'opus' WHERE model IS NULL",
                    [],
                )
            })
            .unwrap();
        }
        let view = tg_groups::view(&e.db, &prof, &home);
        let chat = &view
            .chats
            .iter()
            .find(|c| c.group_id == group)
            .unwrap()
            .chat_id;
        let (is, on): (String, String) =
            e.db.snapshot(|tx| {
                tx.query_row(
                    "SELECT profile_id, COALESCE(provider, '') || '/' || model FROM chats WHERE id = ?1",
                    [chat],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!((is.as_str(), on.as_str()), (owner, model), "{group}");
        for p in [home.as_str(), "p-sam"] {
            let has =
                e.db.snapshot(|tx| helm_profiles::store::chat_shown_to(tx, chat, p))
                    .unwrap();
            assert_eq!(has, p == owner || shown.contains(&p), "{group} for {p}");
        }
    }
    let made: Vec<Value> = e
        .ops
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(op, _)| op == "chat_create")
        .map(|(_, a)| json!([a["model"], a["boardId"]]))
        .collect();
    assert_eq!(
        made,
        [
            json!(["opus", "b-sam"]),
            json!(["local/strata/everyday", null]),
            json!(["local/strata/everyday", null]),
            json!(["opus", "b-sam"]),
        ]
    );
}

/// A reply to a long message reaches the chat with a link to where that message was written;
/// a short quote is whole already and gets none.
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_quote_carries_the_link_of_the_message_it_came_from() {
    let e = env();
    let Placed::Sent { chat, .. } = place_async(&e.ctx, msg("h-1", "hello")).await.unwrap() else {
        panic!("the message goes into a chat");
    };
    let written =
        "The **nightly** backup finished: 4 folders copied, `photos` skipped as unchanged.";
    sql(
        &e.db,
        "INSERT INTO messages (id, chat_id, source_key, role, text, timestamp)
         VALUES (900, ?1, 'a:900', 'assistant', ?2, 0)",
        &[&chat, &written],
    );
    let link = format!("helm://chats/{chat}/messages/900");
    let shown = "The nightly backup finished: 4 folders copied, photos skipped";
    for (id, quote, linked) in [
        ("h-2", format!("{shown}…"), true),
        ("h-3", shown.to_owned(), false),
    ] {
        let said = format!("Replying to: \"{quote}\"\nwhy?");
        place_async(&e.ctx, msg(id, &said)).await.unwrap();
        let sid = telegram::submission_id(id);
        let stored = subs(&e.db, &chat).into_iter().find(|s| s.0 == sid);
        let text = stored.unwrap().4;
        assert_eq!(text.contains(&link), linked, "{text}");
    }
}
