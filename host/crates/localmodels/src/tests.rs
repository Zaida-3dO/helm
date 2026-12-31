//! The service against in-process fake servers on ephemeral loopback ports. No real Strata or
//! Ollama is ever contacted: every address in these tests is one a fake bound a moment ago.

use crate::gpu::Gpu;
use crate::lock::{LockState, MANUAL_TEXT};
use crate::service::{override_from, LocalService, Override, Timings, ALREADY_UNLOADED};
use crate::settings::{self, Changes, ServerInput, SourceEntry, SourceModels};
use crate::types::LockKind;
use helm_chats::local::{LocalModels, LocalTurn};
use helm_chats::types::{ChatSource, LocalServerKind};
use helm_core::credentials::CredentialStore;
use helm_core::db::{Database, MigrationRegistry};
use helm_core::plan_limits::Who;
use helm_ipc::{EventSink, RecordingSink};
use helm_platform::keychain::MemoryKeychain;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const GB: u64 = 1024 * 1024 * 1024;
const KEY: &str = "sk-fake-test-key";

#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    auth: String,
    body: Value,
}

/// A tiny HTTP server on a loopback port that answers by `route` and records every request.
/// `bind` takes the port but stays silent until something takes the listener and starts
/// serving it — which is how a server that only comes up when Helm starts it is staged.
struct Fake {
    base: String,
    log: Arc<Mutex<Vec<Req>>>,
    listener: Option<TcpListener>,
}

/// Answers on `listener` by `route`, recording every request in `log`.
fn serve(
    listener: TcpListener,
    route: impl Fn(&Req) -> (u16, Value) + Send + Sync + 'static,
    log: Arc<Mutex<Vec<Req>>>,
) {
    let route = Arc::new(route);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (route, log) = (route.clone(), log.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    return;
                }
                let mut parts = line.split_whitespace();
                let (method, path) = (
                    parts.next().unwrap_or("").to_owned(),
                    parts.next().unwrap_or("").to_owned(),
                );
                let (mut auth, mut len) = (String::new(), 0usize);
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).is_err() || h == "\r\n" || h.is_empty() {
                        break;
                    }
                    let lower = h.to_ascii_lowercase();
                    if lower.starts_with("authorization:") {
                        auth = h[14..].trim().to_owned();
                    }
                    if lower.starts_with("content-length:") {
                        len = h[15..].trim().parse().unwrap_or(0);
                    }
                }
                let mut raw = vec![0u8; len];
                let _ = reader.read_exact(&mut raw);
                let req = Req {
                    method,
                    path,
                    auth,
                    body: serde_json::from_slice(&raw).unwrap_or(Value::Null),
                };
                log.lock().unwrap().push(req.clone());
                let (status, body) = route(&req);
                let body = body.to_string();
                let out = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                let _ = stream.write_all(out.as_bytes());
            });
        }
    });
}

impl Fake {
    /// Takes the port now but answers nothing: until `arm` hands the listener to `serve`,
    /// connections are refused. That is how a server that only comes up when it is started
    /// is staged, on the very address the settings will hold.
    fn bind() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        Self {
            base,
            log: Arc::default(),
            listener: Some(listener),
        }
    }

    /// Start answering on the bound port.
    fn arm(&mut self, route: impl Fn(&Req) -> (u16, Value) + Send + Sync + 'static) {
        let listener = self.listener.take().expect("a fake is armed once");
        serve(listener, route, self.log.clone());
    }

    fn start(route: impl Fn(&Req) -> (u16, Value) + Send + Sync + 'static) -> Self {
        let mut f = Self::bind();
        f.arm(route);
        f
    }

    fn calls(&self, method: &str, path: &str) -> Vec<Req> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == method && r.path == path)
            .cloned()
            .collect()
    }

    fn total(&self) -> usize {
        self.log.lock().unwrap().len()
    }
}

/// A loopback address nothing listens on.
fn dead_url() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", l.local_addr().unwrap())
}

#[derive(Default)]
struct OllamaState {
    installed: Vec<(String, u64)>,
    loaded: Vec<String>,
}

fn fake_ollama(state: Arc<Mutex<OllamaState>>) -> Fake {
    Fake::start(move |r| {
        let mut st = state.lock().unwrap();
        let name = r
            .body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/api/tags") => (
                200,
                json!({"models": st.installed.iter().map(|(n, s)| json!({"name": n, "size": s})).collect::<Vec<_>>()}),
            ),
            ("GET", "/api/ps") => (
                200,
                json!({"models": st.loaded.iter().map(|n| json!({"name": n, "size_vram": 5 * GB})).collect::<Vec<_>>()}),
            ),
            ("POST", "/api/show") => {
                let ctx = if name.starts_with("llama3") {
                    131_072
                } else {
                    40_960
                };
                // What a model can do, as a recent Ollama lists it; an old model lists nothing.
                let mut shown =
                    json!({"model_info": {"general.architecture": "x", "x.context_length": ctx}});
                if name.starts_with("nomic-embed") {
                    shown["capabilities"] = json!(["embedding"]);
                } else if !name.starts_with("old-") {
                    shown["capabilities"] = json!(["completion", "tools"]);
                }
                (200, shown)
            }
            ("POST", "/api/create") => {
                st.installed.push((name, 5 * GB));
                (200, json!({"status": "success"}))
            }
            ("DELETE", "/api/delete") => {
                st.installed.retain(|(n, _)| *n != name);
                (200, json!({}))
            }
            ("POST", "/api/generate") => {
                if r.body["keep_alive"] == json!(0) {
                    st.loaded.retain(|n| *n != name);
                } else if !st.loaded.contains(&name) {
                    st.loaded.push(name);
                }
                (200, json!({"done": true}))
            }
            ("POST", "/api/embed") if name == "nomic-embed-text" => {
                let n = r.body["input"].as_array().map_or(0, Vec::len);
                (200, json!({"embeddings": vec![vec![0.5, -0.5]; n]}))
            }
            ("POST", "/api/embed") => (404, json!({"error": "model not found"})),
            _ => (404, json!({"error": "not found"})),
        }
    })
}

struct StrataState {
    loaded: Option<String>,
}

/// Strata's routing: it wants the key; unloading hands 12 GB back to `free`. Extracted so a
/// staged fake (bound, then armed by a start) can answer exactly like a running one.
fn strata_route(
    state: Arc<Mutex<StrataState>>,
    free: Arc<AtomicU64>,
) -> impl Fn(&Req) -> (u16, Value) + Send + Sync + 'static {
    move |r| {
        if r.auth != format!("Bearer {KEY}") {
            return (401, json!({"error": "bad key"}));
        }
        let mut st = state.lock().unwrap();
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/health") => (
                200,
                json!({"status": "ok", "loaded": st.loaded, "max_context": 262_144}),
            ),
            ("GET", "/v1/models") => (
                200,
                json!({"data": [
                    {"id": "qwen-flash"},
                    {"id": "qwen-small", "max_model_len": 131_072},
                ]}),
            ),
            ("POST", "/unload") => {
                if st.loaded.take().is_some() {
                    free.fetch_add(12 * GB, Ordering::SeqCst);
                }
                (200, json!({}))
            }
            _ => (404, json!({})),
        }
    }
}

fn fake_strata(state: Arc<Mutex<StrataState>>, free: Arc<AtomicU64>) -> Fake {
    Fake::start(strata_route(state, free))
}

/// The model file the llama.cpp fakes serve, and the name they list it under.
const GGUF: &str = "C:/models/example-30b-q4_k_m.gguf";
const LLAMA_MODEL: &str = "example-30b-q4_k_m";

/// A llama.cpp server: `/health` says 503 for its first `loading` asks, then 200; it serves one
/// model, runs a 128k window and answers the token count of the messages route.
fn llama_route(loading: u32) -> impl Fn(&Req) -> (u16, Value) + Send + Sync + 'static {
    llama_route_with(loading, Arc::new(AtomicU64::new(131_072)))
}

/// The same server, running with the window `window` holds when asked (a restart with other
/// launch words changes it).
fn llama_route_with(
    loading: u32,
    window: Arc<AtomicU64>,
) -> impl Fn(&Req) -> (u16, Value) + Send + Sync + 'static {
    let left = Mutex::new(loading);
    move |r| match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/health") => {
            let mut l = left.lock().unwrap();
            if *l > 0 {
                *l -= 1;
                (
                    503,
                    json!({"error": {"code": 503, "message": "Loading model", "type": "unavailable_error"}}),
                )
            } else {
                (200, json!({"status": "ok"}))
            }
        }
        ("GET", "/v1/models") => (
            200,
            json!({"object": "list", "data": [{"id": LLAMA_MODEL, "object": "model", "meta": {"n_ctx_train": 262_144}}]}),
        ),
        ("GET", "/props") => (
            200,
            json!({"default_generation_settings": {"n_ctx": window.load(Ordering::SeqCst)}}),
        ),
        ("GET", "/slots") => (200, json!([{"id": 0, "is_processing": false}])),
        ("POST", "/v1/messages/count_tokens") => (200, json!({"input_tokens": 3})),
        _ => (404, json!({})),
    }
}

/// A llama.cpp server's settings: started by Helm when `program` is given, else only talked to.
fn llama_input(url: &str, program: Option<&str>) -> ServerInput {
    ServerInput {
        id: Some("llama".into()),
        name: "Llama".into(),
        kind: LocalServerKind::Llamacpp,
        base_url: url.into(),
        enabled: true,
        model: None,
        auto_start: true,
        folder: None,
        preset: None,
        chat_cap: None,
        program: program.map(str::to_owned),
        model_file: program.map(|_| GGUF.to_owned()),
        draft_file: None,
        args: None,
        need_gb: Some(8),
    }
}

/// The stand-in starter: it never launches a process. It records what it was asked to start
/// (server, folder, preset) and, when the test has armed one, runs that — usually taking a
/// staged fake's listener and bringing the "server" up on the address the settings hold.
/// What a start was asked for: the server, and the folder and preset it should launch with.
type StartCall = (String, Option<String>, Option<String>);

#[derive(Default)]
struct TestStarter {
    calls: Mutex<Vec<StartCall>>,
    armed: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// The servers it was asked to stop (a recorded llama.cpp process as `<server>#<pid>`).
    stops: Mutex<Vec<String>>,
    /// Whether each start was handed the server's key.
    keyed: Mutex<Vec<bool>>,
    /// When set, the check before a start refuses with this sentence (a Strata whose dry run
    /// plans a download).
    refuse: Mutex<Option<String>>,
}

impl TestStarter {
    fn arm_once(&self, f: impl FnOnce() + Send + 'static) {
        *self.armed.lock().unwrap() = Some(Box::new(f));
    }
    fn calls(&self) -> Vec<StartCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl crate::starter::ServerStarter for TestStarter {
    fn preflight(&self, _s: &crate::settings::Server) -> Result<(), String> {
        match self.refuse.lock().unwrap().clone() {
            Some(why) => Err(why),
            None => Ok(()),
        }
    }

    fn start(
        &self,
        s: &crate::settings::Server,
        key: Option<&str>,
    ) -> Result<crate::starter::Started, String> {
        self.calls
            .lock()
            .unwrap()
            .push((s.id.clone(), s.folder.clone(), s.preset.clone()));
        self.keyed.lock().unwrap().push(key == Some(KEY));
        match self.armed.lock().unwrap().take() {
            Some(f) => {
                f();
                // A llama.cpp start is recorded as a real one would be: a made-up process.
                let launched =
                    (s.kind == LocalServerKind::Llamacpp).then(|| crate::launched::Launched {
                        pid: 4242,
                        created: 7,
                        program: s.program.clone().unwrap_or_default(),
                    });
                Ok(crate::starter::Started {
                    child: None,
                    launched,
                })
            }
            None => Err("nothing was armed to start in this test".into()),
        }
    }

    fn stop_launched(
        &self,
        s: &crate::settings::Server,
        rec: &crate::launched::Launched,
    ) -> Result<crate::launched::Ended, String> {
        self.stops
            .lock()
            .unwrap()
            .push(format!("{}#{}", s.id, rec.pid));
        Ok(crate::launched::Ended::Stopped)
    }

    fn stop(&self, s: &crate::settings::Server) -> Result<crate::starter::Stopped, String> {
        self.stops.lock().unwrap().push(s.id.clone());
        Ok(crate::starter::Stopped::Done)
    }
}

/// The stand-in restart task: records `end` and `run`, never runs anything.
#[derive(Default)]
struct TestTask(Mutex<Vec<(String, String)>>);

impl crate::task::RestartTask for TestTask {
    fn end(&self, name: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(("end".into(), name.into()));
        Ok(())
    }
    fn run(&self, name: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(("run".into(), name.into()));
        Ok(())
    }
}

/// The stand-in for stopping chats: records each stop and marks the chat idle at once.
struct TestChats {
    db: Arc<Database>,
    stops: Mutex<Vec<(String, String)>>,
    /// Each word on what a chat waits for on the graphics card.
    waits: Mutex<Vec<(String, Option<String>)>>,
}

impl crate::service::ChatControl for TestChats {
    fn stop(&self, chat_id: &str, note: &str) {
        self.stops
            .lock()
            .unwrap()
            .push((chat_id.into(), note.into()));
        self.db
            .write(|tx| tx.execute("UPDATE chats SET status = 'idle' WHERE id = ?1", [chat_id]))
            .unwrap();
    }
    fn stop_limit(&self) -> Duration {
        Duration::from_secs(2)
    }
    fn card_wait(&self, chat_id: &str, why: Option<&str>) {
        self.waits
            .lock()
            .unwrap()
            .push((chat_id.into(), why.map(str::to_owned)));
    }
    /// A GPU hold ended: the stand-in only records that messages waiting for the card were told
    /// to go over.
    fn dispatch_held(&self) {
        self.stops
            .lock()
            .unwrap()
            .push(("flush".into(), "-".into()));
    }
}

/// A fake process list.
struct TestProcs(Mutex<Vec<String>>);

impl crate::games::ProcessNames for TestProcs {
    fn names(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// The free memory the card reports, and how many times it was asked.
struct FakeGpu(Arc<AtomicU64>, Arc<AtomicU64>);

impl Gpu for FakeGpu {
    fn free_bytes(&self) -> Option<u64> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Some(self.0.load(Ordering::SeqCst))
    }
}

/// The stand-in script runner: it records every run (the phase, the model, the script and the
/// chat) and answers what the test has set.
#[derive(Default)]
struct TestRunner {
    runs: Mutex<Vec<(String, String, String, String)>>,
    answer: Mutex<Option<String>>,
}

impl crate::scripts::ScriptRunner for TestRunner {
    fn run(&self, script: &str, env: &[(&str, String)], _limit: Duration) -> Result<(), String> {
        let var = |k: &str| {
            env.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        self.runs.lock().unwrap().push((
            var("HELM_LOCAL_PHASE"),
            var("HELM_LOCAL_MODEL"),
            script.to_owned(),
            var("HELM_LOCAL_CHAT"),
        ));
        match self.answer.lock().unwrap().clone() {
            Some(why) => Err(why),
            None => Ok(()),
        }
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    svc: Option<Arc<LocalService>>,
    db: Arc<Database>,
    free: Arc<AtomicU64>,
    reads: Arc<AtomicU64>,
    sink: Arc<RecordingSink>,
    starter: Arc<TestStarter>,
    task: Arc<TestTask>,
    runner: Arc<TestRunner>,
    keychain: Arc<MemoryKeychain>,
    memory_wait: Duration,
}

fn rig() -> Rig {
    rig_waiting(Duration::from_millis(200))
}

/// A rig whose memory check waits `memory_wait` for memory to come free.
fn rig_waiting(memory_wait: Duration) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = MigrationRegistry::new();
    helm_chats::register_migrations(&mut reg);
    crate::register_migrations(&mut reg);
    let db = Arc::new(Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap());
    let mut r = Rig {
        svc: None,
        _dir: dir,
        db,
        free: Arc::new(AtomicU64::new(4 * GB)),
        reads: Arc::default(),
        sink: Arc::default(),
        starter: Arc::default(),
        task: Arc::default(),
        runner: Arc::default(),
        keychain: Arc::default(),
        memory_wait,
    };
    r.svc = Some(r.service());
    r
}

impl Rig {
    /// A service over this rig's database, keys, card and stand-ins, as Helm builds one at start.
    fn service(&self) -> Arc<LocalService> {
        self.service_with(|svc| svc)
    }

