//! Worker processes: launch settings, relaunches and the idle cap.

use super::*;

/// A new long-command setting relaunches an idle worker at once and a
/// running one at its next idle point.
#[tokio::test(start_paused = true)]
async fn a_long_command_change_relaunches_workers_when_idle() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    h.db.write(|tx| {
        helm_core::prefs::set_generic(tx, "sendBehavior", &json!({"longCommands": "off"}))
    })
    .unwrap();
    h.rt.apply_send_behavior();
    assert!(
        w.no_command_for(Duration::from_millis(200)).await.is_none(),
        "a running worker is not interrupted"
    );
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    w.expect("shutdown").await;
    w.exit().await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    // The next send launches with the new setting.
    h.send(&chat, "again", "default").await;
    let w2 = h.worker().await;
    assert_eq!(
        w2.req.send_behavior.long_commands,
        crate::types::LongCommands::Off
    );
    // An idle worker relaunches at once.
    let mut w2 = w2;
    w2.ready().await;
    let p = w2.expect("prompt").await;
    ack(&w2, &p).await;
    w2.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle again", |h| h.status(&chat) == "idle").await;
    h.db.write(|tx| {
        helm_core::prefs::set_generic(tx, "sendBehavior", &json!({"longCommands": "warn"}))
    })
    .unwrap();
    h.rt.apply_send_behavior();
    w2.expect("shutdown").await;
}

/// Entering the web search key, flipping "Offer in Claude chats" or forgetting the key reaches a
/// chat that is already running at its next turn: an idle worker closes when the next send opens
/// a turn and the fresh worker lists the tool again, resuming the same session; a working chat is
/// never interrupted — its worker closes once the turn settles, and the turn after sees the tool
/// gone again after a second flip. MCP servers need none of this: they reach a running worker
/// over its live config line (helm_mcp's lines tests).
#[tokio::test(start_paused = true)]
async fn a_web_search_change_restarts_a_running_chat_at_its_next_turn() {
    struct Flip(AtomicBool);
    impl helm_hosttools::WebToolsSource for Flip {
        fn offered(&self, _local_chat: bool) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }
    let mut h = harness();
    let mut reg = helm_hosttools::HostToolRegistry::new();
    reg.blocking(
        helm_hosttools::ToolSpec::read("app_list_chats", "List chats.", json!({"type": "object"})),
        |_, _| Ok(json!({})),
    )
    .blocking(
        helm_hosttools::ToolSpec::read("app_web_search", "Search.", json!({"type": "object"}))
            .when(helm_hosttools::Condition::WebTools),
        |_, _| Ok(json!({})),
    );
    let flip = Arc::new(Flip(AtomicBool::new(false)));
    let mut services = Services::new();
    services.insert(Arc::new(helm_hosttools::WebToolsGate(flip.clone())));
    h.rt.attach_host(crate::hostcalls::HostSeam {
        ctx: OpCtx {
            services: Arc::new(services),
            events: h.sink.clone(),
        },
        tools: Arc::new(helm_hosttools::HostTools::new(Arc::new(reg))),
        lines: Arc::new(helm_hosttools::WorkerLines::new()),
    });
    let lists_search = |w: &FakeWorker| {
        w.req.host.as_ref().is_some_and(|host| {
            host.tools.as_array().is_some_and(|a| {
                a.iter()
                    .any(|t| t["name"].as_str() == Some("app_web_search"))
            })
        })
    };
    // Not offered: the first worker lists no search tool and settles with a session.
    let chat = h.create().await;
    h.send(&chat, "first", "default").await;
    let mut w = h.worker().await;
    assert!(!lists_search(&w));
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-w1"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    // Offered now: the send that opens the next turn closes the idle worker first, and the fresh
    // worker — which lists the tool and resumes the same session — gets the prompt.
    flip.0.store(true, Ordering::SeqCst);
    h.send(&chat, "again", "default").await;
    w.expect("shutdown").await;
    let mut w2 = h.worker().await;
    assert!(lists_search(&w2), "the fresh worker lists the tool");
    assert_eq!(
        w2.req.resume_session_id.as_deref(),
        Some("native-w1"),
        "the conversation carries over"
    );
    w2.ready().await;
    let p2 = w2.expect("prompt").await;
    ack(&w2, &p2).await;
    w2.emit(json!({"type": "agent_start"})).await;
    h.until("running", |h| h.status(&chat) == "running").await;
    // Off again mid-turn: the running worker is not interrupted; the turn finishes on it, the
    // worker closes at the settle, and the turn after that lists the tool no more.
    flip.0.store(false, Ordering::SeqCst);
    h.send(&chat, "steer", "default").await;
    let p3 = w2.expect("prompt").await;
    assert_eq!(p3["streamingBehavior"], "steer");
    ack(&w2, &p3).await;
    assert!(
        w2.no_command_for(Duration::from_millis(200))
            .await
            .is_none(),
        "no shutdown mid-turn"
    );
    w2.emit(json!({"type": "submission_delivered", "submissionId": p3["submissionId"]}))
        .await;
    w2.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-w2"}))
        .await;
    w2.expect("shutdown").await;
    w2.exit().await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    h.send(&chat, "after", "default").await;
    let w3 = h.worker().await;
    assert!(!lists_search(&w3), "the tool is gone again");
    assert_eq!(w3.req.resume_session_id.as_deref(), Some("native-w2"));
}

