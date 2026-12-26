//! Chats on a local model server.

use super::*;

/// The live thread's loading line, if it shows one.
fn loading_text(h: &H) -> Option<String> {
    h.events("thread")
        .last()
        .and_then(|e| e["thread"]["loading"]["text"].as_str().map(str::to_owned))
}

/// A chat on a local model: the id maps to the chat's two columns and back, its model is made
/// ready before the worker starts (with the loading line up until the first words), a refusal
/// gives the text back, its turns cost nothing, and another model on its server starts a new
/// worker. The cross-provider moves have their own tests.
#[tokio::test(start_paused = true)]
async fn a_local_chat_is_prepared_launched_and_costs_nothing() {
    let mut h = harness();
    // Chats of the earlier cases are left in mid-turn: they hold nobody up.
    h.db.write(|tx| helm_core::prefs::set_generic(tx, "localChatCap", &json!(0)))
        .unwrap();
    let (open, gate) = std::sync::mpsc::channel();
    let local = Arc::new(FakeLocal {
        turns: Mutex::new(Vec::new()),
        outcome: Mutex::new(Ok("qwen3:8b-helm-64k".into())),
        gate: Mutex::new(Some(gate)),
        finished: Mutex::new(Vec::new()),
        refreshed: Mutex::new(Vec::new()),
        picks: Mutex::new(Vec::new()),
        picture: Mutex::new(false),
        held_outcome: Mutex::new(None),
        limits: Mutex::default(),
        queue: Mutex::new(None),
    });
    h.rt.set_local_models(local.clone());
    let cwd = h.work.to_string_lossy().into_owned();

    // The one id maps to provider + model on create, and comes back whole.
    for (model, why) in [
        ("local/nope/x", "not set up"),
        ("local/ollama", "not valid"),
        // A picture model needs the image generation service, and a well formed id.
        ("image/ming", "Image generation is not available"),
        ("image/a/b", "picture model id is not valid"),
    ] {
        let e = h
            .call("chat_create", json!({"cwd": cwd, "model": model}))
            .await
            .unwrap_err();
        assert!(e.message.contains(why), "{model}: {}", e.message);
    }
    let made = h
        .call(
            "chat_create",
            json!({"cwd": cwd, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap();
    let chat = made["id"].as_str().unwrap().to_owned();
    assert_eq!(made["model"], "local/ollama/qwen3:8b");
    assert_eq!(made["started"], false, "nothing has run yet");
    assert_eq!(
        h.col(&format!(
            "SELECT provider || '|' || model FROM chats WHERE id = '{chat}'"
        )),
        ["ollama|qwen3:8b"]
    );
    // A new-chat default that names a server which is gone starts Claude's own default instead of
    // refusing every chat that asked for no model; an explicit local pick is still refused.
    h.call("runtime_settings_save", json!({"model": "local/gone/x"}))
        .await
        .unwrap();
    let fallback = h.call("chat_create", json!({"cwd": cwd})).await.unwrap();
    assert_eq!(fallback["model"], Value::Null);
    h.call(
        "runtime_settings_save",
        json!({"model": "local/ollama/qwen3:8b"}),
    )
    .await
    .unwrap();
    let default_local = h.call("chat_create", json!({"cwd": cwd})).await.unwrap();
    assert_eq!(default_local["model"], "local/ollama/qwen3:8b");
    // A chat opening from a source with a listed model opens on the model that source's pick
    // gives; a named model wins over it, a source with no list gets the new-chat default, and
    // with no pick it gets the new-chat default.
    *local.picks.lock().unwrap() = vec![(
        crate::types::ChatSource::Telegram,
        ("local/strata/everyday".into(), Some("high".into())),
    )];
    for (args, want) in [
        (
            json!({"cwd": cwd, "source": "telegram"}),
            "local/strata/everyday",
        ),
        (
            json!({"cwd": cwd, "source": "telegram", "model": "local/ollama/qwen3:8b"}),
            "local/ollama/qwen3:8b",
        ),
        (json!({"cwd": cwd}), "local/ollama/qwen3:8b"),
        (
            json!({"cwd": cwd, "source": "app"}),
            "local/ollama/qwen3:8b",
        ),
    ] {
        let made = h.call("chat_create", args.clone()).await.unwrap();
        assert_eq!(made["model"], want, "{args}");
    }
    // The entry's effort rides on the chat the pick opened; it does not ride on a chat whose
    // named model won over the pick.
    let picked = h
        .call("chat_create", json!({"cwd": cwd, "source": "telegram"}))
        .await
        .unwrap();
    assert_eq!(
        h.col(&format!(
            "SELECT thinking FROM chats WHERE id = '{}'",
            picked["id"].as_str().unwrap()
        )),
        ["high"]
    );
    let over = h
        .call(
            "chat_create",
            json!({"cwd": cwd, "source": "telegram", "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap();
    assert_eq!(
        h.col(&format!(
            "SELECT thinking FROM chats WHERE id = '{}'",
            over["id"].as_str().unwrap()
        )),
        ["xhigh"],
        "the named-model chat opens on the app's usual effort, not the entry's"
    );
    *local.picks.lock().unwrap() = Vec::new();
    let plain = h
        .call("chat_create", json!({"cwd": cwd, "source": "telegram"}))
        .await
        .unwrap();
    assert_eq!(plain["model"], "local/ollama/qwen3:8b");
    // While the graphics card is held a chat nobody sits in front of opens on Claude instead of a
    // local default whose first message would wait; one started in the app keeps the default.
    local.limits.lock().unwrap().unloaded = true;
    for (source, on) in [
        ("telegram", "default"),
        ("schedules", "default"),
        ("app", "local/ollama/qwen3:8b"),
    ] {
        let made = h
            .call("chat_create", json!({"cwd": cwd, "source": source}))
            .await
            .unwrap();
        assert_eq!(made["model"], on, "{source}");
    }
    local.limits.lock().unwrap().unloaded = false;
    // A model its server no longer lists: refused when named, and a default that names one falls
    // back to Claude's own default.
    let e = h
        .call(
            "chat_create",
            json!({"cwd": cwd, "model": "local/ollama/gone:1b"}),
        )
        .await
        .unwrap_err();
    assert!(e.message.contains("not installed"), "{}", e.message);
    h.call(
        "runtime_settings_save",
        json!({"model": "local/ollama/gone:1b"}),
    )
    .await
    .unwrap();
    let fell = h
        .call("chat_create", json!({"cwd": cwd, "source": "telegram"}))
        .await
        .unwrap();
    assert_eq!(fell["model"], Value::Null);
    h.call("runtime_settings_save", json!({"model": ""}))
        .await
        .unwrap();
    let cat = h
        .call("model_catalogue", json!({"harness": "claude"}))
        .await
        .unwrap();
    assert_eq!(cat["local"][0]["id"], "local/ollama/qwen3:8b");
    h.call(
        "model_catalogue",
        json!({"harness": "claude", "refresh": true}),
    )
    .await
    .unwrap();
    assert_eq!(
        *local.refreshed.lock().unwrap(),
        [false, true],
        "only a refresh asks the servers"
    );

    // Typing warms the model: the same preparation the send will use, but no turn opens. The
    // loading line shows while it runs, and one typing burst prepares only once.
    h.call("chat_warm", json!({"chatId": chat})).await.unwrap();
    h.until("the warm-up's loading line", |h| {
        loading_text(h) == Some("Loading qwen3:8b…".into())
    })
    .await;
    assert_eq!(h.status(&chat), "idle", "a warm-up opens no turn");
    assert_eq!(local.turns.lock().unwrap().len(), 1);
    h.call("chat_warm", json!({"chatId": chat})).await.unwrap();
    assert_eq!(
        local.turns.lock().unwrap().len(),
        1,
        "once until a turn starts"
    );

    // The send joins the warm-up that is still running behind the gate: it shows as starting
    // from now, a second send waits behind the same preparation, and no worker exists yet.
    let (sid, _) = h.send(&chat, "hello", "default").await;
    h.until("the send takes the warm-up over", |h| {
        h.status(&chat) == "starting"
    })
    .await;
    let (second, _) = h.send(&chat, "and this", "default").await;
    assert!(
        h.workers.try_recv().is_err(),
        "no worker before the model is ready"
    );
    open.send(()).unwrap();
    let mut w = h.worker().await;
    let l = w.req.local.clone().expect("a local launch");
    assert_eq!(
        (l.server_id.as_str(), l.model.as_str(), l.thinking_tokens),
        ("ollama", "qwen3:8b-helm-64k", 16_384),
        "the worker asks for the name preparation answered, with the effort as a thinking budget"
    );
    let server = l.server.expect("the server was looked up before the start");
    assert_eq!(
        (server.key.as_str(), server.lean),
        ("sk-fake-local-key", true)
    );
    assert!(
        !format!("{:?}", w.req).contains("sk-fake-local-key"),
        "a request never prints the key"
    );
    // What the real spawner writes: the chat's effort stays in launch.json (the worker maps it to
    // the thinking budget), the model and server are set, and the key goes to the environment only.
    assert_eq!(w.req.effort.as_deref(), Some("xhigh"));
    let rt = helm_workers::launch::ClaudeRuntime::default();
    let mut claude = helm_workers::launch::claude_launch(
        &rt,
        None,
        w.req.model.clone(),
        w.req.effort.clone(),
        None,
    );
    let mut env = helm_workers::env::EnvMap::default();
    apply_local_launch(&mut claude, &mut env, w.req.local.as_ref().unwrap()).unwrap();
    assert_eq!(claude.effort.as_deref(), Some("xhigh"));
    assert_eq!(claude.model.as_deref(), Some("qwen3:8b-helm-64k"));
    assert_eq!(
        env.get(helm_workers::launch::LOCAL_KEY_ENV),
        Some("sk-fake-local-key")
    );
    let file = serde_json::to_string(&claude).unwrap();
    assert!(file.contains(r#""effort":"xhigh""#) && !file.contains("sk-fake-local-key"));
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], sid.as_str());
    let steer = w.expect("prompt").await;
    assert_eq!(
        (
            steer["submissionId"].as_str(),
            steer["streamingBehavior"].as_str()
        ),
        (Some(second.as_str()), Some("steer"))
    );
    ack(&w, &p).await;
    ack(&w, &steer).await;
    w.emit(json!({"type": "agent_start"})).await;
    echo(&w, &sid).await;
    w.emit(json!({"type": "submission_delivered", "submissionId": second}))
        .await;
    assert!(
        loading_text(&h).is_some(),
        "the line stays up until the model's first words"
    );
    reply(&h, &w, "msg_1", "Hi from the local model").await;
    h.until("the line is gone", |h| loading_text(h).is_none())
        .await;

    // Whatever cost Claude Code worked out is not real: tokens are kept, the cost is nothing.
    w.emit(json!({"type": "usage", "inputTokens": 12, "outputTokens": 30, "cacheReadTokens": 0, "cacheWriteTokens": 0, "costUsd": 0.05,
        "running": {"inputTokens": 12, "outputTokens": 30, "cacheReadTokens": 0, "cacheWriteTokens": 0, "costUsd": 0.05}}))
        .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-local"}))
        .await;
    h.until("chat idle", |h| h.status(&chat) == "idle").await;
    assert_eq!(
        h.col(
            "SELECT input_tokens || '/' || output_tokens || '/' || cost_usd || '/' || provider FROM chat_turn_usage"
        ),
        ["12/30/0.0/local"]
    );
    h.until("the keep-alive is set again", |_| {
        !local.finished.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        *local.finished.lock().unwrap(),
        [(
            chat.to_string(),
            "ollama".to_owned(),
            "qwen3:8b-helm-64k".to_owned()
        )]
    );
    let turns = local.turns.lock().unwrap().clone();
    assert_eq!(
        turns.len(),
        1,
        "one preparation covered the warm-up and both sends"
    );
    assert_eq!(
        (turns[0].server_id.as_str(), turns[0].launched.clone()),
        ("ollama", None)
    );
    h.until("session saved", |h| {
        crate::session_log::ClaudeBinding::load(&h.profile.path("sessions"), &chat)
            .is_some_and(|b| b.native_session_id.is_some())
    })
    .await;
    let got = h.call("chat_get", json!({"chatId": chat})).await.unwrap();
    assert_eq!(got["chat"]["started"], true, "its first turn ran");

    // The worker compacts within the window it was launched with. A turn whose check finds the
    // server on the same window, or on one nobody knows, goes to the running worker; one that
    // finds another window (the server was restarted with other launch words) gets a fresh
    // worker at the new size first, resuming the same session.
    for (window, relaunch) in [(Some(65_536), false), (Some(131_072), true), (None, false)] {
        local.limits.lock().unwrap().window = window;
        let (sid, _) = h.send(&chat, "go on", "default").await;
        if relaunch {
            w.expect("shutdown").await;
            w.exit().await;
            w = h.worker().await;
            let server = w
                .req
                .local
                .clone()
                .and_then(|l| l.server)
                .expect("a local launch");
            assert_eq!(
                (server.context_tokens, w.req.resume_session_id.as_deref()),
                (window, Some("native-local")),
                "the new worker runs at the new size, on the same session"
            );
            w.ready().await;
        }
        let p = w.expect("prompt").await;
        assert_eq!(p["submissionId"], sid.as_str(), "{window:?}");
        ack(&w, &p).await;
        w.emit(json!({"type": "agent_start"})).await;
        echo(&w, &sid).await;
        w.emit(
            json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-local"}),
        )
        .await;
        h.until("chat idle", |h| h.status(&chat) == "idle").await;
    }
    assert!(
        h.workers.try_recv().is_err(),
        "one new worker, for the one change of window"
    );
    local.limits.lock().unwrap().window = Some(65_536);

    // A started chat can change its model. Another model on the same server starts a new worker;
    // a move across providers (to Claude, or to another server) has its own tests below.
    let moved = h
        .call(
            "chat_set_model",
            json!({"chatId": chat, "model": "local/ollama/llama3:8b"}),
        )
        .await
        .unwrap();
    assert_eq!(moved["model"], "local/ollama/llama3:8b");
    w.expect("shutdown").await;
    w.exit().await;
    h.until("the old worker is gone", |h| {
        h.events("thread")
            .last()
            .is_some_and(|e| e["thread"]["status"] == "idle")
    })
    .await;

    // A refusal starts no turn: the chat is idle, says why in the transcript and the text is
    // back in the draft.
    *local.outcome.lock().unwrap() =
        Err("llama3:8b can't load while Strata is answering in Notes.".into());
    let (refused, _) = h.send(&chat, "try again please", "default").await;
    h.until("the refusal", |h| h.state(&refused) == "rejected")
        .await;
    h.until("idle again", |h| h.status(&chat) == "idle").await;
    assert_eq!(
        h.col(&format!("SELECT draft FROM chats WHERE id = '{chat}'")),
        ["try again please"]
    );
    assert!(texts(&h, &chat)
        .iter()
        .any(|t| t == "context:llama3:8b can't load while Strata is answering in Notes."));

    // A message the app itself sent (a wait firing, a schedule) has nobody to send it again: it
    // waits, the chat is tried again later, and the draft is left alone.
    let app_sid = uuid::Uuid::new_v4().to_string();
    crate::submit::host_send(
        &h.rt,
        crate::submit::HostSend {
            chat_id: &chat,
            submission_id: &app_sid,
            text: "a wait fired",
            origin: crate::types::SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    h.until("the start failed", |h| h.status(&chat) == "interrupted")
        .await;
    assert_eq!(h.state(&app_sid), "saved");
    assert_eq!(
        h.col("SELECT kind || ' ' || state FROM chat_failures"),
        ["local-server retrying"]
    );
    assert_eq!(
        h.col(&format!("SELECT draft FROM chats WHERE id = '{chat}'")),
        ["try again please"]
    );

    // Stop while the model is being made ready: nothing was sent, the text goes back to the draft.
    let (open, gate) = std::sync::mpsc::channel();
    *local.gate.lock().unwrap() = Some(gate);
    *local.outcome.lock().unwrap() = Ok("llama3:8b".into());
    let (held, _) = h.send(&chat, "never mind", "default").await;
    h.until("the line", |h| {
        loading_text(h) == Some("Loading llama3:8b…".into())
    })
    .await;
    h.call("chat_stop", json!({"chatId": chat})).await.unwrap();
    open.send(()).unwrap();
    h.until("stopped", |h| h.state(&held) == "rejected").await;
    assert_eq!(
        h.col(&format!("SELECT draft FROM chats WHERE id = '{chat}'")),
        ["try again please\n\nnever mind"]
    );
    assert_eq!(h.status(&chat), "stopped");

    // The once-between-turns rule does not lean on a preparation still being in flight: a finished
    // warm-up is still not followed by another one until a turn starts.
    let n = |id: &str| {
        local
            .turns
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.chat_id == id)
            .count()
    };
    let created = h
        .call(
            "chat_create",
            json!({"cwd": cwd, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap();
    let warmed_chat = created["id"].as_str().unwrap().to_owned();
    h.call("chat_warm", json!({"chatId": &warmed_chat}))
        .await
        .unwrap();
    h.until("the warm-up ran and answered", |_| n(&warmed_chat) == 1)
        .await;
    h.until("its line is gone with it", |h| loading_text(h).is_none())
        .await;
    h.call("chat_warm", json!({"chatId": &warmed_chat}))
        .await
        .unwrap();
    assert_eq!(
        n(&warmed_chat),
        1,
        "typing does not prepare twice between turns"
    );
    assert_eq!(
        h.status(&warmed_chat),
        "idle",
        "and a warm-up opens no turn"
    );

    // Type, pick another model, then send: a warm-up no send has taken over does not answer for
    // the new model — the send prepares that one instead.
    *local.outcome.lock().unwrap() = Ok("llama3:8b".into());
    let (open2, gate2) = std::sync::mpsc::channel();
    *local.gate.lock().unwrap() = Some(gate2);
    let changed = h
        .call(
            "chat_create",
            json!({"cwd": cwd, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap();
    let changed_chat = changed["id"].as_str().unwrap().to_owned();
    h.call("chat_warm", json!({"chatId": &changed_chat}))
        .await
        .unwrap();
    h.until("the first warm-up waits behind the gate", |h| {
        loading_text(h) == Some("Loading qwen3:8b…".into())
    })
    .await;
    h.call(
        "chat_set_model",
        json!({"chatId": &changed_chat, "model": "local/ollama/llama3:8b"}),
    )
    .await
    .unwrap();
    h.until("the model change took the warm-up down with it", |h| {
        loading_text(h).is_none()
    })
    .await;
    let (moved_sid, _) = h.send(&changed_chat, "hello", "default").await;
    h.until("the new model gets its own preparation", |_| {
        n(&changed_chat) == 2
    })
    .await;
    open2.send(()).unwrap();
    let w2 = h.worker().await;
    assert_eq!(
        w2.req
            .local
            .as_ref()
            .expect("a local launch")
            .model
            .as_str(),
        "llama3:8b",
        "the worker is launched for the model chosen now, not the one first warmed"
    );
    assert_eq!(
        local
            .turns
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.chat_id == changed_chat)
            .map(|t| t.model.as_str())
            .collect::<Vec<_>>(),
        ["qwen3:8b", "llama3:8b"],
        "the dropped warm-up finished, but never answered for the send"
    );

    // A message waiting on the old model's load goes out on the model chosen meanwhile: to
    // another local model it is prepared afresh (the old load's late answer is ignored), and to
    // a Claude model it needs no load at all.
    for (target, expect_local) in [
        ("local/ollama/llama3:8b", Some("llama3:8b")),
        ("opus", None),
    ] {
        *local.outcome.lock().unwrap() = Ok("llama3:8b".into());
        // The first model's load is held at the gate and answers with a name nothing else uses,
        // so its late answer can be told apart from the new model's own.
        *local.held_outcome.lock().unwrap() = Some(Ok("stale-name".into()));
        let (open3, gate3) = std::sync::mpsc::channel();
        *local.gate.lock().unwrap() = Some(gate3);
        let racing = h
            .call(
                "chat_create",
                json!({"cwd": cwd, "model": "local/ollama/qwen3:8b"}),
            )
            .await
            .unwrap();
        let racing_chat = racing["id"].as_str().unwrap().to_owned();
        let before = n(&racing_chat);
        let (racing_sid, _) = h.send(&racing_chat, "hello", "default").await;
        h.until("the first model's load is waiting", |_| {
            n(&racing_chat) == before + 1
        })
        .await;
        h.call(
            "chat_set_model",
            json!({"chatId": &racing_chat, "model": target}),
        )
        .await
        .unwrap();
        if expect_local.is_some() {
            h.until("the new model is prepared too", |_| {
                n(&racing_chat) == before + 2
            })
            .await;
        }
        let w3 = h.worker().await; // arrives without the old load being released
        assert_eq!(
            w3.req.local.as_ref().map(|l| l.model.as_str()),
            expect_local,
            "the turn starts on the model chosen while it waited ({target})"
        );
        open3.send(()).unwrap();
        assert_ne!(h.state(&racing_sid), "rejected");
    }

    // A later turn waiting on its load, with the chat's idle local worker still up, is moved to
    // another model: the worker is replaced for the new model, and since no agents were running
    // no notice says any were stopped.
    *local.outcome.lock().unwrap() = Ok("qwen3:8b".into());
    let later = h
        .call(
            "chat_create",
            json!({"cwd": cwd, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap();
    let later_chat = later["id"].as_str().unwrap().to_owned();
    let (first_sid, _) = h.send(&later_chat, "hello", "default").await;
    let mut w4 = h.worker().await;
    w4.ready().await;
    let p4 = w4.expect("prompt").await;
    ack(&w4, &p4).await;
    w4.emit(json!({"type": "agent_start"})).await;
    echo(&w4, &first_sid).await;
    w4.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-later"}))
        .await;
    h.until("the first turn is over", |h| {
        h.status(&later_chat) == "idle"
    })
    .await;
    *local.outcome.lock().unwrap() = Ok("llama3:8b".into());
    *local.held_outcome.lock().unwrap() = Some(Ok("stale-name".into()));
    let (open4, gate4) = std::sync::mpsc::channel();
    *local.gate.lock().unwrap() = Some(gate4);
    let before = n(&later_chat);
    h.send(&later_chat, "again", "default").await;
    h.until("the second turn's load is waiting", |_| {
        n(&later_chat) == before + 1
    })
    .await;
    h.call(
        "chat_set_model",
        json!({"chatId": &later_chat, "model": "local/ollama/llama3:8b"}),
    )
    .await
    .unwrap();
    w4.expect("shutdown").await;
    let w5 = h.worker().await; // arrives without the old load being released
    assert_eq!(
        w5.req.local.as_ref().map(|l| l.model.as_str()),
        Some("llama3:8b"),
        "the next turn starts on the model chosen while it waited"
    );
    open4.send(()).unwrap();
    assert!(
        !texts(&h, &later_chat)
            .iter()
            .any(|t| t.contains("Background agents were stopped")),
        "nothing was running, so nothing is said to have been stopped"
    );

    // A warm-up that fails stays quiet: no refusal, no turn — and no line left up in an idle chat.
    *local.outcome.lock().unwrap() = Err("no room on the server for that".into());
    let failed = h
        .call(
            "chat_create",
            json!({"cwd": cwd, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap();
    let failed_chat = failed["id"].as_str().unwrap().to_owned();
    h.call("chat_warm", json!({"chatId": &failed_chat}))
        .await
        .unwrap();
    h.until("the attempt ran", |_| n(&failed_chat) == 1).await;
    h.until("nothing is left showing", |h| loading_text(h).is_none())
        .await;
    assert_eq!(
        h.status(&failed_chat),
        "idle",
        "a failed warm-up starts nothing"
    );
    assert_ne!(
        h.state(&moved_sid),
        "rejected",
        "the send that replaced the warm-up was never refused"
    );

    // A chat that has started may still move from Claude to a local model: the next worker
    // resumes the same native session, so the conversation carries across the switch.
    let claude = h.create().await;
    h.call(
        "chat_set_model",
        json!({"chatId": claude, "model": "local/ollama/qwen3:8b"}),
    )
    .await
    .unwrap();
    h.call("chat_set_model", json!({"chatId": claude, "model": "opus"}))
        .await
        .unwrap();
    h.send(&claude, "first", "default").await;
    let mut cw = h.worker().await;
    cw.ready().await;
    let p = cw.expect("prompt").await;
    ack(&cw, &p).await;
    echo(&cw, p["submissionId"].as_str().unwrap()).await;
    cw.emit(json!({"type": "agent_start"})).await;
    cw.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-claude"}))
        .await;
    h.until("session saved", |h| {
        crate::session_log::ClaudeBinding::load(&h.profile.path("sessions"), &claude)
            .is_some_and(|b| b.native_session_id.is_some())
    })
    .await;
    let moved = h
        .call(
            "chat_set_model",
            json!({"chatId": claude, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap();
    assert_eq!(moved["model"], "local/ollama/qwen3:8b");
    cw.expect("shutdown").await;
    cw.exit().await;
    *local.outcome.lock().unwrap() = Ok("qwen3:8b-helm-64k".into());
    h.send(&claude, "carry on", "default").await;
    let wl = h.worker().await;
    assert_eq!(
        wl.req.resume_session_id.as_deref(),
        Some("native-claude"),
        "the local worker resumes the chat's Claude session: the conversation carries over"
    );
    assert!(wl.req.local.is_some(), "launched against the local server");
}

/// A worker that exits while the chat's model is still being made ready had not been given the
/// message: it waits on with its picture, and goes to a worker of its own once the model is ready.
#[tokio::test(start_paused = true)]
async fn a_worker_exit_during_preparation_leaves_the_message_waiting() {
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
    let cwd = h.work.to_string_lossy().into_owned();
    let chat = h
        .call(
            "chat_create",
            json!({"cwd": cwd, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    h.send(&chat, "first", "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    echo(&w, p["submissionId"].as_str().unwrap()).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-lm"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    // The next send is making its model ready when the worker exits behind it.
    let (open, gate) = std::sync::mpsc::channel();
    *local.gate.lock().unwrap() = Some(gate);
    // The second send carries a picture, which stays with it.
    use base64::Engine as _;
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(10u32.to_be_bytes());
    png.extend(10u32.to_be_bytes());
    png.extend([8, 6, 0, 0, 0]);
    let put = h
        .call(
            "attachment_put",
            json!({"chatId": chat, "name": "gone.png", "mime": "image/png",
                   "bytes": base64::engine::general_purpose::STANDARD.encode(&png)}),
        )
        .await
        .unwrap();
    let img = put["attachmentId"].as_str().unwrap().to_owned();
    let sid = uuid::Uuid::new_v4().to_string();
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": sid, "text": "second", "action": "default",
               "draftRevision": 0, "attachments": [img.clone()]}),
    )
    .await
    .unwrap();
    h.until("the preparation", |h| h.status(&chat) == "starting")
        .await;
    w.exit().await;
    h.until("the exit is seen", |h| {
        std::fs::read_to_string(h.profile.path("diagnostics/worker-exits.log"))
            .is_ok_and(|l| l.contains(&chat))
    })
    .await;
    assert_eq!(
        (h.status(&chat).as_str(), h.state(&sid).as_str()),
        ("starting", "saved")
    );
    assert!(h.workers.try_recv().is_err(), "no worker before the model");
    open.send(()).unwrap();
    let mut w = h.worker().await;
    assert_eq!(w.req.resume_session_id.as_deref(), Some("native-lm"));
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], sid.as_str());
    assert_eq!(p["images"].as_array().map(Vec::len), Some(1), "{p}");
}

/// A chat whose local model has gone, new or under way, goes on with the one that stands in for
/// it, and its message goes along. A turn that waits for the graphics card says so while it does.
#[tokio::test(start_paused = true)]
async fn a_local_model_that_went_is_replaced_and_a_wait_for_the_card_is_shown() {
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
    let cwd = h.work.to_string_lossy().into_owned();
    let made = h
        .call(
            "chat_create",
            json!({"cwd": cwd, "model": "local/ollama/gone-with-heir"}),
        )
        .await
        .unwrap();
    assert_eq!(made["model"], "local/ollama/qwen3:8b");
    let chat = made["id"].as_str().unwrap().to_owned();
    let told = || h.events("runtime_notice").len();
    assert_eq!(told(), 1);

    let row = format!("SELECT model FROM chats WHERE id = '{chat}'");
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET model = 'gone-with-heir' WHERE id = ?1",
            [&chat],
        )
    })
    .unwrap();
    h.send(&chat, "carry on", "default").await;
    let mut w = h.worker().await;
    assert_eq!(h.col(&row), ["qwen3:8b"]);
    assert_eq!(w.req.local.as_ref().unwrap().model, "qwen3:8b");
    let asked: Vec<_> = local
        .turns
        .lock()
        .unwrap()
        .iter()
        .map(|t| (t.model.clone(), t.lane))
        .collect();
    let typed = crate::local::Lane::Typed;
    assert_eq!(
        asked,
        [
            ("gone-with-heir".to_owned(), typed),
            ("qwen3:8b".to_owned(), typed)
        ]
    );
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    echo(&w, p["submissionId"].as_str().unwrap()).await;

    h.rt.card_wait(&chat, Some("Paused for a picture."));
    h.until("the wait shows", |h| {
        loading_text(h).as_deref() == Some("Paused for a picture.")
    })
    .await;
    h.rt.card_wait(&chat, None);
    h.until("the wait is over", |h| loading_text(h).is_none())
        .await;
}

/// A turn waits as long as it takes for a busy local model server. One that is gone or broken ends
/// the turn after a few minutes, and the chat is tried again as after any other failure.
#[tokio::test(start_paused = true)]
async fn a_turn_waits_out_a_busy_server_but_not_a_broken_one() {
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
    let cwd = h.work.to_string_lossy().into_owned();
    // (what each try, a minute apart, is answered with; the chat's status after them)
    for (tries, want) in [
        (vec![json!(503); 30], "running"),
        // Busy again before the time is up: the server is there after all.
        (
            vec![json!(null), json!(500), json!(529), json!(500), json!(503)],
            "running",
        ),
        (
            vec![json!(null), json!(500), json!(401), json!(500)],
            "interrupted",
        ),
    ] {
        let made = json!({"cwd": cwd, "model": "local/ollama/qwen3:8b"});
        let made = h.call("chat_create", made).await.unwrap();
        let chat = made["id"].as_str().unwrap().to_owned();
        let (sid, _) = h.send(&chat, "start", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        ack(&w, &p).await;
        w.emit(json!({"type": "agent_start"})).await;
        echo(&w, &sid).await;
        h.until("running", |h| h.status(&chat) == "running").await;
        for (i, status) in tries.iter().enumerate() {
            if i > 0 {
                w.try_emit(json!({"type": "auto_retry_end", "state": "retried", "attempt": i}))
                    .await;
            }
            w.try_emit(json!({"type": "auto_retry_start", "attempt": i + 1, "errorStatus": status, "waiting": false}))
                .await;
            tokio::time::sleep(Duration::from_secs(61)).await;
        }
        assert_eq!(h.status(&chat), want, "{tries:?}");
        let failure = h.col(&format!(
            "SELECT kind || ' ' || state FROM chat_failures WHERE chat_id = '{chat}'"
        ));
        if want == "running" {
            assert!(failure.is_empty(), "{tries:?}");
        } else {
            assert_eq!(failure, ["local-server retrying"]);
        }
    }
    // Claude Code says nothing about a helper's request that keeps failing, so Helm asks the
    // server while helpers run: in the middle of the chat's own turn, and after it.
    for turn_over in [false, true] {
        let made = json!({"cwd": cwd, "model": "local/ollama/qwen3:8b"});
        let made = h.call("chat_create", made).await.unwrap();
        let chat = made["id"].as_str().unwrap().to_owned();
        let (sid, _) = h.send(&chat, "start", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        ack(&w, &p).await;
        w.emit(json!({"type": "agent_start"})).await;
        echo(&w, &sid).await;
        w.emit(json!({"type": "subagent_start", "toolCallId": "sa_1", "name": "coder"}))
            .await;
        h.until("the helper runs", |h| {
            h.rt.live_thread(&chat)
                .is_some_and(|t| t.subagents_running == 1)
        })
        .await;
        if turn_over {
            w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
                .await;
        }
        let up = if turn_over { "idle" } else { "running" };
        h.until("the turn's status", |h| h.status(&chat) == up)
            .await;
        // Down for two minutes, back, and down for two again: never long enough at a stretch.
        for (answers, minutes, want) in [
            (false, 2, up),
            (true, 1, up),
            (false, 2, up),
            (false, 2, "interrupted"),
        ] {
            local.limits.lock().unwrap().answers = Some(answers);
            tokio::time::sleep(Duration::from_secs(60 * minutes)).await;
            assert_eq!(h.status(&chat), want, "over: {turn_over}");
        }
        assert_eq!(
            h.col(&format!(
                "SELECT kind || ' ' || state || ' ' || error FROM chat_failures WHERE chat_id = '{chat}'"
            )),
            ["local-server retrying The local model server kept failing for 3 minutes."]
        );
        local.limits.lock().unwrap().answers = None;
    }
}

/// The model server answers one request at a time. Two of Helm's chats open turns on it in turn:
/// the later one says how many would be answered before it, the first one says the server is busy
/// without a number, and neither counts as stalled while it waits. Its first words end the wait
/// (silence starts it again); a turn that ends takes the flag with it.
#[tokio::test(start_paused = true)]
async fn local_chats_say_who_the_model_server_is_busy_with() {
    // The wait check runs on the maintenance tick, so the test speeds the tick up.
    let mut h = harness_with(Limits {
        tick: Duration::from_millis(50),
        ..limits()
    });
    // And it wants the ordinary stall rule live: five 100 ms units, so the quiet span below
    // crosses a full window and a wrongly-flagged waiting chat would show. (The harness parks
    // the window for every other test.)
    h.db.write(|tx| helm_core::prefs::set_generic(tx, "stallMinutes", &json!(5)))
        .unwrap();
    // The server says it is working on a request. How many of Helm's own chats would be answered
    // first is Helm's own count: the server cannot tell whose request is whose.
    let local = Arc::new(FakeLocal {
        turns: Mutex::new(Vec::new()),
        outcome: Mutex::new(Ok("alpha-model".into())),
        gate: Mutex::new(None),
        finished: Mutex::new(Vec::new()),
        refreshed: Mutex::new(Vec::new()),
        picks: Mutex::new(Vec::new()),
        picture: Mutex::new(false),
        held_outcome: Mutex::new(None),
        limits: Mutex::default(),
        queue: Mutex::new(Some(crate::local::QueueInfo {
            busy: true,
            queued: None,
        })),
    });
    h.rt.set_local_models(local.clone());
    let cwd = h.work.to_string_lossy().into_owned();
    let ahead = |h: &H, id: &str| {
        h.col(&format!(
            "SELECT local_ahead FROM chat_activity WHERE chat_id = '{id}'"
        ))
    };
    // The chat record's own reading of it (what the header, sidebar and dock show), read the
    // way the chat ops read it; polled, since the tick that sets it runs on its own task.
    let record = |h: &H, id: &str| -> Option<i64> {
        h.db.snapshot(|tx| crate::store::get_chat(tx, id, 0))
            .unwrap()
            .unwrap()
            .local_ahead
    };

    let one = h
        .call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/alpha"}),
        )
        .await
        .unwrap();
    let first = one["id"].as_str().unwrap().to_owned();
    let two = h
        .call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/beta"}),
        )
        .await
        .unwrap();
    let second = two["id"].as_str().unwrap().to_owned();

    // The first chat's turn opens and stays quiet while the server works. Nothing of Helm's is
    // ahead of it, so the wait shows without a count — which also covers a request from outside
    // Helm holding the server, the shape of the real complaint.
    let _ = h.send(&first, "first job", "default").await;
    let mut w1 = h.worker().await;
    w1.ready().await;
    let p1 = w1.expect("prompt").await;
    ack(&w1, &p1).await;
    w1.emit(json!({"type": "agent_start"})).await;
    h.until("the quiet chat shows the wait", |h| {
        ahead(h, &first) == ["0"]
    })
    .await;
    h.until("the record carries it", |h| record(h, &first) == Some(0))
        .await;

    // The second chat's turn opens afterwards on the same server: one of ours stands ahead of it.
    let _ = h.send(&second, "second job", "default").await;
    let mut w2 = h.worker().await;
    w2.ready().await;
    let p2 = w2.expect("prompt").await;
    ack(&w2, &p2).await;
    w2.emit(json!({"type": "agent_start"})).await;
    h.until("the later chat counts one ahead", |h| {
        ahead(h, &second) == ["1"]
    })
    .await;
    assert_eq!(ahead(&h, &first), ["0"], "the first stays without a count");
    h.until("the later chat's record counts one ahead", |h| {
        record(h, &second) == Some(1)
    })
    .await;

    // Neither is a stall: standing at the model server has an explanation, so the "may be stuck"
    // flag (five units of quiet) is not set for a waiting chat.
    tokio::time::sleep(Duration::from_millis(650)).await;
    for id in [&first, &second] {
        assert_eq!(
            h.col(&format!(
                "SELECT stalled FROM chat_activity WHERE chat_id = '{id}'"
            )),
            ["0"],
            "the wait is not a stall"
        );
    }

    // The state both chats show is `queued`, with the queue position, and the server summary
    // counts them as waiting rather than working — what an orchestrator reads before starting
    // yet another local chat.
    let state_json = |h: &H, id: &str| -> Value {
        serde_json::from_str(
            &h.col(&format!(
                "SELECT COALESCE(state, 'null') FROM chat_activity WHERE chat_id = '{id}'"
            ))[0],
        )
        .unwrap()
    };
    assert_eq!(state_json(&h, &second)["kind"], "queued");
    assert_eq!(
        state_json(&h, &second)["ahead"],
        1,
        "the later chat's queued state names its place in the queue"
    );
    assert_eq!(state_json(&h, &first)["kind"], "queued");
    let loads = h.rt.local_load();
    assert_eq!(loads.len(), 1, "one server carries both");
    assert_eq!(loads[0].server_id, "strata");
    assert_eq!(loads[0].queued, 2, "both turns are waiting, not working");
    assert_eq!(loads[0].working, 0);

    // The model's first words end the wait for that chat…
    w2.emit(json!({"type": "message_start", "message": {"id": "m1", "role": "assistant", "content": []}}))
        .await;
    h.until("the wait ends at the first words", |h| {
        ahead(h, &second) == ["NULL"]
    })
    .await;
    // …and a unit of quiet starts it again: the answer stopped with the first chat still
    // unanswered ahead of it.
    h.until("a fresh wait counts the first chat again", |h| {
        ahead(h, &second) == ["1"]
    })
    .await;

    // A turn that ends takes the flag with it.
    w1.emit(json!({"type": "message_start", "message": {"id": "m0", "role": "assistant", "content": []}}))
        .await;
    w1.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-a"}))
        .await;
    h.until("the first chat is idle and not waiting", |h| {
        h.status(&first) == "idle" && ahead(h, &first) == ["NULL"]
    })
    .await;
    // The second chat: nothing of Helm's is ahead now, but the server's own answer (read at most
    // every ten seconds, so still the last one) says it is working: a wait without a count.
    h.until("the second chat waits without a count", |h| {
        ahead(h, &second) == ["0"]
    })
    .await;
    w2.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-b"}))
        .await;
    h.until("the second turn ends", |h| {
        h.status(&second) == "idle" && ahead(h, &second) == ["NULL"]
    })
    .await;
    assert_eq!(record(&h, &second), None, "an idle chat carries no flag");
    w1.exit().await;
    w2.exit().await;
}

/// A local model server carries a soft cap of our chats. A new local turn whose server already
/// carries the cap waits at its start — visibly queued, with its place in line, and nothing
/// asked of the server — and opens by itself when a place frees.
#[tokio::test(start_paused = true)]
async fn new_local_turns_wait_when_the_server_carries_its_cap() {
    let mut h = harness_with(Limits {
        tick: Duration::from_millis(50),
        ..limits()
    });
    h.db.write(|tx| helm_core::prefs::set_generic(tx, "localChatCap", &json!(2)))
        .unwrap();
    let local = Arc::new(FakeLocal {
        turns: Mutex::new(Vec::new()),
        outcome: Mutex::new(Ok("m-one".into())),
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
    let cwd = h.work.to_string_lossy().into_owned();
    let asked =
        |_: &H, id: &str| -> bool { local.turns.lock().unwrap().iter().any(|t| t.chat_id == id) };

    let new_id = |r: Value| r["id"].as_str().unwrap().to_owned();
    let first = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    h.send(&first, "job one", "default").await;
    let mut w1 = h.worker().await;
    w1.ready().await;
    let p1 = w1.expect("prompt").await;
    ack(&w1, &p1).await;
    w1.emit(json!({"type": "agent_start"})).await;
    let second = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    h.send(&second, "job two", "default").await;
    let mut w2 = h.worker().await;
    w2.ready().await;
    let p2 = w2.expect("prompt").await;
    ack(&w2, &p2).await;
    w2.emit(json!({"type": "agent_start"})).await;

    // The cap (two) stands: the third chat's turn waits at its start.
    let third = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    let (sid3, _) = h.send(&third, "job three", "default").await;
    h.until("the third waits at its start", |h| {
        h.status(&third) == "starting" && h.state(&sid3) == "saved" && !asked(h, &third)
    })
    .await;
    h.until("and shows its place in line", |h| {
        h.col(&format!(
            "SELECT local_ahead FROM chat_activity WHERE chat_id = '{third}'"
        )) == ["1"]
            && serde_json::from_str::<Value>(
                &h.col(&format!(
                    "SELECT COALESCE(state, 'null') FROM chat_activity WHERE chat_id = '{third}'"
                ))[0],
            )
            .unwrap()["kind"]
                == "queued"
    })
    .await;
    assert_eq!(h.state(&sid3), "saved", "nothing was sent to the server");
    assert!(!asked(&h, &third), "and its model was never asked to load");
    let loads = h.rt.local_load();
    assert_eq!(
        loads[0].working + loads[0].queued,
        3,
        "the summary counts the wait with the work"
    );
    assert!(
        loads[0].queued >= 1,
        "the waiting chat shows as queued, not working"
    );

    // A place frees when the first turn ends: the waiting one goes out on its own, no new send.
    w1.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-c1"}))
        .await;
    h.until("the freed place takes the third turn", |h| asked(h, &third))
        .await;
    let mut w3 = h.worker().await;
    assert_eq!(
        w3.req.local.as_ref().map(|l| l.model.as_str()),
        Some("m-one"),
        "launched on the server, not piled onto it"
    );
    w3.ready().await;
    let p3 = w3.expect("prompt").await;
    assert_eq!(
        p3["submissionId"],
        sid3.as_str(),
        "the same message opens the turn"
    );

    // Cap one, one chat working and two waiting: the waiters do not count each other as busy,
    // so the oldest starts the moment the place frees, and the next only after it.
    ack(&w3, &p3).await;
    w3.emit(json!({"type": "agent_start"})).await;
    w2.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-c2"}))
        .await;
    w3.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-c3"}))
        .await;
    h.until("the first three chats are idle", |h| {
        [&first, &second, &third]
            .iter()
            .all(|c| h.status(c) == "idle")
    })
    .await;
    h.db.write(|tx| helm_core::prefs::set_generic(tx, "localChatCap", &json!(1)))
        .unwrap();
    let c4 = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    h.send(&c4, "job four", "default").await;
    let mut w4 = h.worker().await;
    w4.ready().await;
    let p4 = w4.expect("prompt").await;
    ack(&w4, &p4).await;
    w4.emit(json!({"type": "agent_start"})).await;
    let c5 = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    let (sid5, _) = h.send(&c5, "job five", "default").await;
    h.until("the fifth waits for the place", |h| {
        h.status(&c5) == "starting" && !asked(h, &c5)
    })
    .await;
    let c6 = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    let (sid6, _) = h.send(&c6, "job six", "default").await;
    let ahead_of = |h: &H, id: &str| {
        h.col(&format!(
            "SELECT COALESCE(local_ahead, 'NULL') FROM chat_activity WHERE chat_id = '{id}'"
        ))
    };
    h.until("the sixth waits behind the fifth", |h| {
        ahead_of(h, &c5) == ["1"] && ahead_of(h, &c6) == ["2"] && !asked(h, &c6)
    })
    .await;
    w4.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-c4"}))
        .await;
    h.until("the oldest waiter takes the place", |h| asked(h, &c5))
        .await;
    let mut w5 = h.worker().await;
    w5.ready().await;
    let p5 = w5.expect("prompt").await;
    assert_eq!(p5["submissionId"], sid5.as_str(), "in the order they sent");
    ack(&w5, &p5).await;
    w5.emit(json!({"type": "agent_start"})).await;
    h.until("the sixth keeps waiting while the fifth works", |h| {
        ahead_of(h, &c6) == ["1"] && !asked(h, &c6)
    })
    .await;
    w5.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-c5"}))
        .await;
    h.until("and the sixth goes when it ends", |h| asked(h, &c6))
        .await;
    let mut w6 = h.worker().await;
    w6.ready().await;
    let p6 = w6.expect("prompt").await;
    assert_eq!(p6["submissionId"], sid6.as_str());
}