    fn service_with(&self, with: impl FnOnce(LocalService) -> LocalService) -> Arc<LocalService> {
        let events: Arc<dyn EventSink> = self.sink.clone();
        Arc::new(with(
            LocalService::new(
                self.db.clone(),
                CredentialStore::new(
                    &self._dir.path().join("credentials"),
                    "p",
                    self.keychain.clone(),
                ),
                events,
                Arc::new(FakeGpu(self.free.clone(), self.reads.clone())),
                self._dir.path().join("catalogue").join("local.json"),
            )
            .with_timings(Timings {
                memory_wait: self.memory_wait,
                memory_poll: Duration::from_millis(20),
                start_wait: Duration::from_secs(2),
                start_poll: Duration::from_millis(20),
                load_wait: Duration::from_secs(2),
            })
            .with_starter(self.starter.clone())
            .with_task(self.task.clone())
            .with_scripts(self.runner.clone()),
        ))
    }

    /// The service the test drives.
    fn svc(&self) -> &Arc<LocalService> {
        self.svc.as_ref().expect("built in rig_waiting")
    }

    /// Wait until no unload or turn back on is running.
    fn settle(&self) {
        wait_for("the unload to finish", || !self.svc().lock_view().working);
    }
}

fn servers(strata: &str, ollama: &str) -> Changes {
    let input = |id: &str, name: &str, kind, url: &str| ServerInput {
        id: Some(id.into()),
        name: name.into(),
        kind,
        base_url: url.into(),
        enabled: true,
        chat_cap: None,
        model: None,
        auto_start: true,
        folder: None,
        preset: None,
        program: None,
        model_file: None,
        draft_file: None,
        args: None,
        need_gb: None,
    };
    Changes {
        servers: Some(vec![
            input("strata", "Strata", LocalServerKind::Strata, strata),
            input("ollama", "Ollama", LocalServerKind::Ollama, ollama),
        ]),
        ..Default::default()
    }
}

fn turn(server: &str, model: &str) -> LocalTurn {
    LocalTurn {
        chat_id: "c-new".into(),
        server_id: server.into(),
        model: model.into(),
        launched: None,
        in_use: Vec::new(),
        lane: helm_chats::local::Lane::Typed,
    }
}

fn busy_chat(db: &Database, id: &str, title: &str, provider: &str, model: &str) {
    busy_chat_with_state(db, id, title, provider, model, None);
}

/// A running chat, with the live state its row holds (`None` writes no state row at all): a chat
/// answering is the `"generating"` state, a chat waiting at the start `"queued"`.
fn busy_chat_with_state(
    db: &Database,
    id: &str,
    title: &str,
    provider: &str,
    model: &str,
    state: Option<serde_json::Value>,
) {
    db.write(|tx| -> rusqlite::Result<()> {
        tx.execute(
            "INSERT OR IGNORE INTO projects(id, name, created_at) VALUES ('p', 'P', 1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO chats(id, project_id, title, status, provider, model, created_at, updated_at)
             VALUES (?1, 'p', ?2, 'running', ?3, ?4, 1, 1)",
            rusqlite::params![id, title, provider, model],
        )?;
        if let Some(s) = state {
            tx.execute(
                "INSERT INTO chat_activity(chat_id, last_activity_at, state) VALUES (?1, 1, ?2)
                 ON CONFLICT(chat_id) DO UPDATE SET state = excluded.state",
                rusqlite::params![id, s.to_string()],
            )?;
        }
        Ok(())
    })
    .unwrap();
}

fn wait_for(what: &str, f: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(3);
    while !f() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_catalogue_is_asked_for_only_on_request_and_keys_stay_hidden() {
    let r = rig();
    let ollama = Arc::new(Mutex::new(OllamaState {
        installed: vec![
            ("qwen3:8b".into(), 5 * GB),
            ("llama3:latest".into(), 4 * GB),
            ("qwen3:8b-helm-32k".into(), 5 * GB),
        ],
        loaded: vec!["llama3:latest".into()],
    }));
    let strata = Arc::new(Mutex::new(StrataState {
        loaded: Some("qwen-flash".into()),
    }));
    let (o, s) = (
        fake_ollama(ollama.clone()),
        fake_strata(strata, r.free.clone()),
    );
    r.svc().save(&servers(&s.base, &o.base)).unwrap();

    // Reading the catalogue, the state and the settings contacts nobody.
    assert!(r.svc().catalogue(false).is_empty());
    let state = r.svc().view();
    assert_eq!(state.servers.len(), 2);
    assert_eq!(
        (o.total(), s.total()),
        (0, 0),
        "nothing is asked until someone asks"
    );

    // Without the key Strata refuses; the picker still gets Ollama's models.
    let rows = r.svc().catalogue(true);
    let names: Vec<&str> = rows.iter().map(|m| m.model.as_str()).collect();
    assert_eq!(
        names,
        ["qwen3:8b", "llama3:latest"],
        "Helm's own variants are hidden"
    );
    let q = &rows[0];
    assert_eq!(q.id, "local/ollama/qwen3:8b");
    assert_eq!(q.server, "Ollama");
    assert_eq!(
        q.context_tokens,
        Some(40_960),
        "the model's own limit, under the setting"
    );
    assert_eq!(
        (q.loaded, q.reachable, q.size_bytes),
        (Some(false), true, Some(5 * GB))
    );
    assert_eq!(
        rows[1].context_tokens,
        Some(65_536),
        "the setting, under the model's limit"
    );
    assert_eq!(rows[1].loaded, Some(true));
    let view = r.svc().view();
    assert_eq!(view.servers[0].reachable, Some(false));
    assert!(view.servers[0]
        .note
        .as_deref()
        .unwrap()
        .contains("refused the key"));
    assert!(!view.servers[0].has_key);

    // Names: a default from the model's own name, the user's own name over it, cleared by empty
    // text, and a refused one changes nothing.
    let id = "local/ollama/qwen3:8b".to_owned();
    let names = |r: &Rig| -> Vec<String> {
        r.svc()
            .catalogue(false)
            .into_iter()
            .map(|m| m.name)
            .collect()
    };
    assert_eq!(names(&r), ["Qwen 3", "Llama 3"]);
    assert_eq!((view.alias_max, view.best_for_max), (40, 80));
    assert_eq!(view.model_names[0].default_name, "Qwen 3");
    let alias = |text: &str| Changes {
        aliases: Some([(id.clone(), text.to_owned())].into()),
        ..Default::default()
    };
    let saved = r.svc().save(&alias("  My coder  ")).unwrap();
    assert_eq!(saved.model_names[0].alias.as_deref(), Some("My coder"));
    assert_eq!(names(&r), ["My coder", "Llama 3"]);
    assert_eq!(
        r.svc().catalogue(false)[0].model,
        "qwen3:8b",
        "the server's name stays"
    );
    for bad in [
        "x".repeat(41),
        "two
lines"
            .to_owned(),
    ] {
        assert!(r.svc().save(&alias(&bad)).is_err());
    }
    let elsewhere = Changes {
        aliases: Some([("claude-opus".to_owned(), "No".to_owned())].into()),
        ..Default::default()
    };
    assert!(
        r.svc().save(&elsewhere).is_err(),
        "only a local model can be named"
    );
    assert_eq!(names(&r)[0], "My coder");
    let cleared = r.svc().save(&alias("")).unwrap();
    assert_eq!(cleared.model_names[0].alias, None);
    assert_eq!(names(&r), ["Qwen 3", "Llama 3"]);

    // The line under a model in the picker: the user's own, else its family's, else a plain fact.
    let lines = |r: &Rig| -> Vec<String> {
        r.svc()
            .catalogue(false)
            .into_iter()
            .map(|m| m.best_for)
            .collect()
    };
    // Neither a small Qwen 3 nor Llama has a shipped line (see the name table test for those that do).
    assert_eq!(lines(&r), ["Runs on this PC", "Runs on this PC"]);
    assert_eq!(
        (
            cleared.model_names[0].default_best_for.as_str(),
            cleared.model_names[1].default_best_for.as_str()
        ),
        ("", ""),
        "a model with no shipped line says so, for the card"
    );
    let best_for = |id: &str, text: &str| Changes {
        best_for: Some([(id.to_owned(), text.to_owned())].into()),
        ..Default::default()
    };
    let llama_id = cleared.model_names[1].id.clone();
    let saved = r
        .svc()
        .save(&best_for(&llama_id, "  Best for chat  "))
        .unwrap();
    assert_eq!(
        saved.model_names[1].best_for.as_deref(),
        Some("Best for chat")
    );
    assert_eq!(lines(&r), ["Runs on this PC", "Best for chat"]);
    for bad in [
        "x".repeat(81),
        "two
lines"
            .to_owned(),
    ] {
        assert!(r.svc().save(&best_for(&llama_id, &bad)).is_err());
    }
    assert!(
        r.svc().save(&best_for("claude-opus", "No")).is_err(),
        "only a local model gets a line"
    );
    r.svc().save(&best_for(&llama_id, "")).unwrap();
    assert_eq!(lines(&r)[1], "Runs on this PC");

    // The key goes to Strata as a bearer token and to nobody else; no result carries it.
    r.svc().set_key("strata", &format!("  {KEY} ")).unwrap();
    assert!(r.svc().set_key("nope", "x").is_err());
    assert!(r.svc().set_key("strata", "two\nlines").is_err());
    let rows = r.svc().catalogue(true);
    let strata_row = rows
        .iter()
        .find(|m| m.kind == LocalServerKind::Strata)
        .unwrap();
    assert_eq!(strata_row.id, "local/strata/qwen-flash");
    assert_eq!(
        (
            strata_row.context_tokens,
            strata_row.loaded,
            strata_row.reachable
        ),
        (Some(262_144), Some(true), true),
        "a model that does not name its window takes the server's from /health"
    );
    let small = rows.iter().find(|m| m.model == "qwen-small").unwrap();
    assert_eq!(
        small.context_tokens,
        Some(131_072),
        "a model that names its own window keeps it"
    );
    assert!(
        o.log.lock().unwrap().iter().all(|q| q.auth.is_empty()),
        "Ollama never sees Strata's key"
    );
    let shown = serde_json::to_string(&r.svc().view()).unwrap();
    assert!(!shown.contains(KEY) && r.svc().view().servers[0].has_key);
    // The cache is on disk and survives a restart.
    assert!(r.svc().catalogue(false).len() >= 3);
    assert!(r._dir.path().join("catalogue").join("local.json").is_file());

    // Test reports a sentence either way.
    let t = r.svc().test("ollama").unwrap();
    assert!(
        t.ok && t.message.contains("2 models") && t.models == Some(2),
        "{t:?}"
    );
    r.svc().forget_key("strata").unwrap();
    assert!(!r.svc().test("strata").unwrap().ok);
    assert!(r.svc().test("nope").is_err());

    // A server that stops answering stays listed, greyed, with a reason.
    r.svc().save(&servers(&s.base, &dead_url())).unwrap();
    let rows = r.svc().catalogue(true);
    let gone = rows.iter().find(|m| m.model == "qwen3:8b").unwrap();
    assert!(!gone.reachable && gone.loaded.is_none());
    assert!(!gone.startable, "Ollama is never started by Helm");
    assert!(r.svc().view().servers[1]
        .note
        .as_deref()
        .unwrap()
        .contains("did not answer"));

    // A Strata that is down but allowed to be started stays choosable in the picker, and a
    // refresh starts it. First nothing is armed to start it, and that comes through plainly.
    let mut staged = Fake::bind();
    let (staged_log, staged_listener) = (staged.log.clone(), staged.listener.take().unwrap());
    r.svc().save(&servers(&staged.base, &o.base)).unwrap();
    r.svc().set_key("strata", KEY).unwrap();
    let rows = r.svc().catalogue(true);
    let q = rows.iter().find(|m| m.model == "qwen-flash").unwrap();
    assert!(!q.reachable && q.startable, "down, but it starts when used");
    let calls = r.starter.calls();
    assert_eq!(calls.len(), 1, "the refresh asked to start it once");
    assert_eq!(calls[0], ("strata".into(), None, None));
    assert!(r.svc().view().servers[0]
        .note
        .as_deref()
        .unwrap()
        .contains("could not be started"));
    // A Strata whose dry run plans a download is never launched, whoever asks: a refresh, Test
    // or a turn on a model it listed. Each says why.
    let why = "Strata was not started: its preset Solo would first download about 78.0 GB.";
    *r.starter.refuse.lock().unwrap() = Some(why.into());
    r.svc().catalogue(true);
    assert_eq!(r.svc().view().servers[0].note.as_deref(), Some(why));
    let t = r.svc().test("strata").unwrap();
    assert!(!t.ok && t.message == why, "{t:?}");
    assert_eq!(
        r.svc()
            .prepare(&turn("strata", "qwen-flash"), &|_| {})
            .unwrap_err(),
        why
    );
    assert_eq!(r.starter.calls().len(), 1, "nothing more was launched");
    *r.starter.refuse.lock().unwrap() = None;
    // Arm the starter: it brings the fake up on the very address the settings hold, and the
    // folder and preset saved with the server reach it.
    let staged_log2 = staged_log.clone();
    let free2 = r.free.clone();
    r.starter.arm_once(move || {
        serve(
            staged_listener,
            strata_route(Arc::new(Mutex::new(StrataState { loaded: None })), free2),
            staged_log2,
        )
    });
    let mut tuned = servers(&staged.base, &o.base);
    let si = &mut tuned.servers.as_mut().unwrap()[0];
    si.folder = Some("C:/strata-test".into());
    si.preset = Some("Fast".into());
    r.svc().save(&tuned).unwrap();
    let rows = r.svc().catalogue(true);
    let q = rows.iter().find(|m| m.model == "qwen-flash").unwrap();
    assert!(
        q.reachable && q.loaded == Some(false) && !q.startable,
        "started and answering, nothing loaded: {q:?}"
    );
    assert_eq!(
        r.starter.calls().last().unwrap(),
        &(
            "strata".into(),
            Some("C:/strata-test".into()),
            Some("Fast".into())
        ),
        "the starter is told which folder and preset to use"
    );
    assert!(staged_log
        .lock()
        .unwrap()
        .iter()
        .any(|q| q.method == "GET" && q.path == "/health"));
    // With start switched off a down Strata just reports: no picker row to start and no launch.
    let started = r.starter.calls().len();
    let mut no_start = servers(&dead_url(), &o.base);
    no_start.servers.as_mut().unwrap()[0].auto_start = false;
    r.svc().save(&no_start).unwrap();
    let rows = r.svc().catalogue(true);
    let gone = rows.iter().find(|m| m.model == "qwen-flash").unwrap();
    assert!(!gone.reachable && !gone.startable);
    assert!(r.svc().view().servers[0]
        .note
        .as_deref()
        .unwrap()
        .contains("did not answer"));
    assert_eq!(r.starter.calls().len(), started, "nothing was launched");
    // Test starts it too, and reports what the server says about itself.
    let mut staged2 = Fake::bind();
    let (staged2_log, staged2_listener) = (staged2.log.clone(), staged2.listener.take().unwrap());
    let free3 = r.free.clone();
    r.starter.arm_once(move || {
        serve(
            staged2_listener,
            strata_route(Arc::new(Mutex::new(StrataState { loaded: None })), free3),
            staged2_log,
        )
    });
    r.svc().save(&servers(&staged2.base, &o.base)).unwrap();
    let t = r.svc().test("strata").unwrap();
    assert!(t.ok && t.message.contains("nothing is loaded"), "{t:?}");
    assert_eq!(r.starter.calls().len(), started + 1, "Test started it");
    r.svc().save(&servers(&s.base, &o.base)).unwrap();
    // Switching a server off hides its models; removing one also removes its key.
    let mut off = servers(&s.base, &o.base);
    off.servers.as_mut().unwrap()[1].enabled = false;
    r.svc().save(&off).unwrap();
    assert!(r
        .svc()
        .catalogue(false)
        .iter()
        .all(|m| m.kind == LocalServerKind::Strata));
    assert!(r.sink.kinds().iter().any(|k| k == "local_models"));

    // The test override: release builds ignore it; `off` and a bad address contact nobody.
    for (raw, debug, want) in [
        (None, true, None),
        (Some("off"), false, None),
        (Some("off"), true, Some(Override::Off)),
        (
            Some("http://127.0.0.1:9"),
            true,
            Some(Override::Url("http://127.0.0.1:9".into())),
        ),
        (Some("http://example.com:9"), true, Some(Override::Off)),
        (Some(" "), true, None),
    ] {
        assert_eq!(override_from(raw, debug), want, "{raw:?} {debug}");
    }
    let conn = crate::net::Conn {
        base: crate::net::OFF.into(),
        key: None,
    };
    let err = crate::net::Http::default()
        .get(&conn, "/health", crate::net::QUICK)
        .unwrap_err();
    assert!(matches!(err, crate::net::NetError::Unreachable(_)));
}

/// Whether the model server is working on something (and, where it names one, how many wait) is
/// read from the single-slot server only: Ollama answers several requests at once and is never
/// asked. The fake answers in the shape Strata speaks — a bare list of slots with
/// `is_processing` — and the slot count is never mistaken for a waiting line.
/// A server without that answer simply says nothing.
#[test]
fn only_the_single_slot_server_is_asked_what_it_is_busy_with() {
    let r = rig();
    let strata = Fake::start(|req| {
        if req.auth != format!("Bearer {KEY}") {
            return (401, json!({"error": "bad key"}));
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/health") => (200, json!({"status": "ok", "loaded": null})),
            ("GET", "/v1/models") => (200, json!({"data": []})),
            ("GET", "/slots") => (
                200,
                json!([{"id": 0, "index": 0, "is_processing": true, "n_prompt_tokens": 37}]),
            ),
            _ => (404, json!({})),
        }
    });
    let ollama = fake_ollama(Arc::new(Mutex::new(OllamaState::default())));
    r.svc().save(&servers(&strata.base, &ollama.base)).unwrap();
    r.svc().set_key("strata", KEY).unwrap();

    let q = r.svc().queue("strata").expect("the slot answer arrives");
    assert!(q.busy, "one request is being answered");
    assert_eq!(
        q.queued, None,
        "a bare slot list names no waiting line: one slot is not one waiter"
    );
    assert_eq!(strata.calls("GET", "/slots").len(), 1);

    // Ollama answers several requests at once: never asked, and says nothing.
    assert_eq!(r.svc().queue("ollama"), None);
    assert!(ollama.calls("GET", "/slots").is_empty());
    // A server the settings do not know says nothing either.
    assert_eq!(r.svc().queue("nope"), None);

    // A server with no slot answer (an older build) says nothing — and a failed read changes
    // nothing about its standing: it is still up, and still listed.
    let plain = Fake::start(strata_route(
        Arc::new(Mutex::new(StrataState { loaded: None })),
        r.free.clone(),
    ));
    r.svc().save(&servers(&plain.base, &ollama.base)).unwrap();
    assert_eq!(r.svc().queue("strata"), None, "no route: no answer");
    assert!(
        r.svc()
            .catalogue(true)
            .iter()
            .any(|m| m.kind == LocalServerKind::Strata && m.reachable),
        "the missing slot answer says nothing about reachability"
    );
}

#[test]
fn a_turn_gets_its_model_ready_and_the_memory_checked_first() {
    let r = rig();
    let ollama = Arc::new(Mutex::new(OllamaState {
        installed: vec![
            ("qwen3:8b".into(), 5 * GB),
            ("qwen3:8b-helm-32k".into(), 5 * GB),
        ],
        loaded: vec![],
    }));
    let strata = Arc::new(Mutex::new(StrataState {
        loaded: Some("qwen-flash".into()),
    }));
    let (o, s) = (
        fake_ollama(ollama.clone()),
        fake_strata(strata.clone(), r.free.clone()),
    );
    r.svc().save(&servers(&s.base, &o.base)).unwrap();
    r.svc().set_key("strata", KEY).unwrap();
    // A loading line calls a model what the picker does: here, the name the user gave it.
    r.svc()
        .save(&Changes {
            aliases: Some([("local/ollama/qwen3:8b".to_owned(), "My coder".to_owned())].into()),
            ..Default::default()
        })
        .unwrap();
    let lines = Mutex::new(Vec::<String>::new());
    let progress = |l: &str| lines.lock().unwrap().push(l.to_owned());
    let ledger = || -> Vec<(String, String, String, i64)> {
        r.db.snapshot(|tx| {
            let mut st = tx.prepare(
                "SELECT server_id, name, base, context FROM local_model_variants ORDER BY name",
            )?;
            let got = st
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, rusqlite::Error>(got)
        })
        .unwrap()
    };
    let made_row = || {
        vec![(
            "ollama".to_owned(),
            "qwen3:8b-helm-64k".to_owned(),
            "qwen3:8b".to_owned(),
            65_536,
        )]
    };

    // 1. A model that needs 6 GB with 4 free: Strata's idle model is unloaded, the variant made
    //    for the context setting, the older one removed, the model loaded with Helm's keep-alive.
    let mut t = turn("ollama", "qwen3:8b");
    t.in_use = vec!["somebody-else:1b-helm-8k".into()];
    let name = r.svc().prepare(&t, &progress).unwrap();
    assert_eq!(name, "qwen3:8b-helm-64k");
    assert_eq!(lines.lock().unwrap().as_slice(), ["Loading My coder…"]);
    assert_eq!(s.calls("POST", "/unload").len(), 1);
    let made = o.calls("POST", "/api/create");
    assert_eq!(
        made[0].body,
        json!({"model": "qwen3:8b-helm-64k", "from": "qwen3:8b", "parameters": {"num_ctx": 65_536}, "stream": false})
    );
    let removed = o.calls("DELETE", "/api/delete");
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].body, json!({"model": "qwen3:8b-helm-32k"}));
    let load = &o.calls("POST", "/api/generate")[0];
    assert_eq!(
        (
            load.body["model"].as_str(),
            load.body["keep_alive"].as_str()
        ),
        (Some("qwen3:8b-helm-64k"), Some("15m"))
    );
    assert!(load.body.get("prompt").is_none(), "loading sends no prompt");
    assert_eq!(
        ledger(),
        made_row(),
        "the variant Helm just made is on the ledger, and the older one it removed — which Helm \
         never made — leaves no row"
    );

