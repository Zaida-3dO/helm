use crate::import::{Sent, Stage};
use crate::secret::Password;
use crate::service::{Logins, NOTICE, PER_HOUR, RESULT_WAIT_MS, UNDO_MS};
use crate::tools::{RESULT_TOOL, TICKET_LINE, TICKET_TOOL, TOOL};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use helm_consent::AllowKinds;
use helm_core::credentials::CredentialStore;
use helm_core::db::{Database, MigrationRegistry};
use helm_core::share_link::LinkKeeper;
use helm_hosttools::lines::{Broadcaster, WorkerBroadcast};
use helm_hosttools::{CallOrigin, HostToolRegistry, SettingsExtensions, ToolCtx, ToolHandler};
use helm_ipc::{Caller, Dispatcher, EventSink, OpCtx, OpRegistry, RecordingSink, Services};
use helm_mcp::{McpServer, McpStore, RefKind, Transport, TransportKind, ValueRef};
use helm_platform::keychain::MemoryKeychain;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const PASSWORD: &str = "dummy-S3cret-\"q\"\\z";

#[derive(Default)]
struct Worker(Mutex<Vec<Value>>);

impl WorkerBroadcast for Worker {
    fn broadcast_to_workers(&self, _: &Value) {}
    fn send_to_worker(&self, _: &str, line: &Value) -> bool {
        self.0.lock().unwrap().push(line.clone());
        true
    }
}

struct Env {
    dir: tempfile::TempDir,
    db: Arc<Database>,
    mcp: Arc<McpStore>,
    logins: Arc<Logins>,
    events: Arc<RecordingSink>,
    worker: Arc<Worker>,
    services: Arc<Services>,
    tools: HostToolRegistry,
    ops: Dispatcher,
}

fn browser(id: &str, kind: TransportKind) -> McpServer {
    let mut env = BTreeMap::new();
    env.insert(
        "BROKER_ATTACHED_ACT_SITES".to_owned(),
        ValueRef {
            kind: RefKind::Literal,
            value: Some("other.example".into()),
            secret_id: None,
            prefix: None,
            profiles: Default::default(),
        },
    );
    McpServer {
        id: id.into(),
        name: id.into(),
        enabled: true,
        transport: Transport {
            kind,
            command: Some("node.exe".into()),
            args: vec!["broker-tool.js".into()],
            env,
            url: None,
            headers: BTreeMap::new(),
            oauth: None,
        },
        allow_private_http: false,
        preset: Some(helm_mcp::presets::BROKER_PRESET_ID.into()),
    }
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let keychain = Arc::new(MemoryKeychain::default());
    let creds = || CredentialStore::new(&dir.path().join("credentials"), "p1", keychain.clone());
    let mcp = Arc::new(McpStore::new(dir.path(), creds()));
    mcp.mutate(None, |l| {
        l.push(browser("bb", TransportKind::Stdio));
        Ok(())
    })
    .unwrap();
    let mut reg = MigrationRegistry::new();
    helm_consent::register_migrations(&mut reg);
    helm_hosttools::register_migrations(&mut reg);
    crate::register_migrations(&mut reg);
    let db = Arc::new(Database::open(&dir.path().join("t.db"), &reg).unwrap());
    db.write::<_, rusqlite::Error>(|tx| {
        tx.execute_batch(
            "INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 1);
             INSERT INTO chats(id, project_id, created_at, updated_at)
             VALUES ('c0', 'p', 1, 1), ('c1', 'p', 1, 1);",
        )
    })
    .unwrap();
    let events = Arc::new(RecordingSink::default());
    let sink: Arc<dyn EventSink> = events.clone();
    let logins = Arc::new(Logins::new(
        db.clone(),
        creds(),
        sink.clone(),
        Some(mcp.clone()),
    ));
    let mut kinds = AllowKinds::new();
    crate::register_allow_kinds(&mut kinds);
    let worker = Arc::new(Worker::default());
    let mut services = Services::new();
    services.insert(db.clone());
    services.insert(mcp.clone());
    services.insert(logins.clone());
    services.insert(Arc::new(kinds));
    services.insert(Arc::new(Broadcaster(worker.clone())));
    services.insert(Arc::new(SettingsExtensions(vec![
        crate::settings_extension(),
    ])));
    let services = Arc::new(services);
    let mut tools = HostToolRegistry::new();
    crate::register_host_tools(&mut tools);
    let mut reg = OpRegistry::new();
    crate::register_ops(&mut reg);
    helm_hosttools::register_ops(&mut reg);
    let ops = Dispatcher::new(
        reg,
        OpCtx {
            services: services.clone(),
            events: sink,
        },
        false,
    );
    Env {
        dir,
        db,
        mcp,
        logins,
        events,
        worker,
        services,
        tools,
        ops,
    }
}