/// A chat whose launch keeps it to its listed host tools (a lean launch saying `only_listed`) is
/// refused every other host tool by the host itself, whichever way its worker asks, while its
/// listed tools and the worker's own hook calls run. A chat in any other folder is not touched,
/// and a later launch of the same chat that keeps it to no list lifts the restriction.
#[tokio::test(start_paused = true)]
async fn a_chat_kept_to_its_listed_tools_is_refused_the_rest_by_the_host() {
    use helm_workers::contrib::{LaunchContributor, LaunchCtx, LaunchExtras, LeanLaunch};
    struct KeepTo(String, Arc<AtomicBool>);
    impl LaunchContributor for KeepTo {
        fn contribute(&self, ctx: &LaunchCtx<'_>) -> LaunchExtras {
            if ctx.cwd != self.0 || !self.1.load(Ordering::SeqCst) {
                return LaunchExtras::default();
            }
            LaunchExtras {
                lean: Some(LeanLaunch {
                    system_prompt: "Lean.".into(),
                    host_tools: vec!["app_telegram_group_send".into()],
                    only_listed: true,
                }),
                ..LaunchExtras::default()
            }
        }
    }
    let mut h = harness();
    let obj = json!({"type": "object"});
    let mut reg = helm_hosttools::HostToolRegistry::new();
    reg.blocking(
        helm_hosttools::ToolSpec::read("app_read_chat", "Read.", obj.clone()),
        |_, _| Ok(json!("read")),
    )
    .blocking(
        helm_hosttools::ToolSpec::write("app_telegram_group_send", "Send.", obj.clone()),
        |_, _| Ok(json!({"sent": true})),
    )
    .blocking(
        helm_hosttools::ToolSpec::read("app_startup_turn_end", "Hook.", obj)
            .when(helm_hosttools::Condition::Worker),
        |_, _| Ok(json!({"block": false})),
    );
    h.rt.attach_host(crate::hostcalls::HostSeam {
        ctx: OpCtx {
            services: Arc::new(Services::new()),
            events: h.sink.clone(),
        },
        tools: Arc::new(helm_hosttools::HostTools::new(Arc::new(reg))),
        lines: Arc::new(helm_hosttools::WorkerLines::new()),
    });
    let kept_dir = h.work.join("kept");
    std::fs::create_dir_all(&kept_dir).unwrap();
    let kept_cwd = kept_dir.to_string_lossy().into_owned();
    let on = Arc::new(AtomicBool::new(true));
    h.spawner
        .contributors
        .lock()
        .unwrap()
        .add(Arc::new(KeepTo(kept_cwd.clone(), on.clone())));
    // One host call from the chat's worker, answered as the worker reads it.
    let profile_dir = h.profile.path("");
    let ask = |w: &FakeWorker, chat: &str, op: &str| {
        let id = uuid::Uuid::new_v4().to_string();
        let dir = crate::hostcalls::tools_dir(&profile_dir, chat).join(&id);
        std::fs::create_dir_all(&dir).unwrap();
        let line = json!({"type": "chat_request", "id": id, "operation": op, "args": {},
                          "caller": {"child": false, "toolCallId": "tu"}});
        let out = w.out.clone();
        let op = op.to_owned();
        async move {
            let Value::Object(m) = line else { panic!() };
            out.send(WorkerOutput::Record(m)).await.unwrap();
            for _ in 0..500 {
                if let Ok(b) = std::fs::read(dir.join("response.json")) {
                    return serde_json::from_slice::<Value>(&b).unwrap();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("no answer to {op}");
        }
    };
    let kept = h
        .call("chat_create", json!({"cwd": kept_cwd}))
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let w = first_turn(&mut h, &kept).await;
    for (op, passes) in [
        ("app_telegram_group_send", true),
        ("app_startup_turn_end", true),
        ("app_read_chat", false),
        ("app_mcp_call", false),
    ] {
        let r = ask(&w, &kept, op).await;
        assert_eq!(r["ok"], passes, "{op}: {r}");
        if !passes {
            assert!(r["error"].as_str().unwrap().contains("restricted"), "{op}");
        }
    }
    // A chat anywhere else is as it always was.
    let free = h.create().await;
    let wf = first_turn(&mut h, &free).await;
    assert_eq!(ask(&wf, &free, "app_read_chat").await["ok"], true);
    // The next launch of the kept chat keeps it to no list: the restriction goes with it.
    on.store(false, Ordering::SeqCst);
    w.exit().await;
    h.until("the kept chat's exit noted", |h| {
        std::fs::read_to_string(h.profile.path("diagnostics/worker-exits.log"))
            .is_ok_and(|l| l.contains(&format!("\"chatId\":\"{kept}\"")))
    })
    .await;
    h.send(&kept, "again", "default").await;
    let w2 = h.worker().await;
    assert_eq!(ask(&w2, &kept, "app_read_chat").await["ok"], true);
}

/// Past the idle-worker cap the least recently used idle worker is retired, and an idle chat
/// whose worker still runs a background job is never picked: retiring it would end the job, just
/// like one with a running sub-agent.
#[tokio::test(start_paused = true)]
async fn the_least_recently_used_idle_worker_is_retired_past_the_cap() {
    let mut h = harness_with(Limits {
        max_idle_workers: 1,
        ..limits()
    });
    let a = h.create().await;
    let mut wa = first_turn(&mut h, &a).await;
    let b = h.create().await;
    let mut wb = first_turn(&mut h, &b).await;
    // Two idle workers, cap one: the older (a) goes; b stays. The retirement follows b's turn
    // settling, so it is waited for as an event, with room for a loaded machine.
    wa.expect_within("shutdown", Duration::from_secs(30)).await;
    let got = wb.no_command_for(Duration::from_millis(200)).await;
    assert!(got.is_none(), "the newer stays; it got {got:?}");

    // b's idle worker picks up a background job, then a fresh chat c goes past the cap again.
    // Nothing retires now: held work is not idle, so the pool has room left — and above all b,
    // which would be next in line by age, keeps its worker for the job's sake.
    wb.emit(json!({
        "type": "background_tasks",
        "tasks": [{
            "id": "bg-1", "title": "a long build", "command": "npm run build",
            "kind": "shell", "startedAt": 1,
        }],
    }))
    .await;
    h.until("the live actor knows about the job", |h| {
        h.rt.live_thread(&b)
            .is_some_and(|t| !t.background_tasks.is_empty())
    })
    .await;
    let c = h.create().await;
    let mut wc = first_turn(&mut h, &c).await;
    let got = wb.no_command_for(Duration::from_millis(200)).await;
    assert!(
        got.is_none(),
        "the worker running the job is not retired; it got {got:?}"
    );
    let got = wc.no_command_for(Duration::from_millis(200)).await;
    assert!(got.is_none(), "the newest idle stays; it got {got:?}");
}

/// Model_catalogue {refresh: true} re-reads the catalogue from a live worker.
#[tokio::test(start_paused = true)]
async fn a_catalogue_refresh_reads_a_live_get_state() {
    let mut h = harness();
    let chat = h.create().await;
    let mut w = first_turn(&mut h, &chat).await;
    let api = h.api.clone();
    let call = tokio::spawn(async move {
        api.call(
            &main(),
            "model_catalogue",
            json!({"harness": "claude", "refresh": true}),
        )
        .await
        .unwrap()
    });
    let g = w.expect("get_state").await;
    w.respond(
        &g,
        json!({"models": [{"id": "fresh-model", "name": "Fresh"}]}),
    )
    .await;
    let c = call.await.unwrap();
    assert!(c["models"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["id"] == "fresh-model"));
}

/// The composer's permission-mode pick reaches the live worker as a
/// `set_permission_mode` line and is the next worker's start line. A worker's
/// `permission_mode_kept` line (Claude Code left plan mode, or refused the pick) moves the kept mode,
/// and a refused first pick is dropped; a pick no worker has had yet is not overridden. An unknown
/// mode is refused.
#[tokio::test(start_paused = true)]
async fn a_picked_permission_mode_reaches_the_worker_and_its_successors() {
    use crate::submit::{note_kept_mode as kept, permission_start_line as start};
    let line = |m: &str| Some(json!({"type": "set_permission_mode", "mode": m}));
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    let r = h
        .call(
            "chat_set_permission_mode",
            json!({"chatId": chat, "mode": "plan"}),
        )
        .await
        .unwrap();
    assert_eq!(r["mode"], "plan");
    let sent = w.expect("set_permission_mode").await;
    assert_eq!(sent["mode"], "plan");
    assert_eq!(start(&chat), line("plan"));
    kept(&chat, Some("default"));
    assert_eq!(
        start(&chat),
        line("default"),
        "the CLI left plan mode: the next worker resumes there"
    );
    kept(&chat, None);
    assert_eq!(start(&chat), None, "a refused pick is forgotten");
    // A pick no worker has had yet is not moved by an older worker's report.
    let other = h.create().await;
    assert_eq!(start(&other), None, "no pick");
    h.call(
        "chat_set_permission_mode",
        json!({"chatId": other, "mode": "acceptEdits"}),
    )
    .await
    .unwrap();
    kept(&other, Some("bypassPermissions"));
    assert_eq!(start(&other), line("acceptEdits"));
    // The last pick (plan mode aside) is where a chat the user starts from the new-chat page
    // begins, and Settings shows it; a chat started any other way (an agent, a crew, another
    // device, Telegram) begins in the launch mode.
    let s = h.call("runtime_settings_get", json!({})).await.unwrap();
    assert_eq!(s["permissionMode"], "acceptEdits");
    let cwd = h.work.to_string_lossy().into_owned();
    let made = |last: Option<bool>| {
        let mut args = json!({"cwd": cwd});
        if let Some(l) = last {
            args["startInLastMode"] = json!(l);
        }
        h.call("chat_create", args)
    };
    let mine = made(Some(true)).await.unwrap();
    assert_eq!(start(mine["id"].as_str().unwrap()), line("acceptEdits"));
    let theirs = made(None).await.unwrap();
    assert_eq!(start(theirs["id"].as_str().unwrap()), None);
    // A pick from another device is for that chat only: the new-chat default stays put.
    h.call(
        "chat_set_permission_mode",
        json!({"chatId": chat, "mode": "plan", "chatOnly": true}),
    )
    .await
    .unwrap();
    let s = h.call("runtime_settings_get", json!({})).await.unwrap();
    assert_eq!(s["permissionMode"], "acceptEdits");
    // A chat does not move the stored pick itself: the preference needs the user's approval.
    assert!(helm_hosttools::settings_allow::reason("newChatPermissionMode").is_some());
    let err = h
        .call(
            "chat_set_permission_mode",
            json!({"chatId": chat, "mode": "yolo"}),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "bad_args");
    let mut l = helm_hosttools::WorkerLines::new();
    crate::submit::register_worker_lines(&mut l);
    assert!(l.kinds().contains(&"permission_mode_kept"));
}

/// A send that lands while the previous worker is still winding down (a relaunch from any
/// cause) is never handed to the closing worker: the closing link is set aside and a fresh
/// worker starts, so the prompt reaches a worker that can answer and is not left uncertain.
#[tokio::test(start_paused = true)]
async fn a_send_during_a_worker_shutdown_starts_a_fresh_worker() {
    let mut h = harness();
    let local = Arc::new(FakeLocal {
        turns: Mutex::new(Vec::new()),
        outcome: Mutex::new(Ok("qwen3:8b".into())),
        gate: Mutex::new(None),
        finished: Mutex::new(Vec::new()),
        refreshed: Mutex::new(Vec::new()),
        picks: Mutex::new(Vec::new()),
        picture: Mutex::new(false),
        held_outcome: Mutex::new(None),
        limits: Mutex::default(),
        queue: Mutex::new(None),
    });
    h.rt.set_local_models(local.clone());
    let claude = h.create().await;
    let mut cw = first_turn(&mut h, &claude).await; // live idle worker, nothing has exited
    h.call(
        "chat_set_model",
        json!({"chatId": claude, "model": "local/ollama/qwen3:8b"}),
    )
    .await
    .unwrap();
    cw.expect("shutdown").await;
    // The old worker has not exited yet when the next send arrives, right after the switch.
    let (sid, _) = h.send(&claude, "carry on", "default").await;
    let mut wl = h.worker().await;
    assert!(
        wl.req.local.is_some(),
        "the fresh worker launches on the local server"
    );
    wl.ready().await;
    let p = wl.expect("prompt").await;
    assert_eq!(p["submissionId"], sid.as_str(), "the prompt reaches it");
    ack(&wl, &p).await;
    h.until("accepted", |h| h.state(&sid) == "accepted").await;
    assert!(
        cw.no_command_for(Duration::from_millis(150))
            .await
            .is_none(),
        "the closing worker is not handed the send"
    );
}

/// The saved Claude token reaches a Claude worker or helper only as the handover variable. A
/// local-model start never gets it, a stray value from the surrounding environment never
/// survives, it is not part of the launch file, and the usage meter's helper does not read it.
#[test]
fn the_saved_claude_token_is_handed_over_only_to_claude_starts() {
    use helm_workers::env::EnvMap;
    use helm_workers::launch::CLAUDE_TOKEN_ENV;
    const TOKEN: &str = "sk-ant-oat01-fake-chat-token-for-tests";
    let reads = Arc::new(AtomicU32::new(0));
    let source: ChatTokenSource = {
        let reads = reads.clone();
        Arc::new(move || {
            reads.fetch_add(1, Ordering::SeqCst);
            Some(TOKEN.to_owned())
        })
    };
    let none: ChatTokenSource = Arc::new(|| None);

    // A Claude worker or helper with a saved token: the variable, nothing else changes.
    let mut env = EnvMap::default();
    apply_chat_token(&mut env, Some(&source), false);
    assert_eq!(env.get(CLAUDE_TOKEN_ENV), Some(TOKEN));
    // Without a source or a token, the start is as it always was, and an inherited value (say
    // from the person's own environment) is dropped rather than passed on.
    for source in [None, Some(&none)] {
        let mut env = EnvMap::default();
        env.set(CLAUDE_TOKEN_ENV, "inherited");
        apply_chat_token(&mut env, source, false);
        assert_eq!(env.get(CLAUDE_TOKEN_ENV), None);
    }
    // A local-model start never gets it, and the store is not even read for one.
    let before = reads.load(Ordering::SeqCst);
    let mut env = EnvMap::default();
    env.set(CLAUDE_TOKEN_ENV, "inherited");
    apply_chat_token(&mut env, Some(&source), true);
    assert_eq!(env.get(CLAUDE_TOKEN_ENV), None);
    assert_eq!(reads.load(Ordering::SeqCst), before);

    // Never in the launch file (which the worker reads from disk, and logs can show).
    let rt = helm_workers::launch::ClaudeRuntime::default();
    let claude = helm_workers::launch::claude_launch(&rt, None, None, None, None);
    assert!(!serde_json::to_string(&claude).unwrap().contains(TOKEN));
    // Nor in what an env map prints about itself.
    assert!(!format!("{:?}", claude).contains(TOKEN));

    // The usage meter keeps the normal sign-in: its helper's source never names the variable.
    let usage = include_str!("../../../usage/src/helper.rs");
    assert!(!usage.contains("CLAUDE_TOKEN") && !usage.contains("chat_token"));
}