    // 1b. A launched variant of another model (the chat's model was just changed, its worker is
    //     still closing) is not the one to prepare: this model gets its own variant.
    let mut t = turn("ollama", "qwen3:8b");
    t.launched = Some("llama3-helm-64k".into());
    assert_eq!(r.svc().prepare(&t, &progress).unwrap(), "qwen3:8b-helm-64k");

    // 2. Already loaded: no line, no check, only the keep-alive timer is set again. A variant a
    //    worker still uses is never removed.
    lines.lock().unwrap().clear();
    ollama
        .lock()
        .unwrap()
        .installed
        .push(("qwen3:8b-helm-16k".into(), 5 * GB));
    let mut t = turn("ollama", "qwen3:8b");
    t.launched = Some("qwen3:8b-helm-64k".into());
    t.in_use = vec!["qwen3:8b-helm-16k".into()];
    assert_eq!(r.svc().prepare(&t, &progress).unwrap(), "qwen3:8b-helm-64k");
    assert!(lines.lock().unwrap().is_empty());
    assert_eq!(
        o.calls("DELETE", "/api/delete").len(),
        1,
        "the variant in use stays"
    );
    assert_eq!(s.calls("POST", "/unload").len(), 1);

    // 3. Strata's model is mid-reply in another chat: no turn, and nothing of Strata's is unloaded.
    ollama.lock().unwrap().loaded.clear();
    strata.lock().unwrap().loaded = Some("qwen-flash".into());
    r.free.store(4 * GB, Ordering::SeqCst);
    busy_chat(&r.db, "c-busy", "Refactor parser", "strata", "qwen-flash");
    let loads_before = o.calls("POST", "/api/generate").len();
    let why = r
        .svc()
        .prepare(&turn("ollama", "qwen3:8b"), &progress)
        .unwrap_err();
    assert_eq!(
        why,
        "My coder can't load while Strata is answering in Refactor parser. Send again when it finishes."
    );
    assert_eq!(
        s.calls("POST", "/unload").len(),
        1,
        "a model that is answering is left alone"
    );
    assert_eq!(o.calls("POST", "/api/generate").len(), loads_before);

    // 3a. A chat only queued at the start is not answering: Strata's model, with no chat but a
    //     queued one on it, is unloaded to make room as any idle model is.
    let set_status = |id: &str, status: &str| {
        r.db.write(|tx| {
            tx.execute(
                "UPDATE chats SET status = ?2 WHERE id = ?1",
                rusqlite::params![id, status],
            )
        })
        .unwrap();
    };
    set_status("c-busy", "idle");
    busy_chat_with_state(
        &r.db,
        "c-queued",
        "Waiting chat",
        "strata",
        "qwen-flash",
        Some(json!({"kind": "queued", "ahead": 1})),
    );
    let unloads = s.calls("POST", "/unload").len();
    assert_eq!(
        r.svc().prepare(&turn("ollama", "qwen3:8b"), &progress),
        Ok("qwen3:8b-helm-64k".to_owned()),
        "a queued chat does not hold a turn"
    );
    assert_eq!(s.calls("POST", "/unload").len(), unloads + 1);

    // 3b. Before a picture, only a chat that is answering keeps its model loaded and is named;
    //     a model with only a queued chat on it is unloaded, and that chat is never named.
    strata.lock().unwrap().loaded = Some("qwen-flash".into());
    busy_chat_with_state(
        &r.db,
        "c-generating",
        "Answering chat",
        "ollama",
        "qwen3:8b",
        Some(json!({"kind": "generating", "since": 1})),
    );
    //     Each line names the image model and says plainly when nothing is needed.
    let said = r.svc().make_room_for_pictures("c-picture", "Model P");
    assert!(
        said.iter().any(|l| l.ends_with(
            " is answering in Answering chat, so Model P may take longer. Nothing to do."
        )),
        "the answering chat is named: {said:?}"
    );
    assert!(
        said.iter()
            .any(|l| l.starts_with("Unloaded ") && l.ends_with(" to make room for Model P.")),
        "the model with only a queued chat is unloaded: {said:?}"
    );
    assert!(
        !said.iter().any(|l| l.contains("Waiting chat")),
        "the queued chat is not named: {said:?}"
    );
    for id in ["c-queued", "c-generating"] {
        set_status(id, "idle");
    }
    set_status("c-busy", "running");
    ollama.lock().unwrap().loaded.clear();

    // 4. Strata: its model loads on the first request, so only the line and the check happen.
    let mut mine = turn("strata", "qwen-flash");
    mine.chat_id = "c-busy".into();
    strata.lock().unwrap().loaded = Some("qwen-flash".into());
    lines.lock().unwrap().clear();
    assert_eq!(r.svc().prepare(&mine, &progress).unwrap(), "qwen-flash");
    assert!(lines.lock().unwrap().is_empty(), "already loaded");
    strata.lock().unwrap().loaded = None;
    assert_eq!(r.svc().prepare(&mine, &progress).unwrap(), "qwen-flash");
    assert_eq!(lines.lock().unwrap().as_slice(), ["Loading Qwen…"]);

    // 4a. A model Strata does not list is never named: the turn is refused before any request
    //     names it (naming it would make Strata fetch it), whether something is loaded or not.
    for loaded in [None, Some("qwen-flash")] {
        strata.lock().unwrap().loaded = loaded.map(str::to_owned);
        lines.lock().unwrap().clear();
        assert_eq!(
            r.svc()
                .prepare(&turn("strata", "qwen-gone"), &progress)
                .unwrap_err(),
            "Qwen Gone is not on Strata's list (it serves Qwen Flash, Qwen Small). Pick one of those, or check the server in Settings > Local models."
        );
        assert!(lines.lock().unwrap().is_empty(), "nothing started loading");
    }
    strata.lock().unwrap().loaded = None;

    // 4b. A Strata that is not running at all is started for the turn, on the address the
    //     settings hold; the loading line appears just as it does when a loaded model waits.
    let mut staged = Fake::bind();
    let (staged_log, staged_listener) = (staged.log.clone(), staged.listener.take().unwrap());
    let staged_log2 = staged_log.clone();
    let free2 = r.free.clone();
    let started = r.starter.calls().len();
    r.starter.arm_once(move || {
        serve(
            staged_listener,
            strata_route(Arc::new(Mutex::new(StrataState { loaded: None })), free2),
            staged_log2,
        )
    });
    r.svc().save(&servers(&staged.base, &o.base)).unwrap();
    // Its list never seen, a Strata that is down is not started for a model: a start would load
    // (and fetch) whatever is named.
    assert!(r
        .svc()
        .prepare(&turn("strata", "qwen-flash"), &progress)
        .unwrap_err()
        .contains("did not list its models"));
    assert_eq!(r.starter.calls().len(), started, "nothing was started");
    // Seen once (while it answered at the old address), the model it listed is started for.
    r.svc().save(&servers(&s.base, &o.base)).unwrap();
    r.svc().catalogue(true);
    r.svc().save(&servers(&staged.base, &o.base)).unwrap();
    lines.lock().unwrap().clear();
    let got = r
        .svc()
        .prepare(&turn("strata", "qwen-flash"), &progress)
        .unwrap();
    assert_eq!(got, "qwen-flash");
    assert_eq!(
        r.starter.calls().len(),
        started + 1,
        "the turn started the server first"
    );
    assert!(staged_log
        .lock()
        .unwrap()
        .iter()
        .any(|q| q.path == "/health"));
    assert_eq!(
        lines.lock().unwrap().as_slice(),
        ["Starting Strata…", "Loading Qwen Flash…"],
        "the turn was told a start was happening, then proceeded as an ordinary Strata turn"
    );
    r.svc().save(&servers(&s.base, &o.base)).unwrap();