impl Env {
    async fn window(&self, op: &str, args: Value) -> Result<Value, String> {
        let caller = Caller {
            window_label: "main".into(),
            url: "http://tauri.localhost/".into(),
        };
        self.ops
            .call(&caller, op, args)
            .await
            .map_err(|e| e.message)
    }

    async fn save(&self, site: &str, username: &str) -> Value {
        self.window(
            "logins_save",
            json!({"site": site, "username": username, "password": PASSWORD}),
        )
        .await
        .unwrap()
    }

    fn tool(&self, chat: &str, name: &str, args: Value) -> Result<Value, String> {
        let ctx = ToolCtx {
            caller_chat_id: chat.into(),
            is_child: false,
            tool_call_id: None,
            origin: CallOrigin::Agent,
            services: self.services.clone(),
            events: self.events.clone(),
            ops: None,
        };
        let entry = self.tools.get(name).expect("registered");
        let ToolHandler::Blocking(f) = &entry.handler else {
            panic!("blocking")
        };
        f(&ctx, args).map_err(|e| e.text())
    }

    fn ticket(&self, chat: &str, login: &str) -> Result<Value, String> {
        self.tool(
            chat,
            TICKET_TOOL,
            json!({"serverId": "bb", "leaseKey": "L1", "login": login}),
        )
    }

    /// Ask for a sign-in and report how it went.
    fn sign_in(&self, login: &str, outcome: &str) {
        let got = self.ticket("c0", login).unwrap();
        self.tool(
            "c0",
            RESULT_TOOL,
            json!({"ticketId": got["ticketId"], "outcome": outcome}),
        )
        .unwrap();
    }

    fn row(&self, label: &str) -> Value {
        let all = self.tool("c0", TOOL, json!({"action": "list"})).unwrap();
        all["logins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["label"] == label)
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// Every value in every table, as one text.
    fn database_text(&self) -> String {
        self.db
            .snapshot::<_, rusqlite::Error>(|tx| {
                let names: Vec<String> = tx
                    .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                let mut out = String::new();
                for name in names {
                    let mut st = tx.prepare(&format!("SELECT * FROM \"{name}\""))?;
                    let width = st.column_count();
                    let mut rows = st.query([])?;
                    while let Some(r) = rows.next()? {
                        for i in 0..width {
                            out.push_str(&format!("{:?}|", r.get::<_, rusqlite::types::Value>(i)?));
                        }
                    }
                }
                Ok(out)
            })
            .unwrap()
    }
}

/// Open a ticket the way the browser helper does.
fn open(ticket: &str, lease: &str) -> Value {
    let b64 = &base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let mut parts = ticket.split('.').skip(1);
    let nonce = b64.decode(parts.next().unwrap()).unwrap();
    let sealed = b64.decode(parts.next().unwrap()).unwrap();
    let secret = helm_mcp::owner_step::grant_key().unwrap();
    let mut mac = <Hmac<sha2::Sha256> as Mac>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(b"saved-login ticket v1");
    let key: [u8; 32] = mac.finalize().into_bytes().into();
    let plain = Aes256Gcm::new_from_slice(&key)
        .unwrap()
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &sealed,
                aad: format!("saved-login|v1|{lease}").as_bytes(),
            },
        )
        .unwrap();
    serde_json::from_slice(&plain).unwrap()
}