    // 5. After a turn the timer is set again, but only for a model that is still loaded.
    ollama
        .lock()
        .unwrap()
        .loaded
        .push("qwen3:8b-helm-64k".into());
    let before = o.calls("POST", "/api/generate").len();
    r.svc().finished("c-new", "ollama", "qwen3:8b-helm-64k");
    wait_for("the keep-alive reset", || {
        o.calls("POST", "/api/generate").len() > before
    });
    ollama.lock().unwrap().loaded.clear();
    let before = o.calls("POST", "/api/generate").len();
    r.svc().finished("c-new", "ollama", "qwen3:8b-helm-64k");
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        o.calls("POST", "/api/generate").len(),
        before,
        "an unloaded model is not loaded again"
    );

    // 6. Problems read as sentences, and a server that is off or gone starts no turn.
    assert!(r
        .svc()
        .prepare(&turn("ollama", "missing:1b"), &progress)
        .unwrap_err()
        .contains("not installed"));
    assert!(r
        .svc()
        .prepare(&turn("nope", "x"), &progress)
        .unwrap_err()
        .contains("not set up"));
    r.svc().save(&servers(&s.base, &dead_url())).unwrap();
    assert!(r
        .svc()
        .prepare(&turn("ollama", "qwen3:8b"), &progress)
        .unwrap_err()
        .contains("did not answer"));
    assert_eq!(
        ledger(),
        made_row(),
        "the ledger holds only what Helm made: re-preparing an existing variant, a variant in use, \
         and failed prepares add no rows"
    );

    // 7. What a worker is launched with: the key (or a stand-in), the window and lean tools.
    r.svc().save(&servers(&s.base, &o.base)).unwrap();
    let launch = r.svc().server("ollama", "qwen3:8b-helm-64k", None).unwrap();
    assert_eq!(
        (launch.base_url.as_str(), launch.key.as_str()),
        (o.base.as_str(), "local")
    );
    assert_eq!(
        (launch.context_tokens, launch.max_output_tokens, launch.lean),
        (Some(65_536), Some(16_384), true)
    );
    let launch = r.svc().server("strata", "qwen-flash", None).unwrap();
    assert_eq!(launch.key, KEY);
    assert!(
        !format!("{launch:?}").contains(KEY),
        "a launch never prints its key"
    );
    assert!(r.svc().knows("strata") && !r.svc().knows("other"));
    let mut off = servers(&s.base, &o.base);
    off.servers.as_mut().unwrap()[0].enabled = false;
    r.svc().save(&off).unwrap();
    assert!(r
        .svc()
        .server("strata", "qwen-flash", None)
        .unwrap_err()
        .contains("switched off"));
    let none = settings::LocalSettings::default();
    assert_eq!(none.compare_with.key(), "sonnet");
}

#[test]
fn the_speech_reserve_never_unloads_on_its_own() {
    // A load always unloads the idle model on the other server, whatever the free memory. The
    // reserve is waited for only when the model did not fit and something was unloaded to make
    // room: then the wait for it to come free as well shows as more reads of the card, once
    // speech-to-text is set up. Strata's idle model hands back 12 GB when it goes; an Ollama
    // model needs 1.2 times its size.
    for (free_gb, model_gb, reserve_gb, set_up, unloads, waits) in [
        // Fits: Strata's idle model still goes, but the reserve is not waited for.
        (7, 5, 2, true, 1, false),
        (7, 5, 0, true, 1, false),
        // Does not fit: Strata's model goes; 16 GB is then more than enough either way.
        (4, 5, 2, true, 1, false),
        (4, 5, 2, false, 1, false),
        // 25 GB after the unload: enough for the 24 GB model, short of it plus the reserve.
        (13, 20, 2, true, 1, true),
        (13, 20, 0, true, 1, false),
        (13, 20, 2, false, 1, false),
    ] {
        let r = rig();
        let ollama = Arc::new(Mutex::new(OllamaState {
            installed: vec![("big:7b".into(), model_gb * GB)],
            loaded: vec![],
        }));
        let strata = Arc::new(Mutex::new(StrataState {
            loaded: Some("qwen-flash".into()),
        }));
        let (o, s) = (fake_ollama(ollama), fake_strata(strata, r.free.clone()));
        r.svc().save(&servers(&s.base, &o.base)).unwrap();
        r.svc().set_key("strata", KEY).unwrap();
        r.svc()
            .save(&Changes {
                speech_reserve_gb: Some(reserve_gb),
                ..Default::default()
            })
            .unwrap();
        r.svc().set_speech_probe(Arc::new(move || set_up));
        r.free.store(free_gb * GB, Ordering::SeqCst);
        r.svc().prepare(&turn("ollama", "big:7b"), &|_| {}).unwrap();
        let row = format!(
            "{free_gb} GB free, {model_gb} GB model, {reserve_gb} GB reserve, set up {set_up}"
        );
        assert_eq!(s.calls("POST", "/unload").len(), unloads, "{row}");
        assert_eq!(r.reads.load(Ordering::SeqCst) > 2, waits, "{row}");
    }

    // Strata's reported window is believed only between 4k and 1M tokens.
    for (reported, want) in [
        (json!(262_144), Some(262_144)),
        (json!(4_096), Some(4_096)),
        (json!(1_000_000), Some(1_000_000)),
        (json!(4_095), None),
        (json!(5_000_000), None),
        (json!(18_446_744_073_709_u64), None),
        (json!("big"), None),
    ] {
        let health = Fake::start(move |_| {
            (
                200,
                json!({"status": "ok", "max_context": reported.clone()}),
            )
        });
        let conn = crate::net::Conn {
            base: health.base.clone(),
            key: None,
        };
        assert_eq!(
            crate::servers::strata_context(&crate::net::Http::default(), &conn),
            want
        );
    }
}

/// While local models are unloaded every load path refuses with the lock's sentence, and no server
/// is asked anything: not a turn on either kind, a worker's start, a refresh, a Test, the queue,
/// the keep-alive after a turn, nor a Strata that is down and set to start when needed. A load
/// that was already waiting for memory when the lock landed gives up at once.
#[test]
fn while_unloaded_nothing_loads_and_no_server_is_asked() {
    let r = rig_waiting(Duration::from_secs(5));
    let ollama = Arc::new(Mutex::new(OllamaState {
        installed: vec![("qwen3:8b".into(), 5 * GB)],
        loaded: vec![],
    }));
    let strata = Arc::new(Mutex::new(StrataState { loaded: None }));
    let (o, s) = (
        fake_ollama(ollama.clone()),
        fake_strata(strata, r.free.clone()),
    );
    r.svc().save(&servers(&s.base, &o.base)).unwrap();
    r.svc().set_key("strata", KEY).unwrap();
    assert!(r.svc().catalogue(true).iter().all(|m| m.reachable));

    // Embedding: one vector per text, a missing model and a server that cannot embed in words.
    let two = ["a".to_owned(), "b".to_owned()];
    assert_eq!(
        r.svc().embed("ollama", "nomic-embed-text", &two).unwrap(),
        vec![vec![0.5, -0.5]; 2]
    );
    assert!(r
        .svc()
        .embed("ollama", "other", &two)
        .unwrap_err()
        .contains("does not have the model other"));
    assert!(r
        .svc()
        .embed("strata", "nomic-embed-text", &two)
        .unwrap_err()
        .contains("cannot embed"));
    assert!(!r.svc().local_chat_busy());

    // A turn waiting for memory that will not come (nothing idle to unload, 4 GB free, 6 needed)
    // stops waiting when the lock lands, long before its 5 s are up.
    let waiting = {
        let svc = r.svc().clone();
        std::thread::spawn(move || {
            let t0 = Instant::now();
            (
                svc.prepare(&turn("ollama", "qwen3:8b"), &|_| {}),
                t0.elapsed(),
            )
        })
    };
    wait_for("the turn to wait for memory", || {
        r.reads.load(Ordering::SeqCst) >= 2
    });
    let view = r.svc().unload().unwrap();
    assert_eq!((view.state, view.working), (LockKind::Manual, true));
    let (got, took) = waiting.join().unwrap();
    assert_eq!(got.unwrap_err(), MANUAL_TEXT);
    assert!(took < Duration::from_secs(3), "{took:?}");
    r.settle();
    assert!(
        ollama.lock().unwrap().loaded.is_empty(),
        "the waiting turn loaded nothing"
    );

    let before = (o.total(), s.total());
    let nothing = |_: &str| {};
    let refused: Vec<(&str, Result<(), String>)> = vec![
        (
            "a turn on Ollama",
            r.svc()
                .prepare(&turn("ollama", "qwen3:8b"), &nothing)
                .map(drop),
        ),
        (
            "a turn on Strata",
            r.svc()
                .prepare(&turn("strata", "qwen-flash"), &nothing)
                .map(drop),
        ),
        (
            "a worker's start",
            r.svc()
                .server("ollama", "qwen3:8b-helm-64k", None)
                .map(drop),
        ),
        (
            "an embed",
            r.svc().embed("ollama", "nomic-embed-text", &two).map(drop),
        ),
        ("a Test", {
            let t = r.svc().test("strata").unwrap();
            if t.ok {
                Ok(())
            } else {
                Err(t.message)
            }
        }),
        ("a refresh", {
            let rows = r.svc().catalogue(true);
            assert!(!rows.is_empty(), "the cached rows stay listed");
            assert!(rows
                .iter()
                .all(|m| !m.reachable && !m.startable && m.loaded == Some(false)));
            assert!(
                !r.svc().server_notes().iter().any(|n| n == MANUAL_TEXT),
                "the picker marks the lock itself"
            );
            Err(r.svc().notes()[0].clone())
        }),
    ];
    for (what, got) in refused {
        assert_eq!(got.unwrap_err(), MANUAL_TEXT, "{what}");
    }
    assert_eq!(r.svc().queue("strata"), None);
    ollama.lock().unwrap().loaded = vec!["qwen3:8b-helm-64k".into()];
    r.svc().finished("c-new", "ollama", "qwen3:8b-helm-64k");
    std::thread::sleep(Duration::from_millis(100));
    // A Strata that is down and would start when needed is not started.
    r.svc().save(&servers(&dead_url(), &o.base)).unwrap();
    assert_eq!(
        r.svc()
            .prepare(&turn("strata", "qwen-flash"), &nothing)
            .unwrap_err(),
        MANUAL_TEXT
    );
    assert!(!r.svc().catalogue(true)[0].startable);
    // A source chat about to open asks nobody which model is loaded: it opens on the usual
    // default.
    r.svc()
        .save(&Changes {
            source_models: Some(SourceModels {
                telegram: vec![SourceEntry {
                    model: "local/ollama/qwen3:8b".into(),
                    effort: None,
                }],
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r.svc().source_pick(ChatSource::Telegram, Who::Person), None);
    assert!(!r.svc().can_run("local/ollama/qwen3:8b"));
    assert_eq!(
        (o.total(), s.total()),
        before,
        "no server was asked anything"
    );
    assert!(r.starter.calls().is_empty(), "nothing was started");
}

/// Unload from start to finish: the lock first, then the restart task paused, the busy local
/// chat stopped with a line in it, every model on every server unloaded and Strata stopped. It
/// survives a restart of Helm, which unloads once more; turning models back on undoes the
/// pause, and a game on the list sets and lifts its own lock.
#[test]
fn unload_frees_the_card_and_turning_back_on_undoes_it() {
    let r = rig();
    let ollama = Arc::new(Mutex::new(OllamaState {
        installed: vec![("qwen3:8b".into(), 5 * GB)],
        loaded: vec!["qwen3:8b-helm-64k".into(), "other:1b".into()],
    }));
    let strata = Arc::new(Mutex::new(StrataState {
        loaded: Some("qwen-flash".into()),
    }));
    let (o, s) = (
        fake_ollama(ollama.clone()),
        fake_strata(strata.clone(), r.free.clone()),
    );
    let pause = r._dir.path().join("paused.flag");
    let mut setup = servers(&s.base, &o.base);
    setup.restart_task = Some("Model Restart".into());
    setup.pause_file = Some(pause.to_string_lossy().into_owned());
    r.svc().save(&setup).unwrap();
    r.svc().set_key("strata", KEY).unwrap();
    let chats = Arc::new(TestChats {
        db: r.db.clone(),
        stops: Mutex::default(),
        waits: Mutex::default(),
    });
    r.svc().attach_chats(chats.clone());
    busy_chat(&r.db, "c-busy", "Refactor parser", "strata", "qwen-flash");
    busy_chat(&r.db, "c-claude", "Plan", "claude", "opus");
    assert_eq!(r.svc().lock_view().state, LockKind::On);
    // The button needs a server that is on and has shown a model: switched on alone is not
    // enough, and reading the view asks no server.
    let asked = (o.total(), s.total());
    assert!(!r.svc().lock_view().any_local, "on, but no model seen yet");
    assert_eq!((o.total(), s.total()), asked);
    r.svc().refresh();
    assert!(r.svc().lock_view().any_local, "a model is in the catalogue");

    // 1. Unload.
    let view = r.svc().unload().unwrap();
    assert_eq!(
        (view.state, view.working, view.any_local),
        (LockKind::Manual, true, true)
    );
    r.settle();
    assert_eq!(
        chats.stops.lock().unwrap().as_slice(),
        [("c-busy".to_owned(), crate::lock::STOPPED_TEXT.to_owned())],
        "only the local chat is stopped, and it is told why"
    );
    let dropped: Vec<Value> = o
        .calls("POST", "/api/generate")
        .into_iter()
        .filter(|q| q.body["keep_alive"] == json!(0))
        .map(|q| q.body["model"].clone())
        .collect();
    assert_eq!(
        dropped,
        [json!("qwen3:8b-helm-64k"), json!("other:1b")],
        "every resident model, Helm's or not"
    );
    assert_eq!(s.calls("POST", "/unload").len(), 1);
    assert_eq!(r.starter.stops.lock().unwrap().as_slice(), ["strata"]);
    assert_eq!(
        r.task.0.lock().unwrap().as_slice(),
        [("end".to_owned(), "Model Restart".to_owned())]
    );
    assert!(std::fs::read_to_string(&pause)
        .unwrap()
        .contains("Paused by Helm"));
    assert_eq!(
        r.svc().lock_view().report,
        [
            "Wrote the pause file.",
            "Paused the restart task \"Model Restart\".",
            "Stopped 1 local-model chat.",
            "Strata's model was unloaded and its server stopped.",
            "Ollama unloaded 2 models.",
        ]
    );
    assert!(r.sink.kinds().iter().any(|k| k == "local_lock"));
    assert_eq!(r.svc().unload().unwrap_err(), ALREADY_UNLOADED);

    // 2. Helm restarts: still unloaded, and the start-up pass unloads again without stopping
    //    chats (none are running yet).
    strata.lock().unwrap().loaded = Some("qwen-flash".into());
    let again = r.service();
    assert!(matches!(again.lock_state(), LockState::Manual { .. }));
    again.resume();
    assert_eq!(s.calls("POST", "/unload").len(), 2);
    assert_eq!(r.starter.stops.lock().unwrap().len(), 2);
    assert_eq!(chats.stops.lock().unwrap().len(), 1);
    assert!(!again.lock_view().working);

    // 3. Turn back on: the task runs again, the pause file goes, and turns load again.
    let view = r.svc().reload();
    assert_eq!((view.state, view.working), (LockKind::On, false));
    assert_eq!(view.report[0], "Local models are back on.");
    assert_eq!(
        r.task.0.lock().unwrap().last().unwrap(),
        &("run".to_owned(), "Model Restart".to_owned())
    );
    assert!(!pause.exists());
    assert!(r
        .svc()
        .prepare(&turn("ollama", "qwen3:8b"), &|_| {})
        .is_ok());

    // 4. A game on the list sets a game lock at its first sighting, and lifts it once it has been
    //    gone for the delay. Turning models back on during the game holds until it closes.
    let mut games = Changes {
        games: Some(vec!["SomeGame".into()]),
        game_lift_minutes: Some(2),
        ..Default::default()
    };
    r.svc().save(&games).unwrap();
    let procs = TestProcs(Mutex::new(vec![
        "explorer.exe".into(),
        "somegame.EXE".into(),
    ]));
    let t0 = 1_000_000;
    r.svc().game_tick(&procs, t0);
    r.settle();
    let view = r.svc().lock_view();
    assert_eq!(
        (view.state, view.game.as_deref(), view.lift_minutes),
        (LockKind::Game, Some("somegame.exe"), 2)
    );
    assert_eq!(
        r.svc().prepare(&turn("ollama", "qwen3:8b"), &|_| {}).unwrap_err(),
        "GPU reserved while somegame.exe is running: local models are unloaded. They come back 2 minutes after it closes, or turn them back on in Settings > Local models > Graphics card."
    );
    procs.0.lock().unwrap().clear();
    r.svc().game_tick(&procs, t0 + 60_000);
    assert_eq!(r.svc().lock_view().state, LockKind::Game, "not yet");
    r.svc().game_tick(&procs, t0 + 120_000);
    assert_eq!(r.svc().lock_view().state, LockKind::On, "lifted");
    *procs.0.lock().unwrap() = vec!["somegame.exe".into()];
    r.svc().game_tick(&procs, t0 + 130_000);
    r.settle();
    assert_eq!(r.svc().reload().state, LockKind::On);
    r.svc().game_tick(&procs, t0 + 145_000);
    assert_eq!(
        r.svc().lock_view().state,
        LockKind::On,
        "turned back on during the game: it holds"
    );
    // A game lock whose list is emptied is lifted when Helm starts.
    procs.0.lock().unwrap().clear();
    r.svc().game_tick(&procs, t0 + 160_000);
    *procs.0.lock().unwrap() = vec!["somegame.exe".into()];
    r.svc().game_tick(&procs, t0 + 175_000);
    r.settle();
    assert_eq!(r.svc().lock_view().state, LockKind::Game);
    games.games = Some(Vec::new());
    r.svc().save(&games).unwrap();
    let restarted = r.service();
    restarted.resume();
    assert_eq!(restarted.lock_view().state, LockKind::On);

    // 5. Unload during a game keeps the lock past the game: it becomes manual, keeping its time,
    //    with no second unloading; a further Unload is refused.
    games.games = Some(vec!["SomeGame".into()]);
    restarted.save(&games).unwrap();
    *procs.0.lock().unwrap() = vec!["somegame.exe".into()];
    restarted.game_tick(&procs, t0 + 215_000);
    wait_for("the unload to finish", || !restarted.lock_view().working);
    let unloads = o.calls("POST", "/api/generate").len();
    let view = restarted.lock_view();
    assert_eq!(view.state, LockKind::Game);
    let upgraded = restarted.unload().unwrap();
    assert_eq!(
        (upgraded.state, upgraded.since, upgraded.working),
        (LockKind::Manual, view.since, false)
    );
    assert_eq!(o.calls("POST", "/api/generate").len(), unloads);
    assert_eq!(restarted.unload().unwrap_err(), ALREADY_UNLOADED);
    procs.0.lock().unwrap().clear();
    restarted.game_tick(&procs, t0 + 215_000 + 10 * 60_000);
    assert_eq!(
        restarted.lock_view().state,
        LockKind::Manual,
        "the game closing leaves it"
    );
}

#[test]
fn a_game_on_the_list_locks_and_lifts_by_the_table() {
    use crate::games::{next, Action, Watch};
    let manual = LockState::Manual { since: 0 };
    let game = LockState::Game {
        since: 0,
        game: "somegame.exe".into(),
    };
    let list: &[String] = &["SomeGame".to_owned()];
    let none: &[String] = &[];
    let min = 60_000;
    let at = |t: i64| Some(t);
    let overridden = Watch {
        overridden: vec!["somegame.exe".into()],
        ..Default::default()
    };
    // (what, lock, watch before, processes seen, now, list, want)
    type Row<'a> = (
        &'a str,
        LockState,
        Watch,
        Vec<&'a str>,
        i64,
        &'a [String],
        Action,
    );
    let rows: Vec<Row> = vec![
        (
            "first sighting",
            LockState::On,
            Watch::default(),
            vec!["somegame.exe"],
            0,
            list,
            Action::Lock("somegame.exe".into()),
        ),
        (
            "case and a missing .exe still match",
            LockState::On,
            Watch::default(),
            vec!["SOMEGAME"],
            0,
            list,
            Action::Lock("somegame.exe".into()),
        ),
        (
            "another program",
            LockState::On,
            Watch::default(),
            vec!["other.exe"],
            0,
            list,
            Action::Nothing,
        ),
        (
            "a manual lock wins",
            manual.clone(),
            Watch::default(),
            vec!["somegame.exe"],
            0,
            list,
            Action::Nothing,
        ),
        (
            "still running",
            game.clone(),
            Watch {
                last_seen: at(0),
                ..Default::default()
            },
            vec!["somegame.exe"],
            10 * min,
            list,
            Action::Nothing,
        ),
        (
            "gone for less than the delay",
            game.clone(),
            Watch {
                last_seen: at(0),
                ..Default::default()
            },
            vec![],
            5 * min - 1,
            list,
            Action::Nothing,
        ),
        (
            "gone for the delay",
            game.clone(),
            Watch {
                last_seen: at(0),
                ..Default::default()
            },
            vec![],
            5 * min,
            list,
            Action::Lift,
        ),
        (
            "a manual lock does not lift",
            manual.clone(),
            Watch {
                last_seen: at(0),
                ..Default::default()
            },
            vec![],
            60 * min,
            list,
            Action::Nothing,
        ),
        (
            "the override holds while it runs",
            LockState::On,
            overridden.clone(),
            vec!["somegame.exe"],
            0,
            list,
            Action::Nothing,
        ),
        (
            "an empty list lifts a game lock",
            game.clone(),
            Watch::default(),
            vec!["somegame.exe"],
            0,
            none,
            Action::Lift,
        ),
        (
            "an empty list leaves a manual lock",
            manual,
            Watch::default(),
            vec![],
            0,
            none,
            Action::Nothing,
        ),
    ];
    for (what, lock, mut watch, seen, now, games, want) in rows {
        let seen: Vec<String> = seen.into_iter().map(str::to_owned).collect();
        assert_eq!(
            next(&lock, &mut watch, &seen, now, games, 5),
            want,
            "{what}"
        );
    }
    // Turning models back on overrides the games running at the last read (and the lock's own),
    // not one that starts afterwards.
    let mut w = Watch::default();
    next(
        &LockState::On,
        &mut w,
        &["somegame.exe".into()],
        0,
        &["somegame.exe".to_owned(), "other.exe".to_owned()],
        5,
    );
    w.override_running(&LockState::Manual { since: 0 });
    assert_eq!(
        next(&LockState::On, &mut w, &["somegame.exe".into()], 1, list, 5),
        Action::Nothing
    );
    assert_eq!(
        next(
            &LockState::On,
            &mut w,
            &["somegame.exe".into(), "other.exe".into()],
            2,
            &["somegame.exe".to_owned(), "other.exe".to_owned()],
            5
        ),
        Action::Lock("other.exe".into())
    );
    // An override ends when its game closes: seen again, it locks.
    let mut w = overridden;
    assert_eq!(
        next(&LockState::On, &mut w, &[], 0, list, 5),
        Action::Nothing
    );
    assert!(w.overridden.is_empty());
    assert_eq!(
        next(&LockState::On, &mut w, &["somegame.exe".into()], 1, list, 5),
        Action::Lock("somegame.exe".into())
    );
    // The real process list holds this test's own program.
    let me = std::env::current_exe().unwrap();
    let me = crate::games::norm(&me.file_name().unwrap().to_string_lossy());
    let names: Vec<String> = crate::games::ProcessNames::names(&crate::games::SystemProcesses)
        .iter()
        .map(|n| crate::games::norm(n))
        .collect();
    assert!(
        names
            .iter()
            .any(|n| me.starts_with(n.trim_end_matches(".exe"))),
        "{me} not among {} processes",
        names.len()
    );
}

#[test]
fn a_models_default_name_drops_what_does_not_tell_it_apart() {
    use crate::names::{default_alias, default_aliases};
    for (raw, want) in [
        ("qwen3.8-flash-next-iq3_s", "Qwen 3.8"),
        ("qwen3:32b", "Qwen 3"),
        ("qwen3:8b-instruct-q4_K_M", "Qwen 3"),
        ("llama3.2:latest", "Llama 3.2"),
        ("hf.co/org/llama:3b", "Llama 3B"),
        ("llama-3.1-8b-instruct-q8_0.gguf", "Llama 3.1"),
        ("gpt-oss-20b", "Gpt 20B"),
        ("gemma-3-27b-it-q4-k-m", "Gemma 3"),
        ("mistral", "Mistral"),
        ("12345", "12345"),
        ("", ""),
    ] {
        assert_eq!(default_alias(raw), want, "{raw}");
    }
    // Names that come out the same take their model's next distinguishing word, one at a time.
    assert_eq!(
        default_aliases(&[
            "qwen3.8-flash-next-iq3_s",
            "qwen3.8-coder-iq3_s",
            "qwen3.8-flash-iq3_s",
            "llama3:latest",
        ]),
        [
            "Qwen 3.8 Flash Next",
            "Qwen 3.8 Coder",
            "Qwen 3.8 Flash",
            "Llama 3"
        ],
    );
    // The size comes back as the first tell-apart word when it is all that differs.
    assert_eq!(
        default_aliases(&["qwen3:8b", "qwen3:32b", "llama3:latest"]),
        ["Qwen 3 8B", "Qwen 3 32B", "Llama 3"]
    );
    // The same model on two servers cannot be told apart by its name, and does not loop.
    assert_eq!(
        default_aliases(&["qwen3:8b", "qwen3:8b"]),
        ["Qwen 3", "Qwen 3"]
    );
    // A shipped "best for" line only for the models it was written for, not every model of a family.
    let coding = Some("Best for coding and long-running tasks");
    for (raw, want) in [
        ("qwen4-35b-a3b-q4_k_m.gguf", coding),
        ("qwen4.1:32b", coding),
        ("qwen4", coding),
        ("qwen4:4b", None),
        ("qwen3.8-flash-next-iq3_s", None),
        ("qwen3:32b", None),
        ("example-30b-q4_k_m", None),
        ("llama3.2:latest", None),
        ("", None),
    ] {
        assert_eq!(crate::names::default_best_for(raw), want, "{raw}");
    }
}

/// The graphics-card hold belongs to the chat that set it: another chat cannot clear it, a restart
/// brings it back with its owner and end time, and the watch's tidy lifts it when its owner ends
/// or its time passes — handing over whatever waited for the card.
#[test]
fn a_gpu_hold_has_an_owner_survives_a_restart_and_lifts_on_its_own() {
    let r = rig();
    let chats = Arc::new(TestChats {
        db: r.db.clone(),
        stops: Mutex::new(Vec::new()),
        waits: Mutex::default(),
    });
    r.svc().attach_chats(chats.clone());
    let made_chat = |id: &str| {
        r.db.write(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO projects(id, name, created_at) VALUES ('p', 'P', 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO chats(id, project_id, title, status, created_at, updated_at)
                     VALUES (?1, 'p', ?2, 'idle', 1, 1)",
                rusqlite::params![id, id],
            )
        })
        .unwrap();
    };

    // A hold set by a chat names it as the owner.
    made_chat("owner-1");
    let view = r
        .svc()
        .set_hold("Benchmark running", Some(2.0), Some("owner-1".into()))
        .unwrap();
    assert_eq!(view.hold_reason.as_deref(), Some("Benchmark running"));
    assert_eq!(view.hold_by.as_deref(), Some("owner-1"), "the chat's title");
    assert_eq!(
        r.svc().gpu_hold().unwrap().owner.as_deref(),
        Some("owner-1")
    );
    // Another chat may end it (and says so by calling release); then the owner sets it again.
    r.svc().clear_hold(Some("some-other-chat")).unwrap();
    assert!(r.svc().gpu_hold().is_none(), "any chat may end a hold");
    r.svc()
        .set_hold("Benchmark running", Some(2.0), Some("owner-1".into()))
        .unwrap();
    // A second chat's set while the hold is live names the call that ends it, and changes nothing.
    let why = r
        .svc()
        .set_hold("Mine now", None, Some("other-chat".into()))
        .unwrap_err();
    assert!(why.contains("app_gpu release"), "{why}");
    assert_eq!(
        r.svc().gpu_hold().unwrap().reason,
        "Benchmark running",
        "the refusal changed nothing"
    );

    // A restart: a fresh service over the same database reads the hold back, owner and all.
    let svc2 = r.service();
    svc2.attach_chats(chats.clone());
    let held = svc2.gpu_hold().expect("the hold outlives the restart");
    assert_eq!(held.reason, "Benchmark running");
    assert_eq!(held.owner.as_deref(), Some("owner-1"));
    // A tidy while all is well changes nothing.
    svc2.hold_tick(helm_core::now_ms());
    assert!(svc2.gpu_hold().is_some());

    // The owner's chat is archived: the next tidy lifts the hold, clears the row for good, and
    // tells the chats to hand over what waited.
    r.db.write(|tx| tx.execute("UPDATE chats SET archived = 1 WHERE id = 'owner-1'", []))
        .unwrap();
    svc2.hold_tick(helm_core::now_ms());
    assert!(
        svc2.gpu_hold().is_none(),
        "a hold whose owner ended is gone"
    );
    assert_eq!(
        *chats.stops.lock().unwrap(),
        vec![("flush".into(), "-".into()), ("flush".into(), "-".into())],
        "once when another chat ended the first hold, once when the owner's chat ended"
    );
    let svc3 = r.service();
    assert_eq!(svc3.hold.peek(), None, "and its stored row went with it");

    // A hold the person set from the app is ended like any other: by a chat's release, or by the
    // app's.
    let svc4 = r.service();
    svc4.attach_chats(chats.clone());
    svc4.set_hold("Movie night", None, None).unwrap();
    assert!(svc4.gpu_hold().unwrap().owner.is_none());
    // A chat's set while the person's hold is on names the call that ends it.
    assert!(
        svc4.set_hold("My job now", None, Some("some-chat".into()))
            .unwrap_err()
            .contains("app_gpu release"),
        "the person's hold stands until it is released"
    );
    svc4.clear_hold(Some("any-chat")).unwrap();
    assert!(
        svc4.gpu_hold().is_none(),
        "a chat may end a hold the person set"
    );
    svc4.set_hold("Movie night", None, None).unwrap();
    svc4.clear_hold(None).unwrap();
    assert!(svc4.gpu_hold().is_none());

    // Time passing lifts a hold the same way, even if nothing read it since it ran out.
    made_chat("owner-2");
    svc4.set_hold("Soak test", Some(0.5), Some("owner-2".into()))
        .unwrap();
    assert!(svc4.gpu_hold().is_some());
    svc4.hold_tick(helm_core::now_ms() + 3_600_000);
    assert!(svc4.gpu_hold().is_none(), "the two-hour note ran out");
    let svc5 = r.service();
    assert_eq!(svc5.hold.peek(), None, "its row is cleared as well");

    // A hold whose owner vanished from the table reads as no hold at once (not only at a tidy).
    made_chat("owner-3");
    svc4.set_hold("Deep clean", Some(1.0), Some("owner-3".into()))
        .unwrap();
    r.db.write(|tx| tx.execute("DELETE FROM chats WHERE id = 'owner-3'", []))
        .unwrap();
    assert!(svc4.gpu_hold().is_none());
    svc4.hold_tick(helm_core::now_ms());
    let svc6 = r.service();
    assert_eq!(svc6.hold.peek(), None);

    // A roll-over archives the owner row on purpose: the successor keeps the card held, so the
    // hold is not lifted just because the old row went away.
    made_chat("owner-7");
    made_chat("succ-7");
    svc4.set_hold("Long render", Some(1.0), Some("owner-7".into()))
        .unwrap();
    r.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET archived = 1, next_session_id = 'succ-7' WHERE id = 'owner-7'",
            [],
        )
    })
    .unwrap();
    assert!(
        svc4.gpu_hold().is_some(),
        "the chat lives on in its successor"
    );
    svc4.hold_tick(helm_core::now_ms());
    assert_eq!(
        svc4.gpu_hold().map(|h| h.reason),
        Some("Long render".to_owned()),
        "and the tidy agrees"
    );
}