static LOGGED: Mutex<String> = Mutex::new(String::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, r: &log::Record<'_>) {
        LOGGED.lock().unwrap().push_str(&r.args().to_string());
    }
    fn flush(&self) {}
}

#[tokio::test]
async fn a_password_goes_in_and_comes_out_only_inside_the_ticket() {
    let _ = log::set_logger(&Capture);
    log::set_max_level(log::LevelFilter::Trace);
    let e = env();
    let saved = e
        .save("https://www.shop.example/login", "me@shop.example")
        .await;
    assert_eq!(saved["login"]["label"], "shop.example");
    assert_eq!(saved["note"], Value::Null);

    // Both hosts are on the browser's list, in its settings and in the file it re-reads.
    let file = std::fs::read_to_string(e.dir.path().join("browser-click-sites.txt")).unwrap();
    assert_eq!(file, "other.example\nshop.example\nwww.shop.example\n");

    // Only a window may save: no tool can run the op.
    let refused = e
        .ops
        .call_host(
            "logins_save",
            json!({"site": "shop.example", "username": "x", "password": "y"}),
        )
        .await;
    assert!(refused.is_err());

    let listed = e.window("logins_list", json!({})).await.unwrap();
    let answer = e.ticket("c0", "Shop.Example").unwrap();
    assert_eq!(
        answer.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["delivered", "ticketId"]
    );
    let line = e.worker.0.lock().unwrap()[0].clone();
    assert_eq!(line["type"], TICKET_LINE);
    assert_eq!(
        (&line["serverId"], &line["leaseKey"]),
        (&json!("bb"), &json!("L1"))
    );
    let inside = open(line["ticket"].as_str().unwrap(), "L1");
    assert_eq!(inside["password"], PASSWORD);
    assert_eq!(inside["username"], "me@shop.example");
    assert_eq!(inside["id"], answer["ticketId"]);
    assert_eq!(
        inside["origins"],
        json!(["https://shop.example", "https://www.shop.example"])
    );
    e.tool(
        "c0",
        RESULT_TOOL,
        json!({"ticketId": answer["ticketId"], "outcome": "signed_in"}),
    )
    .unwrap();

    let events = e.events.events.lock().unwrap();
    let notice = events.iter().find(|ev| ev.kind == NOTICE).unwrap();
    assert_eq!(
        notice.fields["text"],
        "Signed in to shop.example as m\u{2026}@\u{2026}"
    );
    assert!(e.row("shop.example")["lastUsed"].is_i64());

    // Nowhere else, plain or escaped.
    let escaped = serde_json::to_string(PASSWORD).unwrap();
    let envelopes: String = std::fs::read_dir(e.dir.path().join("credentials"))
        .unwrap()
        .map(|f| String::from_utf8_lossy(&std::fs::read(f.unwrap().path()).unwrap()).into_owned())
        .collect();
    let seen = format!(
        "{saved}{listed}{answer}{}{}{envelopes}{}{}",
        e.row("shop.example"),
        e.database_text(),
        events
            .iter()
            .map(|ev| format!("{}{:?}", ev.kind, ev.fields))
            .collect::<String>(),
        LOGGED.lock().unwrap(),
    );
    for needle in [PASSWORD, escaped.trim_matches('"'), "dummy-S3cret"] {
        assert!(!seen.contains(needle), "{needle}");
    }
}