#[test]
fn models_that_cannot_chat_or_are_on_the_hide_list_stay_listed_but_hidden() {
    let r = rig();
    let ollama = Arc::new(Mutex::new(OllamaState {
        installed: vec![
            ("qwen3.5:4b".into(), 3 * GB),
            ("nomic-embed-text".into(), GB / 4),
            ("old-model:1b".into(), GB),
            ("llama3:latest".into(), 4 * GB),
        ],
        loaded: vec![],
    }));
    let strata = Arc::new(Mutex::new(StrataState {
        loaded: Some("qwen-flash".into()),
    }));
    let (o, s) = (
        fake_ollama(ollama.clone()),
        fake_strata(strata, r.free.clone()),
    );
    r.svc().save(&servers(&s.base, &o.base)).unwrap();
    r.svc().set_key("strata", KEY).unwrap();
    let hidden = |r: &Rig| -> Vec<(String, bool)> {
        r.svc()
            .catalogue(false)
            .into_iter()
            .map(|m| (m.model, m.hidden))
            .collect()
    };
    let by = |r: &Rig| -> Vec<(String, Option<String>)> {
        r.svc()
            .view()
            .model_names
            .into_iter()
            .map(|m| (m.model, m.hidden_by))
            .collect()
    };

    // Every model of a server that is on is listed, the loaded and the not loaded alike. The
    // embedding model says so in its capabilities and is hidden; one that says nothing is shown.
    r.svc().catalogue(true);
    let rows = r.svc().catalogue(false);
    assert_eq!(
        rows.iter()
            .filter(|m| m.id.starts_with("local/ollama/"))
            .map(|m| (m.model.as_str(), m.hidden, m.loaded))
            .collect::<Vec<_>>(),
        [
            ("qwen3.5:4b", false, Some(false)),
            ("nomic-embed-text", true, Some(false)),
            ("old-model:1b", false, Some(false)),
            ("llama3:latest", false, Some(false)),
        ]
    );
    assert!(
        rows.iter().any(|m| m.model == "qwen-flash" && !m.hidden),
        "the other server's models are in the one list"
    );
    assert!(by(&r)
        .iter()
        .any(|(m, why)| m == "nomic-embed-text" && why.as_deref() == Some("cannot-chat")));

    // The hide list takes a model's own name, the name the app shows, or its id, in any case and
    // with or without `:latest`; a name on it wins over the capability reason.
    let save = |names: &[&str]| {
        r.svc()
            .save(&Changes {
                hidden: Some(names.iter().map(|n| (*n).to_owned()).collect()),
                ..Default::default()
            })
            .unwrap()
    };
    let state = save(&[
        "QWEN3.5:4B",
        "llama3",
        "local/ollama/old-model:1b",
        "nomic-embed-text",
    ]);
    assert_eq!(state.hidden.len(), 4);
    assert!(hidden(&r)
        .into_iter()
        .filter(|(m, _)| !m.starts_with("qwen-"))
        .all(|(_, h)| h));
    assert_eq!(
        by(&r)
            .into_iter()
            .find(|(m, _)| m == "nomic-embed-text")
            .unwrap()
            .1
            .as_deref(),
        Some("list")
    );
    let shown_name = r
        .svc()
        .view()
        .model_names
        .iter()
        .find(|m| m.model == "qwen-flash")
        .unwrap()
        .default_name
        .clone();
    save(&[shown_name.as_str()]);
    assert!(
        hidden(&r).iter().any(|(m, h)| m == "qwen-flash" && *h),
        "the name the app shows works too: {shown_name}"
    );
    // Clearing the list shows them again, except what the server says cannot chat.
    save(&[]);
    assert_eq!(
        hidden(&r)
            .into_iter()
            .filter(|(_, h)| *h)
            .map(|(m, _)| m)
            .collect::<Vec<_>>(),
        ["nomic-embed-text"]
    );
    assert!(r
        .svc()
        .save(&Changes {
            hidden: Some(vec!["two\nlines".into()]),
            ..Default::default()
        })
        .unwrap_err()
        .contains("one line"));

    // Hidden or not, the embedding model still embeds and a chat can start on the small model.
    let v = r
        .svc()
        .embed("ollama", "nomic-embed-text", &["a".to_owned()])
        .unwrap();
    assert_eq!(v.len(), 1);
    save(&["qwen3.5:4b"]);
    let name = r
        .svc()
        .prepare(&turn("ollama", "qwen3.5:4b"), &|_| {})
        .unwrap();
    assert_eq!(name, "qwen3.5:4b-helm-64k");
    assert!(r.svc().available("ollama") && r.svc().server("ollama", &name, None).is_ok());

    // A server that is switched off lists no models: the picker gets one row naming it.
    assert!(r.svc().off_servers().is_empty());
    let mut off = servers(&s.base, &o.base);
    off.servers.as_mut().unwrap()[1].enabled = false;
    r.svc().save(&off).unwrap();
    assert_eq!(
        r.svc()
            .off_servers()
            .into_iter()
            .map(|s| (s.id, s.name))
            .collect::<Vec<_>>(),
        [("ollama".to_owned(), "Ollama".to_owned())]
    );
    assert!(r
        .svc()
        .catalogue(false)
        .iter()
        .all(|m| !m.id.starts_with("local/ollama/")));
}

#[test]
fn a_models_scripts_run_around_its_turns_and_a_failure_never_blocks_the_chat() {
    let r = rig();
    let ollama = Arc::new(Mutex::new(OllamaState {
        installed: vec![("qwen3.5:4b".into(), 3 * GB), ("qwen3:8b".into(), 5 * GB)],
        loaded: vec![],
    }));
    let strata = Arc::new(Mutex::new(StrataState { loaded: None }));
    let (o, s) = (
        fake_ollama(ollama.clone()),
        fake_strata(strata, r.free.clone()),
    );
    r.free.store(40 * GB, Ordering::SeqCst);
    r.svc().save(&servers(&s.base, &o.base)).unwrap();
    r.svc().set_key("strata", KEY).unwrap();
    let small = "local/ollama/qwen3.5:4b";
    let runs = || r.runner.runs.lock().unwrap().clone();
    let lines = Mutex::new(Vec::<String>::new());
    let progress = |l: &str| lines.lock().unwrap().push(l.to_owned());

    // No model ships with a script. The user's script for the small Qwen runs when a turn needs
    // it loaded, ahead of the load, with the model, the phase and the chat in its environment.
    // Another model runs nothing, and a model that is already loaded does not run it again.
    r.svc().catalogue(true);
    let user = |model: &str, before: &str, after: &str| Changes {
        scripts: Some(
            [(
                format!("local/ollama/{model}"),
                settings::ModelScripts {
                    before: before.into(),
                    after: after.into(),
                },
            )]
            .into(),
        ),
        ..Default::default()
    };
    let scripts_of = |model: &str| {
        r.svc()
            .view()
            .model_names
            .iter()
            .find(|m| m.model == model)
            .map(|m| (m.before_script.clone(), m.after_script.clone()))
            .unwrap()
    };
    assert_eq!(scripts_of("qwen3.5:4b"), (String::new(), String::new()));
    r.svc()
        .save(&user("qwen3.5:4b", "echo before", "echo after"))
        .unwrap();
    assert_eq!(
        scripts_of("qwen3.5:4b"),
        ("echo before".to_owned(), "echo after".to_owned())
    );
    assert_eq!(scripts_of("qwen3:8b"), (String::new(), String::new()));
    r.svc()
        .prepare(&turn("ollama", "qwen3:8b"), &progress)
        .unwrap();
    assert!(runs().is_empty());
    r.svc()
        .prepare(&turn("ollama", "qwen3.5:4b"), &progress)
        .unwrap();
    let got = runs();
    assert_eq!(
        got,
        [(
            "before".to_owned(),
            "qwen3.5:4b".to_owned(),
            "echo before".to_owned(),
            "c-new".to_owned()
        )]
    );
    assert_eq!(
        lines.lock().unwrap().as_slice(),
        [
            "Loading Qwen 3…",
            "Running the script for Qwen 3.5…",
            "Loading Qwen 3.5…"
        ]
    );
    assert!(r
        .svc()
        .view()
        .model_names
        .iter()
        .any(|m| m.model == "qwen3.5:4b"
            && m.script_note.as_deref() == Some("Its script ran before the first message.")));
    // A second chat's turn finds the model loaded: its script is not run again.
    r.svc()
        .prepare(&turn("ollama", "qwen3.5:4b"), &progress)
        .unwrap();
    assert_eq!(runs().len(), 1, "a loaded model does not run its script");

    // A script that fails says so on the loading line and the turn goes ahead on Helm's own
    // memory check.
    ollama.lock().unwrap().loaded.clear();
    *r.runner.answer.lock().unwrap() = Some("exit code 3: boom".into());
    lines.lock().unwrap().clear();
    let name = r
        .svc()
        .prepare(&turn("ollama", "qwen3.5:4b"), &progress)
        .unwrap();
    assert_eq!(name, "qwen3.5:4b-helm-64k");
    let said = lines.lock().unwrap().join(" | ");
    assert!(
        said.contains("The script that runs before Qwen 3.5 loads did not finish (exit code 3: boom). Helm checks memory on its own instead."),
        "{said}"
    );
    assert!(
        !o.calls("POST", "/api/generate").is_empty(),
        "the model still loaded"
    );
    *r.runner.answer.lock().unwrap() = None;

    // The "when finished" script runs after a turn, named by the model's own name, not Helm's
    // variant of it, with the chat in its environment; the user's own script is added, and two
    // empty ones clear a model's.
    r.svc()
        .save(&user("qwen3:8b", "echo before", "echo after"))
        .unwrap();
    let before = runs().len();
    r.svc().finished("c-new", "ollama", "qwen3:8b-helm-64k");
    wait_for("the finished script", || runs().len() == before + 1);
    let last = runs().pop().unwrap();
    assert_eq!(
        (
            last.0.as_str(),
            last.1.as_str(),
            last.2.as_str(),
            last.3.as_str()
        ),
        ("after", "qwen3:8b", "echo after", "c-new")
    );

    // Two chats on one model: the first to finish leaves the script alone, because the other is
    // still mid-turn; the last to finish runs it, once.
    let before = runs().len();
    busy_chat(&r.db, "c-other", "Other", "ollama", "qwen3.5:4b");
    r.svc().finished("c-new", "ollama", "qwen3.5:4b-helm-64k");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        runs().len(),
        before,
        "another chat is still using the model"
    );
    r.db.write(|tx| tx.execute("UPDATE chats SET status = 'idle' WHERE id = 'c-other'", []))
        .unwrap();
    r.svc().finished("c-other", "ollama", "qwen3.5:4b-helm-64k");
    wait_for("the last chat's finished script", || {
        runs().len() == before + 1
    });
    let last = runs().pop().unwrap();
    assert_eq!(
        (last.0.as_str(), last.3.as_str()),
        ("after", "c-other"),
        "run once, for the chat that finished last"
    );
    r.svc().save(&user("qwen3.5:4b", "", " ")).unwrap();
    assert!(!r.svc().settings().scripts.contains_key(small));
    let before = runs().len();
    r.svc()
        .prepare(&turn("ollama", "qwen3.5:4b"), &progress)
        .unwrap();
    r.svc().finished("c-new", "ollama", "qwen3.5:4b-helm-64k");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(runs().len(), before, "an empty script runs nothing");
    assert!(r
        .svc()
        .save(&user("qwen3:8b", &"x".repeat(settings::MAX_SCRIPT + 1), ""))
        .unwrap_err()
        .contains("script"));
}

/// The local model a small job asks: the loaded one while its server is free, one that is busy
/// only for a job nobody waits for, and with none loaded the one Helm can start in the memory that
/// is free. Nothing is unloaded for it.
#[test]
fn a_small_job_takes_the_loaded_model_or_one_that_fits() {
    let r = rig();
    let ollama = Arc::new(Mutex::new(OllamaState {
        installed: vec![("qwen3:8b".into(), 5 * GB)],
        loaded: vec!["qwen3:8b-helm-64k".into()],
    }));
    let o = fake_ollama(ollama.clone());
    let llama_url = dead_url();
    let mut setup = servers(&dead_url(), &o.base);
    setup.servers.as_mut().unwrap()[0].auto_start = false;
    setup
        .servers
        .as_mut()
        .unwrap()
        .push(llama_input(&llama_url, Some("C:/llama/llama-server.exe")));
    r.svc().save(&setup).unwrap();
    r.svc().catalogue(true);
    let pick = |may_load| r.svc().small_job_model(may_load);
    let loaded = Some(("ollama".to_owned(), "qwen3:8b-helm-64k".to_owned()));
    assert_eq!((pick(false), pick(true)), (loaded.clone(), loaded.clone()));

    busy_chat(&r.db, "c-busy", "Busy", "ollama", "qwen3:8b");
    assert_eq!((pick(false), pick(true)), (None, loaded));

    // Nothing loaded: 4 GB are free and it needs 8, then 20 are.
    ollama.lock().unwrap().loaded.clear();
    assert_eq!((pick(false), pick(true)), (None, None));
    assert!(r.starter.calls().is_empty(), "nothing was started");
    r.free.store(20 * GB, Ordering::SeqCst);
    assert_eq!(pick(false), None, "a draft never loads one");
    let addr = llama_url.trim_start_matches("http://").to_owned();
    r.starter.arm_once(move || {
        serve(
            TcpListener::bind(&addr).unwrap(),
            llama_route(0),
            Arc::default(),
        );
    });
    assert_eq!(
        pick(true),
        Some(("llama".to_owned(), LLAMA_MODEL.to_owned()))
    );
    assert_eq!(r.starter.calls().len(), 1);
    // Up now, it is the loaded one.
    r.svc().catalogue(true);
    assert_eq!(
        pick(false),
        Some(("llama".to_owned(), LLAMA_MODEL.to_owned()))
    );
}