#[tokio::test]
async fn every_refusal_says_why_and_a_bad_run_pauses() {
    let e = env();
    let unknown = e.ticket("c0", "shop.example").unwrap_err();
    assert!(unknown.contains("no saved login"), "{unknown}");
    e.save("shop.example", "me@shop.example").await;

    let other = e.tool(
        "c0",
        TICKET_TOOL,
        json!({"serverId": "nope", "leaseKey": "L1", "login": "shop.example"}),
    );
    assert!(other.unwrap_err().contains("built-in browser"));
    let tabless = e.tool(
        "c0",
        TICKET_TOOL,
        json!({"serverId": "bb", "leaseKey": "", "login": "shop.example"}),
    );
    assert!(tabless.unwrap_err().contains("no tab"));

    // One at a time, and only the chat that asked reports it.
    let first = e.ticket("c0", "shop.example").unwrap();
    assert!(e
        .ticket("c1", "shop.example")
        .unwrap_err()
        .contains("already running"));
    let report = json!({"ticketId": first["ticketId"], "outcome": "signed_in"});
    assert!(e.tool("c1", RESULT_TOOL, report.clone()).is_err());
    assert!(e
        .tool(
            "c0",
            RESULT_TOOL,
            json!({"ticketId": first["ticketId"], "outcome": "maybe"})
        )
        .is_err());
    e.tool("c0", RESULT_TOOL, report.clone()).unwrap();
    assert!(e.tool("c0", RESULT_TOOL, report).is_err(), "once");

    // A wrong password pauses at once; saving it again lifts the pause.
    e.sign_in("shop.example", "wrong_password");
    assert_eq!(e.row("shop.example")["paused"], "wrong_password");
    let paused = e.ticket("c0", "shop.example").unwrap_err();
    assert!(paused.contains("password is wrong"), "{paused}");
    e.save("shop.example", "ME@shop.example").await;
    assert_eq!(e.row("shop.example")["paused"], Value::Null);

    // Two unclear ones in a row pause it; a refusal before typing neither counts nor clears.
    e.sign_in("shop.example", "unclear");
    e.sign_in("shop.example", "refused");
    assert_eq!(e.row("shop.example")["paused"], Value::Null);
    let used = e.ticket("c0", "shop.example").unwrap();
    assert!(used["delivered"].as_bool().unwrap());
    // Silence past the wait counts as unclear.
    e.logins
        .purge(helm_core::now_ms() + RESULT_WAIT_MS + 1)
        .unwrap();
    assert_eq!(e.row("shop.example")["paused"], "failed");

    // Six an hour is the most: the five above and one more.
    e.save("shop.example", "me@shop.example").await;
    e.sign_in("shop.example", "signed_in");
    let listed = e.ticket("c0", "shop.example").unwrap_err();
    assert!(listed.contains("last hour"), "{listed} after {PER_HOUR}");

    // Off.
    e.tool(
        "c0",
        TOOL,
        json!({"action": "turn_off", "login": "shop.example"}),
    )
    .unwrap();
    let off = e.ticket("c0", "shop.example").unwrap_err();
    assert!(
        off.contains("turned off") && off.contains("turn_on"),
        "{off}"
    );
    let card = e
        .tool(
            "c0",
            TOOL,
            json!({"action": "turn_on", "login": "shop.example"}),
        )
        .unwrap();
    assert_eq!(card["state"], "pending");
    assert_eq!(
        e.row("shop.example")["enabled"],
        false,
        "only the card turns it on"
    );
    let decided = helm_consent::decide_and_apply(
        &e.services,
        &(e.events.clone() as Arc<dyn EventSink>),
        &helm_consent::ConsentDecideArgs {
            request_id: card["requestId"].as_str().unwrap().into(),
            decision: helm_consent::Decision::Allow,
            grant_minutes: None,
            note: None,
        },
        "app",
    )
    .unwrap();
    decided.applying.unwrap().join().unwrap();
    assert_eq!(e.row("shop.example")["enabled"], true);
}