/// A llama.cpp server that answers `"loaded": false` holds nothing yet: a chat opens on the model
/// that is loaded, the picker shows this one as not loaded, and a turn loads it with its first
/// request.
#[test]
fn a_llamacpp_server_that_answers_with_nothing_loaded_is_not_a_loaded_model() {
    let r = rig();
    let strata = fake_strata(
        Arc::new(Mutex::new(StrataState {
            loaded: Some("qwen-flash".into()),
        })),
        r.free.clone(),
    );
    let loaded = Arc::new(Mutex::new(false));
    let (said, serving) = (loaded.clone(), llama_route(0));
    let llama = Fake::start(move |q| match q.path.as_str() {
        "/health" => (
            200,
            json!({"status": "ok", "loaded": *said.lock().unwrap()}),
        ),
        _ => serving(q),
    });
    let mut setup = servers(&strata.base, &dead_url());
    let list = setup.servers.as_mut().unwrap();
    list.retain(|s| s.id.as_deref() == Some("strata"));
    list.push(llama_input(&llama.base, None));
    r.svc().save(&setup).unwrap();
    r.svc().set_key("strata", KEY).unwrap();
    let row = || {
        r.svc()
            .catalogue(true)
            .into_iter()
            .find(|m| m.model == LLAMA_MODEL)
            .and_then(|m| m.loaded)
    };
    assert_eq!(row(), Some(false));
    let small = |may_load| r.svc().small_job_model(may_load).map(|(s, _)| s);
    assert_eq!(small(false).as_deref(), Some("strata"));
    assert!(r.svc().test("llama").unwrap().ok);

    let lines = Mutex::new(Vec::<String>::new());
    let progress = |l: &str| lines.lock().unwrap().push(l.to_owned());
    r.svc()
        .prepare(&turn("llama", LLAMA_MODEL), &progress)
        .unwrap();
    assert_eq!(lines.lock().unwrap().len(), 1, "one loading line");
    assert_eq!(strata.calls("POST", "/unload").len(), 1);

    *loaded.lock().unwrap() = true;
    assert_eq!(row(), Some(true));

    // What stands in for a model that went: its family's, wherever that is, else the loaded one.
    let there = format!("local/llama/{LLAMA_MODEL}");
    for (server, model, want) in [
        ("llama", LLAMA_MODEL, None),
        ("llama", "example-13b", Some(there.as_str())),
        ("removed", "qwen-old", Some("local/strata/qwen-flash")),
        ("removed", "other-7b", Some(there.as_str())),
    ] {
        let got = r.svc().stand_in(server, model, true);
        assert_eq!(got.as_deref(), want, "{model}");
    }
}

/// A llama.cpp server Helm manages: a refresh and a Test never start it; a turn frees memory,
/// starts it with its key, waits through its loading, records the process and refuses a model it
/// does not serve; the memory check and an unload stop it only through that record; and one Helm
/// did not start is never started or stopped.
#[test]
fn a_llamacpp_server_starts_for_a_turn_and_stops_by_its_record() {
    let r = rig();
    let strata = Arc::new(Mutex::new(StrataState {
        loaded: Some("qwen-flash".into()),
    }));
    let s = fake_strata(strata.clone(), r.free.clone());
    // Nothing listens at its address until the start brings the fake up there, so every ask
    // before then is refused at once (and none is left queued for the fake to answer later).
    let llama_url = dead_url();
    let llama_log: Arc<Mutex<Vec<Req>>> = Arc::default();
    let mut setup = servers(&s.base, &dead_url());
    setup
        .servers
        .as_mut()
        .unwrap()
        .push(llama_input(&llama_url, Some("C:/llama/llama-server.exe")));
    r.svc().save(&setup).unwrap();
    r.svc().set_key("strata", KEY).unwrap();
    r.svc().set_key("llama", KEY).unwrap();
    let record = || {
        r.db.snapshot(|tx| crate::launched::get(tx, "llama"))
            .unwrap()
    };
    let lines = Mutex::new(Vec::<String>::new());
    let progress = |l: &str| lines.lock().unwrap().push(l.to_owned());

    // 1. Down: a refresh lists the model it would serve as startable, a Test checks the files
    //    (absent here) instead of starting it, and neither starts anything.
    let rows = r.svc().catalogue(true);
    let row = rows
        .iter()
        .find(|m| m.id == format!("local/llama/{LLAMA_MODEL}"))
        .expect("the model it would serve is listed");
    assert_eq!(
        (row.kind, row.reachable, row.startable),
        (LocalServerKind::Llamacpp, false, true)
    );
    let t = r.svc().test("llama").unwrap();
    assert!(
        !t.ok && t.message.contains("program was not found"),
        "{}",
        t.message
    );
    assert!(r.starter.calls().is_empty(), "nothing was started");

    // 2. A model it would not serve is refused before anything starts.
    assert_eq!(
        r.svc()
            .prepare(&turn("llama", "other-model"), &progress)
            .unwrap_err(),
        "Other is not what Llama is serving (it serves Example 30B). Pick Example 30B, or change the server's model file in Settings > Local models."
    );
    assert!(r.starter.calls().is_empty() && lines.lock().unwrap().is_empty());

    // 3. A turn on its model: the idle Strata is unloaded for the 8 GB it needs (4 are free), the
    //    server is started with its key, the turn waits through two 503s, and the process is
    //    recorded.
    let (addr, log) = (
        llama_url.trim_start_matches("http://").to_owned(),
        llama_log.clone(),
    );
    let window = Arc::new(AtomicU64::new(131_072));
    let runs_with = window.clone();
    r.starter.arm_once(move || {
        serve(
            TcpListener::bind(&addr).unwrap(),
            llama_route_with(2, runs_with),
            log,
        );
    });
    assert_eq!(
        r.svc()
            .prepare(&turn("llama", LLAMA_MODEL), &progress)
            .unwrap(),
        LLAMA_MODEL
    );
    assert_eq!(
        s.calls("POST", "/unload").len(),
        1,
        "the idle Strata made room"
    );
    assert_eq!(r.starter.calls().len(), 1);
    assert_eq!(r.starter.keyed.lock().unwrap().as_slice(), [true]);
    assert_eq!(
        lines.lock().unwrap().as_slice(),
        [
            "Starting Llama…".to_owned(),
            "Loading Example 30B…".to_owned()
        ]
    );
    assert_eq!(
        llama_log
            .lock()
            .unwrap()
            .iter()
            .filter(|q| q.path == "/health")
            .count(),
        3,
        "two answers of 503, then ready"
    );
    assert_eq!(record().map(|l| l.pid), Some(4242));

    // 4. Up: the refresh shows it loaded with the window it runs with, which a worker gets; a
    //    model it does not list is refused; its slots are read for the queue; Test says it speaks
    //    the messages route. None of this starts it again.
    let row = r
        .svc()
        .catalogue(true)
        .into_iter()
        .find(|m| m.id == format!("local/llama/{LLAMA_MODEL}"))
        .unwrap();
    assert_eq!(
        (row.reachable, row.loaded, row.context_tokens),
        (true, Some(true), Some(131_072))
    );
    assert_eq!(
        r.svc()
            .server("llama", LLAMA_MODEL, None)
            .unwrap()
            .context_tokens,
        Some(131_072)
    );
    assert!(r
        .svc()
        .prepare(&turn("llama", "other-model"), &progress)
        .unwrap_err()
        .contains("is not what Llama is serving"));
    assert_eq!(r.svc().queue("llama").map(|q| q.busy), Some(false));
    let t = r.svc().test("llama").unwrap();
    assert_eq!(
        (t.ok, t.message.as_str(), t.models),
        (
            true,
            format!("Llama answered: it serves {LLAMA_MODEL}.").as_str(),
            Some(1)
        )
    );
    assert_eq!(r.starter.calls().len(), 1);
    // The most a chat may carry into it is its training maximum (262,144, from its list), larger
    // than the window it runs with.
    assert_eq!(r.svc().ceiling("llama", LLAMA_MODEL), Some(262_144));

    // 4b. Restarted with another window: each turn's check reads it, the next worker is launched
    //     with it, and a window beyond the training maximum (a stretched model) is the ceiling.
    for (runs, ceiling) in [(200_000, 262_144), (350_208, 350_208), (131_072, 262_144)] {
        window.store(runs, Ordering::SeqCst);
        r.svc()
            .prepare(&turn("llama", LLAMA_MODEL), &progress)
            .unwrap();
        assert_eq!(
            (
                r.svc()
                    .server("llama", LLAMA_MODEL, None)
                    .unwrap()
                    .context_tokens,
                r.svc().ceiling("llama", LLAMA_MODEL)
            ),
            (Some(runs), Some(ceiling))
        );
    }
    let llama_row = || {
        r.svc()
            .catalogue(false)
            .into_iter()
            .find(|m| m.id == format!("local/llama/{LLAMA_MODEL}"))
            .unwrap()
    };
    assert_eq!(
        llama_row().loaded,
        Some(true),
        "the turn's check found it ready"
    );

    // 5. A Strata turn that needs the card: the memory check stops the server through its record
    //    (never by name), and the record goes. Its model no longer shows as loaded.
    r.free.store(4 * GB, Ordering::SeqCst);
    r.svc()
        .prepare(&turn("strata", "qwen-flash"), &|_| {})
        .unwrap();
    assert_eq!(r.starter.stops.lock().unwrap().as_slice(), ["llama#4242"]);
    assert_eq!(record(), None);
    assert_eq!(llama_row().loaded, Some(false), "stopped, so not loaded");

    // 6. Unload: with no record, whatever answers there was not started by Helm and is left
    //    running (the fake still answers).
    r.svc().unload().unwrap();
    r.settle();
    let report = r.svc().lock_view().report;
    assert!(
        report
            .iter()
            .any(|l| l == "Llama was left running: Helm did not start it."),
        "{report:?}"
    );
    assert_eq!(
        r.starter.stops.lock().unwrap().as_slice(),
        ["llama#4242", "strata"],
        "only Strata's own stop ran"
    );
    r.svc().reload();

    // 6b. Down (moved to an address nothing answers at), a server Helm starts keeps the training
    //     maximum it last reported, and its window is the one its launch words set now rather
    //     than the last one seen: a switch to it right after an update is held to what it will
    //     really run with.
    let moved = |args: Option<&str>| {
        let mut setup = servers(&s.base, &dead_url());
        let mut down = llama_input(&dead_url(), Some("C:/llama/llama-server.exe"));
        down.args = args.map(str::to_owned);
        setup.servers.as_mut().unwrap().push(down);
        setup
    };
    for (args, window, ceiling) in [
        (None, Some(131_072), Some(262_144)),
        (Some("-c 400000"), Some(400_000), Some(400_000)),
    ] {
        r.svc().save(&moved(args)).unwrap();
        r.svc().catalogue(true);
        assert_eq!(
            (
                llama_row().context_tokens,
                r.svc().ceiling("llama", LLAMA_MODEL)
            ),
            (window, ceiling),
            "{args:?}"
        );
    }
    // A figure the user set for it wins over what the server says.
    let id = format!("local/llama/{LLAMA_MODEL}");
    r.svc()
        .save(&Changes {
            ceilings: Some(std::collections::BTreeMap::from([(id.clone(), 1_000_000)])),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r.svc().ceiling("llama", LLAMA_MODEL), Some(1_000_000));
    assert_eq!(
        r.svc()
            .view()
            .model_names
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.ceiling_tokens),
        Some(1_000_000)
    );

    // 7. A server Helm only talks to (no program) is never started: down, its rows are the last
    //    seen ones, greyed and not startable, and a turn on it only says it did not answer.
    let mut attached = servers(&s.base, &dead_url());
    attached
        .servers
        .as_mut()
        .unwrap()
        .push(llama_input(&dead_url(), None));
    r.svc().save(&attached).unwrap();
    let rows = r.svc().catalogue(true);
    assert!(rows
        .iter()
        .filter(|m| m.kind == LocalServerKind::Llamacpp)
        .all(|m| !m.reachable && !m.startable));
    assert!(r
        .svc()
        .prepare(&turn("llama", LLAMA_MODEL), &|_| {})
        .unwrap_err()
        .contains("did not answer"));
    assert_eq!(r.starter.calls().len(), 1, "never started");
}

/// One local text model holds the card at a time, whatever the free memory: loading on one
/// server unloads (or stops) the model on the other, in both directions. A chat answering on the
/// other model keeps the card until it finishes: the load waits for it, and is then refused,
/// never started beside it.
#[test]
fn one_local_text_model_holds_the_card_at_a_time() {
    let r = rig_waiting(Duration::from_millis(600));
    let strata = Arc::new(Mutex::new(StrataState {
        loaded: Some("qwen-flash".into()),
    }));
    let s = fake_strata(strata.clone(), r.free.clone());
    let llama_url = dead_url();
    let mut setup = servers(&s.base, &dead_url());
    setup
        .servers
        .as_mut()
        .unwrap()
        .push(llama_input(&llama_url, Some("C:/llama/llama-server.exe")));
    r.svc().save(&setup).unwrap();
    r.svc().set_key("strata", KEY).unwrap();
    r.svc().set_key("llama", KEY).unwrap();
    // Plenty of memory: only the rule, never the free figure, decides anything here.
    r.free.store(64 * GB, Ordering::SeqCst);
    let record = || {
        r.db.snapshot(|tx| crate::launched::get(tx, "llama"))
            .unwrap()
    };
    // The chat answering on a model finishes a moment after the load starts waiting for it.
    let finish_soon = |chat: &'static str| {
        let db = r.db.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            db.write(|tx| tx.execute("UPDATE chats SET status = 'idle' WHERE id = ?1", [chat]))
                .unwrap();
        })
    };

    // 1. A chat is answering on Strata's model: the llama.cpp model waits, is refused with the
    //    same sentence as ever, and is neither started nor loaded beside it. Strata is not asked
    //    to unload.
    busy_chat(&r.db, "c-s", "Refactor parser", "strata", "qwen-flash");
    // An automatic send to a chat on the llama.cpp server is held instead of reaching this
    // refusal: the card names the chat it waits for. A chat on Strata itself waits for nothing.
    let taken = r
        .svc()
        .card_busy("c-new", "llama")
        .expect("the card is taken");
    assert_eq!(
        (taken.chat_id.as_str(), taken.title.as_str()),
        ("c-s", "Refactor parser")
    );
    assert_eq!(r.svc().card_busy("c-new", "strata"), None);
    assert_eq!(
        r.svc().card_busy("c-s", "llama"),
        None,
        "never its own turn"
    );
    let began = Instant::now();
    assert_eq!(
        r.svc()
            .prepare(&turn("llama", LLAMA_MODEL), &|_| {})
            .unwrap_err(),
        "Example 30B can't load while Strata is answering in Refactor parser. Send again when it finishes."
    );
    assert!(began.elapsed() >= Duration::from_millis(500), "it waited");
    assert!(r.starter.calls().is_empty(), "nothing was started");
    assert!(s.calls("POST", "/unload").is_empty());

    // 2. That chat finishes during the wait: Strata's model is unloaded although the card has
    //    room for both, and the llama.cpp server starts.
    let (addr, log) = (
        llama_url.trim_start_matches("http://").to_owned(),
        Arc::<Mutex<Vec<Req>>>::default(),
    );
    r.starter.arm_once(move || {
        serve(TcpListener::bind(&addr).unwrap(), llama_route(0), log);
    });
    let done = finish_soon("c-s");
    assert_eq!(
        r.svc()
            .prepare(&turn("llama", LLAMA_MODEL), &|_| {})
            .unwrap(),
        LLAMA_MODEL
    );
    done.join().unwrap();
    assert_eq!(r.svc().card_busy("c-new", "llama"), None, "the turn ended");
    assert_eq!(s.calls("POST", "/unload").len(), 1, "Strata's model went");
    assert_eq!(strata.lock().unwrap().loaded, None);
    assert_eq!(r.starter.calls().len(), 1);
    assert_eq!(record().map(|l| l.pid), Some(4242));

    // 3. A chat is answering on the llama.cpp model: a Strata model waits and is refused, and the
    //    server is not stopped.
    busy_chat(&r.db, "c-l", "Plan trip", "llama", LLAMA_MODEL);
    assert_eq!(
        r.svc()
            .prepare(&turn("strata", "qwen-flash"), &|_| {})
            .unwrap_err(),
        "Qwen can't load while Llama is answering in Plan trip. Send again when it finishes."
    );
    assert!(r.starter.stops.lock().unwrap().is_empty());
    assert!(record().is_some(), "the server keeps its record");

    // 4. That chat finishes during the wait: the llama.cpp server is stopped through its record
    //    although the card has room for both, and the Strata model may load.
    let done = finish_soon("c-l");
    assert_eq!(
        r.svc()
            .prepare(&turn("strata", "qwen-flash"), &|_| {})
            .unwrap(),
        "qwen-flash"
    );
    done.join().unwrap();
    assert_eq!(r.starter.stops.lock().unwrap().as_slice(), ["llama#4242"]);
    assert_eq!(record(), None);
}

/// A source chat's model: the servers on the source list are asked only what they hold now. A
/// loaded entry wins; with none loaded the first installed one does; a Strata whose list was
/// never seen is not installed even when Helm would start it, nothing is started and nothing is
/// loaded on Ollama. A model a server no longer lists is known missing.
#[test]
fn source_work_asks_which_model_is_loaded_and_never_loads_or_starts_one() {
    let r = rig();
    let ollama = Arc::new(Mutex::new(OllamaState {
        installed: vec![
            ("llama3:latest".into(), 4 * GB),
            ("qwen3:8b".into(), 5 * GB),
        ],
        loaded: vec![],
    }));
    let o = fake_ollama(ollama.clone());
    let dead = dead_url();
    // Seen once with Strata set not to start, so the refresh leaves it down and unstarted.
    let mut first = servers(&dead, &o.base);
    first.servers.as_mut().unwrap()[0].auto_start = false;
    r.svc().save(&first).unwrap();
    assert_eq!(r.svc().catalogue(true).len(), 2);
    r.svc().save(&servers(&dead, &o.base)).unwrap();
    assert_eq!(
        r.svc().source_pick(ChatSource::Telegram, Who::Person),
        None,
        "no list: the usual default"
    );
    let telegram = |ids: &[&str]| Changes {
        source_models: Some(SourceModels {
            telegram: ids
                .iter()
                .map(|i| SourceEntry {
                    model: (*i).to_owned(),
                    effort: None,
                })
                .collect(),
            ..Default::default()
        }),
        ..Default::default()
    };
    r.svc()
        .save(&telegram(&[
            "local/ollama/gone",
            "local/strata/qwen-flash",
            "local/ollama/qwen3:8b",
        ]))
        .unwrap();
    assert_eq!(r.svc().source_list(ChatSource::Telegram).len(), 3);
    let (asked, ps) = (o.total(), o.calls("GET", "/api/ps").len());
    let picked = |svc: &LocalService| {
        svc.source_pick(ChatSource::Telegram, Who::Person)
            .map(|(m, _)| m)
    };

    // The third entry is loaded (as Helm's variant of it): it wins over the second.
    ollama.lock().unwrap().loaded = vec!["qwen3:8b-helm-64k".into()];
    assert_eq!(picked(r.svc()), Some("local/ollama/qwen3:8b".to_owned()));
    // Nothing loaded: the first installed entry. A Strata Helm would start, but whose list was
    // never seen, is not taken as installed (a start could fetch whatever is named).
    ollama.lock().unwrap().loaded.clear();
    assert_eq!(picked(r.svc()), Some("local/ollama/qwen3:8b".to_owned()));
    // Strata not started by Helm and down: the same.
    r.svc().save(&first).unwrap();
    assert_eq!(picked(r.svc()), Some("local/ollama/qwen3:8b".to_owned()));
    assert_eq!(
        o.calls("GET", "/api/ps").len() - ps,
        3,
        "one quick read per pick, of Ollama's loaded models"
    );
    assert_eq!(o.total() - asked, 3, "and nothing else");
    assert!(
        o.calls("POST", "/api/generate").is_empty(),
        "nothing loaded"
    );
    assert!(ollama.lock().unwrap().loaded.is_empty());
    assert!(r.starter.calls().is_empty(), "nothing started");

    // Another chat waits for the second entry to load: the pick joins it, until a server says
    // what it really holds.
    r.svc()
        .save(&telegram(&["local/ollama/qwen3:8b", "local/ollama/llama3"]))
        .unwrap();
    assert_eq!(picked(r.svc()), Some("local/ollama/qwen3:8b".to_owned()));
    busy_chat(&r.db, "loads", "Loading", "ollama", "llama3");
    assert_eq!(picked(r.svc()), Some("local/ollama/llama3".to_owned()));
    ollama.lock().unwrap().loaded = vec!["qwen3:8b".into()];
    assert_eq!(picked(r.svc()), Some("local/ollama/qwen3:8b".to_owned()));
    ollama.lock().unwrap().loaded.clear();

    // One model at a time, by the same rules: on its server, or not.
    for (id, can) in [
        ("local/ollama/qwen3:8b", true),
        ("local/ollama/gone", false),
        ("local/strata/qwen-flash", false),
        ("local/nowhere/qwen3:8b", false),
    ] {
        assert_eq!(r.svc().can_run(id), can, "{id}");
    }

    // Known missing: only against a list the server gave. A server that never listed, or that
    // listed nothing, has not said a model is gone.
    for (server, model, gone) in [
        ("ollama", "gone", true),
        ("ollama", "llama3", false),
        ("strata", "anything", false),
        ("nowhere", "x", false),
    ] {
        assert_eq!(r.svc().missing(server, model), gone, "{server}/{model}");
    }
}

/// A server that answers but names no model has not said what it holds — a Strata lists nothing
/// until its load is done. The list last seen stands across such an answer and across a restart,
/// and only a list that lacks a model says it is gone.
#[test]
fn a_server_that_names_no_model_does_not_say_a_model_is_gone() {
    let r = rig();
    let listed: Arc<Mutex<Vec<String>>> = Arc::default();
    let say = listed.clone();
    let s = Fake::start(move |q| {
        if q.auth != format!("Bearer {KEY}") {
            return (401, json!({"error": "bad key"}));
        }
        match (q.method.as_str(), q.path.as_str()) {
            ("GET", "/health") => (
                200,
                json!({"status": "ok", "loaded": null, "max_context": 262_144}),
            ),
            ("GET", "/v1/models") => (
                200,
                json!({"data": say
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|id| json!({"id": id}))
                    .collect::<Vec<_>>()}),
            ),
            _ => (404, json!({})),
        }
    });
    r.svc().save(&servers(&s.base, &dead_url())).unwrap();
    r.svc().set_key("strata", KEY).unwrap();

    // Never asked yet: nothing is known to be gone.
    assert!(!r.svc().missing("strata", "qwen-flash"));

    // It lists two, then answers with nothing while its load runs: the list last seen stands.
    *listed.lock().unwrap() = vec!["qwen-flash".into(), "qwen-small".into()];
    r.svc().catalogue(true);
    assert!(!r.svc().missing("strata", "qwen-small"));
    *listed.lock().unwrap() = vec![];
    r.svc().catalogue(true);
    assert!(
        !r.svc().missing("strata", "qwen-flash"),
        "an answer of no models is not a removal"
    );

    // The list last seen survives a restart: a service built fresh reads it from the disk.
    let again = r.service();
    assert!(!again.missing("strata", "qwen-flash"));
    assert!(!again.missing("strata", "qwen-small"));

    // A list that lacks it is a removal, and the one it names stays.
    *listed.lock().unwrap() = vec!["qwen-small".into()];
    r.svc().catalogue(true);
    assert!(r.svc().missing("strata", "qwen-flash"));
    assert!(!r.svc().missing("strata", "qwen-small"));
}

/// What the made-up graphics-card service says next, and the leases it was asked for.
struct CardState {
    lease: &'static str,
    why: &'static str,
    seq: u64,
}

/// A graphics-card service that looks after the llama.cpp model and knows about pictures.
fn fake_card(state: Arc<Mutex<CardState>>) -> Fake {
    Fake::start(move |r| {
        let path = r.path.split('?').next().unwrap_or_default().to_owned();
        if r.path.contains("wait_s=") {
            // It answers when something changed, or when the wait is over.
            std::thread::sleep(Duration::from_millis(30));
        }
        let st = state.lock().unwrap();
        let why = json!({"code": "job", "text": st.why, "back_at": null});
        let lease = json!({
            "id": "l1", "state": st.lease, "seq": st.seq,
            "why": if st.lease == "ready" { Value::Null } else { why },
            "url": "http://127.0.0.1:1/m/example/as/chat%3Ac-new",
        });
        match (r.method.as_str(), path.as_str()) {
            ("GET", "/v2/state") => (
                200,
                json!({"version": "2.0.0", "card": {"free_mib": 20_000}, "models": [
                    {"id": "example", "kind": "llamacpp", "use": "chat", "managed": true,
                     "served_name": LLAMA_MODEL, "state": "off", "full_mib": 19_000,
                     "min_mib": 19_000, "context_tokens": 65_536, "vision": true},
                    {"id": "pictures", "kind": "comfyui", "use": "pictures", "managed": false,
                     "served_name": "", "state": "off", "full_mib": 20_000, "min_mib": 20_000,
                     "context_tokens": null, "vision": null},
                ]}),
            ),
            ("POST", "/v2/leases") if st.lease == "ready" => (200, lease),
            ("POST", "/v2/leases") => (202, lease),
            ("GET" | "POST", _) => (200, lease),
            _ => (200, json!({"ok": true})),
        }
    })
}

fn soon(what: &str, yes: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !yes() {
        assert!(Instant::now() < until, "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// With a graphics-card service: a turn asks it and goes ahead at once, the chat is told what it
/// waits for and when that is over, its worker goes by the service's address, and the lease goes
/// with the turn. Pictures and an unload hold the card for as long as they last.
#[test]
fn a_graphics_card_service_is_asked_instead_of_making_room() {
    let r = rig();
    let strata = fake_strata(
        Arc::new(Mutex::new(StrataState {
            loaded: Some("qwen-flash".into()),
        })),
        r.free.clone(),
    );
    let llama = Fake::start(llama_route(0));
    let state = Arc::new(Mutex::new(CardState {
        lease: "loading",
        why: "Loading Example, ready in a few seconds.",
        seq: 1,
    }));
    let set = |lease, why| {
        let mut st = state.lock().unwrap();
        (st.lease, st.why, st.seq) = (lease, why, st.seq + 1);
    };
    let card = fake_card(state.clone());
    let released = || card.calls("DELETE", "/v2/leases/l1").len();
    let asked = || {
        card.calls("POST", "/v2/leases")
            .last()
            .unwrap()
            .body
            .clone()
    };
    let svc = r.service_with(|s| s.with_card(crate::card::Card::at(&card.base)));
    let mut setup = servers(&strata.base, &dead_url());
    let list = setup.servers.as_mut().unwrap();
    list.retain(|s| s.id.as_deref() == Some("strata"));
    list.push(llama_input(&llama.base, None));
    svc.save(&setup).unwrap();
    svc.set_key("strata", KEY).unwrap();
    svc.set_key("llama", KEY).unwrap();
    svc.catalogue(true);
    let chats = Arc::new(TestChats {
        db: r.db.clone(),
        stops: Mutex::default(),
        waits: Mutex::default(),
    });
    svc.attach_chats(chats.clone());
    busy_chat(&r.db, "c-new", "Kitchen lights", "llama", LLAMA_MODEL);

    // The turn.
    let lines = Mutex::new(Vec::<String>::new());
    let progress = |l: &str| lines.lock().unwrap().push(l.to_owned());
    let mut spoken = turn("llama", LLAMA_MODEL);
    spoken.lane = helm_chats::local::Lane::Voice;
    assert_eq!(svc.prepare(&spoken, &progress).unwrap(), LLAMA_MODEL);
    assert_eq!(
        *lines.lock().unwrap(),
        ["Loading Example, ready in a few seconds."]
    );
    let ask = asked();
    assert_eq!(
        [
            &ask["holder"],
            &ask["label"],
            &ask["kind"],
            &ask["model"],
            &ask["lane"]
        ],
        ["chat:c-new", "Kitchen lights", "turn", "example", "voice"]
    );
    assert!(strata.calls("POST", "/unload").is_empty(), "Helm made room");
    let to = |chat| {
        let s = svc.server("llama", LLAMA_MODEL, chat).unwrap();
        (s.base_url, s.key, s.context_tokens)
    };
    let door = "http://127.0.0.1:1/m/example/as/chat%3Ac-new".to_owned();
    assert_eq!(
        to(Some("c-new")),
        (door, crate::service::KEYLESS.to_owned(), Some(65_536))
    );
    assert_eq!(to(None).0, llama.base);
    assert_eq!(svc.card_busy("c-s", "strata"), None, "it waits there");

    // What it waits for, and that it no longer does.
    let last = || chats.waits.lock().unwrap().last().cloned();
    let told = |why: Option<&str>| Some(("c-new".to_owned(), why.map(str::to_owned)));
    set("ready", "");
    soon("loaded", || last() == told(None));
    set("paused", "Paused for a picture.");
    soon("paused", || last() == told(Some("Paused for a picture.")));
    set("ready", "");
    soon("back", || last() == told(None));
    assert_eq!(released(), 0);
    svc.finished("c-new", "llama", LLAMA_MODEL);
    soon("released", || released() == 1);
    assert_eq!(to(Some("c-new")).0, llama.base);

    // Pictures: waited for, held, let go; a Stop ends the wait.
    set("waiting", "Waiting for Example to finish answering.");
    lines.lock().unwrap().clear();
    let go = |line: &str| {
        progress(line);
        set("ready", "");
    };
    let stop = std::sync::atomic::AtomicBool::new(false);
    let held = svc.card_for_pictures("c-art", 3, &stop, &go).unwrap();
    assert_eq!(
        *lines.lock().unwrap(),
        ["Waiting for Example to finish answering."]
    );
    let ask = asked();
    assert_eq!(
        (&ask["kind"], &ask["for"], &ask["need_mib"], &ask["lane"]),
        (
            &json!("job"),
            &json!("3 pictures"),
            &json!(20_000),
            &json!("typed")
        )
    );
    assert_eq!(released(), 1);
    drop(held.expect("the service holds the card"));
    soon("the pictures are done", || released() == 2);
    set("waiting", "Waiting.");
    stop.store(true, Ordering::SeqCst);
    assert!(svc.card_for_pictures("c-art", 1, &stop, &progress).is_err());
    soon("stopped", || released() == 3);

    // Local models off, and on again.
    set("ready", "");
    svc.unload().unwrap();
    soon("unloaded", || !svc.lock_view().working);
    assert_eq!(asked()["need_mib"], json!("all"));
    let report = svc.lock_view().report;
    assert!(
        report.contains(&"Llama was unloaded.".to_owned()),
        "{report:?}"
    );
    assert_eq!(released(), 3);
    svc.reload();
    soon("back on", || released() == 4);
}