#[tokio::test]
async fn two_uses_that_did_not_sign_in_refuse_the_next_request() {
    let e = env();
    // A sign-in that never reports is settled when the next one is asked for, with no timer: the
    // third request finds two behind it and hands nothing out.
    e.save("silent.example", "me@silent.example").await;
    let mut at = helm_core::now_ms();
    for _ in 0..2 {
        assert!(e
            .logins
            .issue("c0", "L1", "silent.example", "a-grant-secret", at)
            .is_ok());
        at += RESULT_WAIT_MS + 1;
    }
    let third = e
        .logins
        .issue("c0", "L1", "silent.example", "a-grant-secret", at);
    assert!(third.err().unwrap().contains("two sign-ins"));
    assert_eq!(e.row("silent.example")["paused"], "failed");

    // A site that always asks for a code or a human check never pauses its login, and neither
    // result clears an unclear one before it.
    e.save("code.example", "me@code.example").await;
    for outcome in [
        "code_needed",
        "code_needed",
        "human_check",
        "unclear",
        "human_check",
    ] {
        e.sign_in("code.example", outcome);
        assert_eq!(e.row("code.example")["paused"], Value::Null, "{outcome}");
    }
    e.sign_in("code.example", "unclear");
    assert_eq!(e.row("code.example")["paused"], "failed");

    // A sign-in begun before the password was saved again says nothing about the new one.
    e.save("race.example", "me@race.example").await;
    let old = e.ticket("c0", "race.example").unwrap();
    e.save("race.example", "me@race.example").await;
    e.tool(
        "c0",
        RESULT_TOOL,
        json!({"ticketId": old["ticketId"], "outcome": "wrong_password"}),
    )
    .unwrap();
    assert_eq!(e.row("race.example")["paused"], Value::Null);

    // A password that cannot be read hands nothing out and is not counted as a use.
    let saved = e.save("lost.example", "me@lost.example").await;
    let id = saved["login"]["id"].as_str().unwrap();
    std::fs::write(
        e.dir
            .path()
            .join("credentials")
            .join(format!("login-{id}.cred")),
        b"not an envelope",
    )
    .unwrap();
    let sent = e.worker.0.lock().unwrap().len();
    for _ in 0..2 {
        let why = e.ticket("c0", "lost.example").unwrap_err();
        assert!(why.contains("could not be read"), "{why}");
    }
    assert_eq!(e.worker.0.lock().unwrap().len(), sent);
}

#[tokio::test]
async fn a_chats_removal_is_undone_and_a_day_later_is_for_good() {
    let e = env();
    let saved = e.save("shop.example", "me@shop.example").await;
    let second = e.save("shop.example", "you@shop.example").await;
    assert_eq!(second["login"]["label"], "shop.example 2");
    let id = saved["login"]["id"].as_str().unwrap().to_owned();
    let file = e
        .dir
        .path()
        .join("credentials")
        .join(format!("login-{id}.cred"));

    let gone = e
        .tool(
            "c0",
            TOOL,
            json!({"action": "remove", "login": "shop.example"}),
        )
        .unwrap();
    assert_eq!(gone["undo"], true);
    assert_eq!(e.row("shop.example"), Value::Null);
    let change = e.window("settings_changes_list", json!({})).await.unwrap()["changes"][0]
        ["changeId"]
        .clone();
    e.window("settings_undo", json!({"changeIds": [change]}))
        .await
        .unwrap();
    assert_eq!(e.row("shop.example")["username"], "me@shop.example");

    // Brought back after another took its name, it gets one of its own.
    e.window("logins_delete", json!({"id": id})).await.unwrap();
    let third = e.save("shop.example", "third@shop.example").await;
    assert_eq!(third["login"]["label"], "shop.example");
    e.window("logins_undo", json!({"id": id})).await.unwrap();
    let mut labels: Vec<String> = e
        .logins
        .list(helm_core::now_ms())
        .unwrap()
        .into_iter()
        .map(|l| l.label)
        .collect();
    labels.sort();
    assert_eq!(labels, ["shop.example", "shop.example 2", "shop.example 3"]);

    e.window("logins_delete", json!({"id": id})).await.unwrap();
    assert!(file.exists());
    e.logins.purge(helm_core::now_ms() + UNDO_MS + 1).unwrap();
    assert!(!file.exists());
    assert!(e.window("logins_undo", json!({"id": id})).await.is_err());
    // With no browser set up yet, saving says what to do, in words for a person.
    let revision = e.mcp.snapshot().unwrap().revision;
    e.mcp
        .mutate(Some(&revision), |l| {
            l.clear();
            Ok(())
        })
        .unwrap();
    let note = e.save("new.example", "me@new.example").await["note"].clone();
    assert_eq!(
        note,
        "Saved. To let chats use it, set up My browser in Settings, MCP."
    );
}

/// Every byte under the profile, as text.
fn files_text(dir: &std::path::Path) -> String {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| match e.path() {
            p if p.is_dir() => files_text(&p),
            p => String::from_utf8_lossy(&std::fs::read(p).unwrap()).into_owned(),
        })
        .collect()
}

#[tokio::test]
async fn a_shared_login_is_held_sealed_and_saved_refused_carried_or_dropped() {
    let e = env();
    let link = |n: char| {
        format!(
            "https://share.dashlane.com/00000000-1111-2222-3333-444444444444#{}",
            n.to_string().repeat(128)
        )
    };
    let cards = || async { e.window("login_cards", json!({})).await.unwrap()["cards"].clone() };
    // Kept for a chat named later, and the same link twice is one.
    let id = e.logins.keep("", &link('a')).unwrap();
    assert_eq!(e.logins.keep("c0", &link('a')).unwrap(), id);
    let waiting = cards().await;
    assert_eq!(waiting.as_array().unwrap().len(), 1);
    assert_eq!(
        (&waiting[0]["stage"], &waiting[0]["chatId"]),
        (&json!("waiting"), &json!("c0"))
    );
    assert_eq!(*e.logins.link(&id).unwrap(), link('a'));
    assert!(
        !files_text(e.dir.path()).contains(&"a".repeat(48)),
        "the link is sealed"
    );

    // Read from the page: the link goes, the card names site and user name and no password.
    let password = Password::new(PASSWORD.into()).unwrap();
    e.logins
        .read_login(
            &id,
            "www.shop.example/login",
            " me@shop.example ",
            &password,
        )
        .unwrap();
    let ready = cards().await;
    assert_eq!(
        ready[0],
        json!({"id": id, "chatId": "c0", "stage": "ready", "site": "shop.example",
               "username": "me@shop.example", "replaces": false})
    );
    assert!(e.logins.link(&id).is_err(), "a used link is forgotten");
    assert!(!files_text(e.dir.path()).contains("dummy-S3cret"));
    // Only a window saves it, and it goes the way the form's does.
    assert!(e
        .ops
        .call_host("login_card_save", json!({"id": id, "site": "shop.example"}))
        .await
        .is_err());
    e.window("login_card_save", json!({"id": id, "site": "shop.example"}))
        .await
        .unwrap();
    assert_eq!(e.row("shop.example")["username"], "me@shop.example");
    assert!(
        std::fs::read_to_string(e.dir.path().join("browser-click-sites.txt"))
            .unwrap()
            .contains("www.shop.example")
    );
    assert_eq!(cards().await, json!([]));
    assert!(!files_text(e.dir.path()).contains("dummy-S3cret"));

    // The same account shared again says it replaces; refusing forgets all of it.
    let id = e.logins.keep("c0", &link('b')).unwrap();
    e.logins
        .read_login(&id, "shop.example", "ME@shop.example", &password)
        .unwrap();
    assert_eq!(cards().await[0]["replaces"], true);
    e.window("login_card_refuse", json!({"id": id}))
        .await
        .unwrap();
    assert_eq!(cards().await, json!([]));
    let held = std::fs::read_dir(e.dir.path().join("credentials"))
        .unwrap()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().starts_with("loginread"))
        .count();
    assert_eq!(held, 0);

    // Another PC's chat: carried there, forgotten here only once it has it; other PCs' chats
    // are all this pass touches.
    let away = e.logins.keep("far", &link('c')).unwrap();
    e.logins.keep("c1", &link('d')).unwrap();
    for arrived in [false, true] {
        let got = Mutex::new(Vec::new());
        e.logins
            .carry(
                |chat| chat == "far",
                |chat, link| {
                    got.lock().unwrap().push((chat, link.to_string()));
                    async move {
                        if arrived {
                            Sent::Arrived
                        } else {
                            Sent::Away
                        }
                    }
                },
            )
            .await;
        assert_eq!(*got.lock().unwrap(), [("far".to_owned(), link('c'))]);
        assert_eq!(e.logins.card(&away).is_err(), arrived);
    }

    // A PC that will not take it: the link stays here, and its card says why.
    let old = e.logins.keep("far", &link('8')).unwrap();
    for why in [Some("Update Helm there."), None] {
        e.logins
            .carry(
                |chat| chat == "far",
                |_, _| async move { why.map_or(Sent::Away, |w| Sent::Refused(w.to_owned())) },
            )
            .await;
        assert_eq!(
            e.logins.refusal(&old).as_deref(),
            Some("Update Helm there.")
        );
    }
    e.logins
        .carry(|chat| chat == "far", |_, _| async { Sent::Arrived })
        .await;
    assert!(e.logins.card(&old).is_err());
    assert_eq!(e.logins.refusal(&old), None);

    // A link pasted on the New chat page becomes the new chat's.
    let drafted = e.logins.keep("draft:1", &link('7')).unwrap();
    e.ops
        .call_host(
            "login_link_keep",
            json!({"chatId": "c0", "links": [], "from": "draft:"}),
        )
        .await
        .unwrap();
    assert_eq!(e.logins.card(&drafted).unwrap().chat_id, "c0");
    e.logins.discard(&drafted).unwrap();

    // The host, for another PC, hands a link over; what is no link is not kept.
    e.ops
        .call_host(
            "login_link_keep",
            json!({"chatId": "c1", "links": [link('e'), "x"]}),
        )
        .await
        .unwrap();
    assert_eq!(cards().await.as_array().unwrap().len(), 2);

    // A user name from the page that could not be saved is left for the person to type.
    let id = e.logins.keep("c0", &link('f')).unwrap();
    e.logins
        .read_login(&id, "shop.example", "two\nlines", &password)
        .unwrap();
    assert_eq!(e.logins.card(&id).unwrap().username, "");
    e.window(
        "login_card_save",
        json!({"id": id, "site": "shop.example", "username": "typed@shop.example"}),
    )
    .await
    .unwrap();

    // A page that could not be read leaves the link, to be tried again.
    let id = e.logins.keep("c0", &link('9')).unwrap();
    e.logins.read_nothing(&id, Stage::Gone).unwrap();
    assert_eq!(*e.logins.link(&id).unwrap(), link('9'));
    e.window("login_card_refuse", json!({"id": id}))
        .await
        .unwrap();

    // Files a crash left without a row go at the next start; the held ones stay.
    let folder = e.dir.path().join("credentials");
    for name in ["loginlink-dead.cred", "loginread-dead.cred"] {
        std::fs::write(folder.join(name), b"x").unwrap();
    }
    e.logins.forget_orphans(&folder);
    assert!(!folder.join("loginlink-dead.cred").exists());
    assert!(!folder.join("loginread-dead.cred").exists());
    assert_eq!(cards().await.as_array().unwrap().len(), 2);
    for card in cards().await.as_array().unwrap() {
        assert!(e.logins.link(card["id"].as_str().unwrap()).is_ok());
    }

    // An unused link is deleted after a day.
    let day = crate::import::HELD_MS;
    e.logins.purge(helm_core::now_ms() + day - 60_000).unwrap();
    assert_eq!(cards().await.as_array().unwrap().len(), 2);
    e.logins.purge(helm_core::now_ms() + day + 1).unwrap();
    assert_eq!(cards().await, json!([]));
    assert_eq!(
        std::fs::read_dir(e.dir.path().join("credentials"))
            .unwrap()
            .flatten()
            .filter(|f| f.file_name().to_string_lossy().starts_with("loginlink"))
            .count(),
        0
    );
}
