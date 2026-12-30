//! Changing the model or the effort, on Claude and on a local server.

use super::*;

/// A turn Claude refused because its model has gone moves the chat to the family's newest model
/// and sends the message again: once per message, only when nothing else came of the turn, and
/// never for a model of no known family. The chat never looks finished in between. A change to
/// such a model, refused by a running worker, moves the chat too.
#[tokio::test(start_paused = true)]
async fn a_refused_model_moves_the_chat_to_the_newest_and_sends_the_message_once_more() {
    async fn refuse(w: &FakeWorker, message: &str, model: &str) {
        let error = format!("There's an issue with the selected model ({model}). It may not exist or you may not have access to it. Run --model to pick a different model.");
        w.emit(json!({"type": "message_start", "message": {"id": message, "role": "assistant", "content": []}}))
            .await;
        w.emit(json!({"type": "message_end", "message": {"id": message, "role": "assistant", "content": [{"type": "text", "text": error}], "status": "error", "errorMessage": error}}))
            .await;
        w.emit(json!({"type": "agent_settled", "outcome": "error", "error": error}))
            .await;
    }
    const OLD: &str = "claude-opus-5-5";
    const LINE: &str = "context:Opus 5.5 is not available, so this chat now uses the newest Opus.";
    // (the chat's model, a tool ran before the refusal, the resend is refused too, sent again)
    for (model, acted, twice, again) in [
        (OLD, false, false, true),
        (OLD, false, true, true),
        (OLD, true, false, false),
        ("claude-nova-1", false, false, false),
    ] {
        let case = format!("{model}, acted {acted}, twice {twice}");
        let mut h = harness();
        let chat = h.create().await;
        h.call("chat_set_model", json!({"chatId": chat, "model": model}))
            .await
            .unwrap();
        let (sid, _) = h.send(&chat, "start", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        assert!(
            p.get("again").is_none(),
            "{case}: a first send is not marked"
        );
        ack(&w, &p).await;
        w.emit(json!({"type": "agent_start"})).await;
        w.emit(json!({"type": "submission_delivered", "submissionId": sid}))
            .await;
        echo(&w, &sid).await;
        h.until("running", |h| h.status(&chat) == "running").await;
        if acted {
            w.emit(json!({"type": "tool_execution_start", "toolCallId": "t1", "toolName": "Bash", "args": {"command": "ls"}}))
                .await;
            w.emit(json!({"type": "tool_execution_end", "toolCallId": "t1", "toolName": "Bash", "result": {"text": "x"}, "isError": false}))
                .await;
        }
        let model_of = |h: &H| h.col(&format!("SELECT model FROM chats WHERE id = '{chat}'"));
        let error_of = |h: &H| h.col(&format!("SELECT error FROM chats WHERE id = '{chat}'"));
        refuse(&w, "e1", model).await;
        if !again {
            h.until("the turn failed", |h| h.status(&chat) == "interrupted")
                .await;
            assert!(error_of(&h)[0].starts_with("There's an issue"), "{case}");
            assert_eq!(model_of(&h), [model], "{case}: the chat keeps its model");
            let more = w.no_command_for(Duration::from_millis(150)).await;
            assert!(more.is_none(), "{case}: nothing is sent, got {more:?}");
            continue;
        }
        // The worker hears of the model before the message, on the same process.
        let to = w.next().await;
        assert_eq!(
            (&to["type"], &to["model"]),
            (&json!("set_model"), &json!("opus"))
        );
        w.respond(&to, json!({"model": "opus", "applies": "next_step"}))
            .await;
        let p = w.next().await;
        assert_eq!(p["type"], "prompt", "{case}");
        assert_eq!(p["submissionId"], sid.as_str(), "{case}: the same message");
        assert_eq!(p["again"], true, "{case}: marked, or Claude would skip it");
        assert!(
            p.get("streamingBehavior").is_none(),
            "{case}: it opens a turn"
        );
        assert_eq!(h.status(&chat), "starting", "{case}");
        assert_eq!(model_of(&h), ["opus"], "{case}");
        ack(&w, &p).await;
        w.emit(json!({"type": "agent_start"})).await;
        h.until("running again", |h| h.status(&chat) == "running")
            .await;
        if twice {
            refuse(&w, "e2", "claude-opus-5-6").await;
            h.until("the second refusal stands", |h| {
                h.status(&chat) == "interrupted"
            })
            .await;
            let error = error_of(&h);
            assert!(error[0].contains("claude-opus-5-6"), "{case}: {error:?}");
            let more = w.no_command_for(Duration::from_millis(150)).await;
            assert!(more.is_none(), "{case}: one more try only, got {more:?}");
        } else {
            w.emit(json!({"type": "message_start", "message": {"id": "m1", "role": "assistant", "content": []}}))
                .await;
            w.emit(json!({"type": "message_end", "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "hi"}], "status": "complete"}}))
                .await;
            w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
                .await;
            h.until("idle", |h| h.status(&chat) == "idle").await;
            assert_eq!(h.state(&sid), "complete");
            assert_eq!(error_of(&h), ["NULL"]);
        }
        let texts = texts(&h, &chat);
        let one = |t: &str| texts.iter().filter(|x| x.as_str() == t).count();
        assert_eq!(one("user:start"), 1, "{case}: {texts:?}");
        let line = format!("{LINE} The message was sent again.");
        assert_eq!(one(&line), 1, "{case}: {texts:?}");
        assert!(
            texts.iter().position(|t| t == "user:start") < texts.iter().position(|t| *t == line),
            "{case}: the message keeps its place: {texts:?}"
        );
    }

    // A second message sent before the refusal goes again too, after the first. One Claude has read
    // goes to the same worker. One it has not (acknowledged or not) would open its next turn on
    // the old model, so both go to a new worker, unless a background job would end with the old.
    for (read, acked, job) in [
        (true, true, false),
        (false, true, false),
        (false, false, false),
        (false, true, true),
    ] {
        let case = format!("read {read}, acked {acked}, job {job}");
        let mut h = harness();
        let chat = h.create().await;
        h.call("chat_set_model", json!({"chatId": chat, "model": OLD}))
            .await
            .unwrap();
        let (first, _) = h.send(&chat, "start", "default").await;
        let mut old = h.worker().await;
        old.ready().await;
        let p = old.expect("prompt").await;
        ack(&old, &p).await;
        old.emit(json!({"type": "agent_start"})).await;
        old.emit(json!({"type": "submission_delivered", "submissionId": first}))
            .await;
        h.until("running", |h| h.status(&chat) == "running").await;
        if job {
            old.emit(json!({"type": "background_tasks", "tasks": [{"id": "b1", "title": "npm run dev", "command": "npm run dev", "kind": "shell", "startedAt": 1}]}))
                .await;
        }
        let (second, _) = h.send(&chat, "and this", "default").await;
        let p = old.expect("prompt").await;
        assert_eq!(p["streamingBehavior"], "steer", "{case}");
        if acked {
            ack(&old, &p).await;
        }
        if read {
            old.emit(json!({"type": "submission_delivered", "submissionId": second}))
                .await;
        }
        refuse(&old, "e1", OLD).await;
        let mut fresh = None;
        if !read && !job {
            assert_eq!(old.next().await["type"], "shutdown", "{case}");
            // The old worker's next turn, refused as well, no longer counts.
            old.try_emit(json!({"type": "agent_settled", "outcome": "error", "error": "late"}))
                .await;
            let mut w = h.worker().await;
            assert_eq!(w.req.model.as_deref(), Some("opus"), "{case}");
            w.ready().await;
            fresh = Some(w);
        } else {
            let to = old.next().await;
            assert_eq!(to["model"], "opus", "{case}");
            old.respond(&to, json!({"model": "opus", "applies": "next_step"}))
                .await;
        }
        let w = fresh.as_mut().unwrap_or(&mut old);
        let sent: &[&String] = if job { &[&first] } else { &[&first, &second] };
        for (i, sid) in sent.iter().enumerate() {
            let p = w.expect("prompt").await;
            assert_eq!(p["submissionId"], sid.as_str(), "{case}: in order");
            assert_eq!(p["again"], true, "{case}");
            assert_eq!(p.get("streamingBehavior").is_some(), i > 0, "{case}");
            ack(w, &p).await;
        }
        let more = w.no_command_for(Duration::from_millis(150)).await;
        assert!(more.is_none(), "{case}: each once, got {more:?}");
        if job {
            // The second message was already on its way: it opened a turn on the old model and was
            // refused in it. It goes again too, once, behind the first.
            w.emit(json!({"type": "submission_delivered", "submissionId": second}))
                .await;
            refuse(w, "e2", OLD).await;
            let p = w.expect("prompt").await;
            assert_eq!(p["submissionId"], second.as_str(), "{case}");
            assert_eq!(p["streamingBehavior"], "steer", "{case}");
            ack(w, &p).await;
            assert_eq!(h.status(&chat), "starting", "{case}: never looks finished");
        }
        w.emit(json!({"type": "agent_start"})).await;
        for sid in [&first, &second] {
            w.emit(json!({"type": "submission_delivered", "submissionId": sid}))
                .await;
        }
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        h.until("idle", |h| h.status(&chat) == "idle").await;
        assert_eq!(
            (h.state(&first), h.state(&second)),
            ("complete".into(), "complete".into()),
            "{case}"
        );
        assert_eq!(
            h.col(&format!("SELECT error FROM chats WHERE id = '{chat}'")),
            ["NULL"],
            "{case}"
        );
    }

    // Picked while a Stop settled: the worker finds out only with the next message.
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    h.call("chat_set_model", json!({"chatId": chat, "model": OLD}))
        .await
        .unwrap();
    let c = w.expect("set_model").await;
    w.respond(&c, json!({"model": OLD, "applies": "next_step"}))
        .await;
    for (error, moved) in [
        ("Request timed out".to_owned(), false),
        (format!("Model '{OLD}' not found"), true),
    ] {
        let text = format!("Could not switch to model {OLD}: {error}");
        w.emit(json!({"type": "notice", "text": text, "modelError": error}))
            .await;
        let line = if moved {
            LINE.to_owned()
        } else {
            format!("context:{text}")
        };
        h.until("the chat says so", |h| texts(h, &chat).contains(&line))
            .await;
        assert!(!texts(&h, &chat).iter().any(|t| t.contains("not found")));
    }
    assert_eq!(w.expect("set_model").await["model"], "opus");

    // Picked in a running chat: the worker's Claude Code says no and stays on the model before.
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    h.call("chat_set_model", json!({"chatId": chat, "model": OLD}))
        .await
        .unwrap();
    let c = w.expect("set_model").await;
    w.emit(json!({"type": "response", "id": c["id"], "command": "set_model", "success": false, "error": format!("Model '{OLD}' not found")}))
        .await;
    assert_eq!(w.expect("set_model").await["model"], "opus");
    assert_eq!(h.status(&chat), "running", "the turn goes on");
    assert!(texts(&h, &chat).iter().any(|t| t == LINE));
}

/// A model change not acknowledged within the limit fails the run.
#[tokio::test(start_paused = true)]
async fn an_unacknowledged_model_change_fails_the_run() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    let rec = h
        .call("chat_set_model", json!({"chatId": chat, "model": "opus"}))
        .await
        .unwrap();
    assert_eq!(rec["model"], "opus");
    let sm = w.expect("set_model").await;
    assert_eq!(sm["model"], "opus");
    h.until("failed", |h| h.status(&chat) == "interrupted")
        .await;
    let err = h.col(&format!("SELECT error FROM chats WHERE id = '{chat}'"));
    assert_eq!(err, [crate::actor::MODEL_ACK_ERROR]);
    let ctx =
        h.col("SELECT json_extract(details, '$.contextKind') FROM messages WHERE role = 'context'");
    assert_eq!(ctx, ["modelChange"]);
}

/// The last effort picked for a model is kept for the chat's owner and offered back by the
/// picker. A chat on Claude Code's default keeps it under the model the default stands for,
/// since that is the model the picker shows the chat as.
#[tokio::test(start_paused = true)]
async fn the_last_effort_picked_for_a_model_is_offered_back_to_its_owner() {
    let h = harness();
    let made = h
        .call("chat_create", json!({"cwd": h.work.to_string_lossy()}))
        .await
        .unwrap();
    let (chat, owner) = (
        made["id"].as_str().unwrap().to_owned(),
        made["profileId"].as_str().unwrap().to_owned(),
    );
    let last = |profile: &str| {
        let profile = profile.to_owned();
        let h = &h;
        async move {
            h.call(
                "model_catalogue",
                json!({"harness": "claude", "profileId": profile}),
            )
            .await
            .unwrap()["lastEfforts"]
                .clone()
        }
    };
    for args in [
        json!({"chatId": chat, "model": "opus", "effort": "medium"}),
        json!({"chatId": chat, "effort": "max"}),
        json!({"chatId": chat, "model": "haiku"}),
    ] {
        h.call("chat_set_model", args).await.unwrap();
    }
    assert_eq!(
        last(&owner).await,
        json!({"opus": "max"}),
        "a later pick for the same model replaces it, and a model switch alone picks nothing"
    );
    assert_eq!(
        last("someone-else").await,
        json!({}),
        "efforts are kept per person"
    );

    let models = crate::catalogue::from_get_state(&json!({"models": [
        {"id": "default", "name": "Default", "description": "Use the default model (currently Sonnet 5.5)"},
    ]}))
    .unwrap();
    crate::catalogue::store(&h.rt.sh.cfg.profile_dir, models).unwrap();
    let on_default = h
        .call("chat_create", json!({"cwd": h.work.to_string_lossy()}))
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    h.call(
        "chat_set_model",
        json!({"chatId": on_default, "effort": "low"}),
    )
    .await
    .unwrap();
    assert_eq!(
        last(&owner).await,
        json!({"opus": "max", "sonnet": "low"}),
        "a chat on the default keeps its pick under the model it stands for"
    );
}

/// The composer's fast-mode bolt: the chat holds its own pick, and `null` drops it so the chat
/// follows the new-chat default again.
#[tokio::test(start_paused = true)]
async fn fast_mode_is_the_chats_own_pick_with_a_null_fallback() {
    let h = harness();
    let chat = h.create().await;
    let fast = || h.col(&format!("SELECT fast_mode FROM chats WHERE id = '{chat}'"));
    // A new chat holds no pick: the record says null and the column is NULL.
    let g = h.call("chat_get", json!({"chatId": chat})).await.unwrap();
    assert!(
        g["chat"]["fastMode"].is_null(),
        "a new chat follows the default"
    );
    assert_eq!(fast(), ["NULL"]);
    // On and off set the column and answer with the new record.
    let r = h
        .call("chat_set_fast_mode", json!({"chatId": chat, "on": true}))
        .await
        .unwrap();
    assert_eq!(r["fastMode"], json!(true));
    assert_eq!(fast(), ["1"]);
    // The chat's record carries it to every window, with no re-read of the transcript.
    assert_eq!(
        h.events("chat").last().unwrap()["chat"]["fastMode"],
        json!(true)
    );
    assert!(h.events("refresh").is_empty());
    let r = h
        .call("chat_set_fast_mode", json!({"chatId": chat, "on": false}))
        .await
        .unwrap();
    assert_eq!(r["fastMode"], json!(false));
    assert_eq!(fast(), ["0"]);
    // A null pick drops it; a missing `on` is the same null.
    let r = h
        .call("chat_set_fast_mode", json!({"chatId": chat, "on": null}))
        .await
        .unwrap();
    assert!(r["fastMode"].is_null());
    h.call("chat_set_fast_mode", json!({"chatId": chat, "on": true}))
        .await
        .unwrap();
    let r = h
        .call("chat_set_fast_mode", json!({"chatId": chat}))
        .await
        .unwrap();
    assert!(r["fastMode"].is_null(), "no `on` in the args means no pick");
    assert_eq!(fast(), ["NULL"]);
    // Setting what the chat already has answers the same state without touching the row.
    h.call("chat_set_fast_mode", json!({"chatId": chat, "on": true}))
        .await
        .unwrap();
    let stamp = || {
        h.col(&format!("SELECT updated_at FROM chats WHERE id = '{chat}'"))
            .pop()
            .unwrap()
    };
    let before = stamp();
    let r = h
        .call("chat_set_fast_mode", json!({"chatId": chat, "on": true}))
        .await
        .unwrap();
    assert_eq!(r["fastMode"], json!(true));
    assert_eq!(stamp(), before, "a no-op leaves the row alone");
    // A real change moves the pick but not the row's age: the bolt changes a setting, not the
    // chat's activity, and an updated_at bump would slide it up an Activity-sorted list.
    let r = h
        .call("chat_set_fast_mode", json!({"chatId": chat, "on": false}))
        .await
        .unwrap();
    assert_eq!(r["fastMode"], json!(false));
    assert_eq!(stamp(), before, "the bolt never bumps updated_at");
    // An unknown chat is not_found; a call without a chat id is refused.
    let e = h
        .call("chat_set_fast_mode", json!({"chatId": "nope", "on": true}))
        .await
        .unwrap_err();
    assert_eq!(e.code, "not_found");
    assert!(h
        .call("chat_set_fast_mode", json!({"on": true}))
        .await
        .is_err());
    // The launch resolves the two: the chat's own pick wins, null follows the default.
    assert!(effective_fast_mode(None, true), "no pick: the default on");
    assert!(
        !effective_fast_mode(None, false),
        "no pick: the default off"
    );
    assert!(
        !effective_fast_mode(Some(false), true),
        "the chat's off beats a default on"
    );
    assert!(
        effective_fast_mode(Some(true), false),
        "the chat's on beats a default off"
    );
}

/// A provider change while the turn is open but nothing is in flight — the wait in a local
/// model server's queue is a wait, not work — stops the turn at once and opens it again on
/// the new model, instead of letting the queued request be answered on the old one. The same
/// in the other direction. A running turn takes the change at its next step instead (below).
#[tokio::test(start_paused = true)]
async fn a_model_change_while_only_a_queue_wait_runs_restarts_the_turn_now() {
    let mut h = harness();
    let local = Arc::new(FakeLocal {
        turns: Mutex::new(Vec::new()),
        outcome: Mutex::new(Ok("qwen3:8b-helm-64k".into())),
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

    // Local chat to Claude: the turn is open, no tool and no output — a queue wait.
    let lc = h.create().await;
    h.call(
        "chat_set_model",
        json!({"chatId": &lc, "model": "local/ollama/qwen3:8b"}),
    )
    .await
    .unwrap();
    let (sid, _) = h.send(&lc, "carry the plan", "default").await;
    let mut lw = h.worker().await;
    assert!(
        lw.req.local.is_some(),
        "the first worker is on the local server"
    );
    lw.ready().await;
    let p = lw.expect("prompt").await;
    ack(&lw, &p).await;
    lw.emit(json!({"type": "agent_start"})).await;
    h.until("running", |h| h.status(&lc) == "running").await;
    h.call("chat_set_model", json!({"chatId": &lc, "model": "opus"}))
        .await
        .unwrap();
    let abort = lw.expect("abort").await;
    lw.respond(
        &abort,
        json!({"state": "stopping", "cancelledSubmissionIds": []}),
    )
    .await;
    lw.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
        .await;
    lw.expect("shutdown").await;
    let mut cw2 = h.worker().await;
    assert!(
        cw2.req.local.is_none(),
        "the restarted turn's worker runs the chat's new model"
    );
    cw2.ready().await;
    let p = cw2.expect("prompt").await;
    assert_eq!(
        p["submissionId"],
        sid.as_str(),
        "the turn's opening message is sent again, not a fresh one"
    );
    assert_eq!(
        p["again"], true,
        "marked, since Claude Code skips a message id it has read"
    );
    assert!(
        p.get("streamingBehavior").is_none(),
        "it opens the restarted turn"
    );
    assert!(
        texts(&h, &lc)
            .iter()
            .any(|t| t.contains("The model was changed")),
        "the transcript says the turn restarts on the new model"
    );
    // Claude chat to local, same shape: the open turn stops and reopens on the local server.
    let cc = h.create().await;
    let (sid2, _) = h.send(&cc, "run it", "default").await;
    let mut cw = h.worker().await;
    cw.ready().await;
    let p = cw.expect("prompt").await;
    ack(&cw, &p).await;
    cw.emit(json!({"type": "agent_start"})).await;
    h.until("running", |h| h.status(&cc) == "running").await;
    h.call(
        "chat_set_model",
        json!({"chatId": &cc, "model": "local/ollama/qwen3:8b"}),
    )
    .await
    .unwrap();
    let abort = cw.expect("abort").await;
    cw.respond(
        &abort,
        json!({"state": "stopping", "cancelledSubmissionIds": []}),
    )
    .await;
    cw.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
        .await;
    cw.expect("shutdown").await;
    let mut lw2 = h.worker().await;
    assert_eq!(
        lw2.req.local.as_ref().map(|l| l.model.as_str()),
        Some("qwen3:8b-helm-64k"),
        "the reopened turn's worker is launched for the local model it was made ready for"
    );
    lw2.ready().await;
    let p = lw2.expect("prompt").await;
    assert_eq!(
        p["submissionId"],
        sid2.as_str(),
        "and its message goes out again"
    );
}

/// A change made while a turn works takes effect at its next step, not at its end. On the same
/// provider the worker is told at once (Claude Code applies it to its next request). Across
/// providers the turn waits only for what is in progress — a running tool call — and is then
/// stopped and carried on by a worker on the new model, resuming the same session, with one note
/// from Helm that the transcript shows as a notice rather than as the user's words; a message
/// sent meanwhile never reaches the old worker and follows the note. A turn that has acted with
/// nothing in flight is carried on at once, never opened again. A local chat's new effort carries
/// the turn over on the same worker, since a turn keeps the thinking budget it started with.
#[tokio::test(start_paused = true)]
async fn a_model_or_effort_change_mid_turn_takes_effect_at_the_next_step() {
    let mut h = harness();
    // Chats of the earlier cases are left in mid-turn: they hold nobody up.
    h.db.write(|tx| helm_core::prefs::set_generic(tx, "localChatCap", &json!(0)))
        .unwrap();
    let local = Arc::new(FakeLocal {
        turns: Mutex::new(Vec::new()),
        outcome: Mutex::new(Ok("qwen3:8b-helm-64k".into())),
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
    let tool_start = |id: &str| json!({"type": "tool_execution_start", "toolCallId": id, "toolName": "Bash", "args": {"command": "cargo build"}, "stoppable": true});
    let tool_end = |id: &str| json!({"type": "tool_execution_end", "toolCallId": id, "toolName": "Bash", "result": {"text": "done"}, "isError": false});
    let tool_held = |h: &H, chat: &str, id: &str| {
        !h.col(&format!(
            "SELECT id FROM messages WHERE chat_id = '{chat}' AND tool_call_id = '{id}'"
        ))
        .is_empty()
    };

    // Same provider, a call running: the worker hears of the new model and effort at once, and
    // nothing is stopped.
    let (sc, _, mut sw) = running_turn(&mut h).await;
    sw.emit(tool_start("ts1")).await;
    h.until("the actor has ts1 in hand", |h| tool_held(h, &sc, "ts1"))
        .await;
    h.call(
        "chat_set_model",
        json!({"chatId": &sc, "model": "opus", "effort": "low"}),
    )
    .await
    .unwrap();
    let sm = sw.expect("set_model").await;
    assert_eq!(sm["model"], "opus");
    sw.respond(&sm, json!({"model": "opus", "applies": "next_step"}))
        .await;
    let se = sw.expect("set_thinking_level").await;
    assert_eq!(se["level"], "low");
    sw.respond(&se, json!({"effort": "low", "applies": "next_step"}))
        .await;
    assert!(
        sw.no_command_for(Duration::from_millis(200))
            .await
            .is_none(),
        "the turn is not stopped for it"
    );

    // Across providers, a call running: left alone until it returns; a message sent meanwhile is
    // held. At the call's end the turn stops and a worker on the new model carries it on.
    let cc = h.create().await;
    let (opener, _) = h.send(&cc, "build it", "default").await;
    let mut cw = h.worker().await;
    cw.ready().await;
    let p = cw.expect("prompt").await;
    ack(&cw, &p).await;
    cw.emit(json!({"type": "agent_start"})).await;
    cw.emit(tool_start("tc1")).await;
    h.until("the actor has tc1 in hand", |h| tool_held(h, &cc, "tc1"))
        .await;
    h.call(
        "chat_set_model",
        json!({"chatId": &cc, "model": "local/ollama/qwen3:8b"}),
    )
    .await
    .unwrap();
    let (steer, _) = h.send(&cc, "and run the tests", "default").await;
    assert!(
        cw.no_command_for(Duration::from_millis(200))
            .await
            .is_none(),
        "the running call is left alone, and the message does not go into the old turn"
    );
    cw.emit(tool_end("tc1")).await;
    let abort = cw.expect("abort").await;
    cw.respond(
        &abort,
        json!({"state": "stopping", "cancelledSubmissionIds": []}),
    )
    .await;
    cw.emit(json!({"type": "agent_settled", "outcome": "stopped", "sessionId": "native-step"}))
        .await;
    cw.expect("shutdown").await;
    let mut lw = h.worker().await;
    assert_eq!(
        (
            lw.req.local.as_ref().map(|l| l.model.as_str()),
            lw.req.resume_session_id.as_deref()
        ),
        (Some("qwen3:8b-helm-64k"), Some("native-step")),
        "the new model's worker resumes the same session"
    );
    lw.ready().await;
    let note = lw.expect("prompt").await;
    assert!(
        note["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("[Model changed]")),
        "{note}"
    );
    assert_ne!(
        note["submissionId"],
        opener.as_str(),
        "carried on, not opened again"
    );
    ack(&lw, &note).await;
    let held = lw.expect("prompt").await;
    assert_eq!(
        held["submissionId"],
        steer.as_str(),
        "the held message follows the note"
    );
    assert!(
        texts(&h, &cc)
            .iter()
            .any(|t| t.contains("The model was changed to qwen3:8b")),
        "the transcript says where the turn went"
    );
    assert_eq!(
        h.col(&format!(
            "SELECT json_extract(details, '$.origin') FROM messages
             WHERE chat_id = '{cc}' AND role = 'user' AND text LIKE '[Model changed]%'"
        )),
        ["app"],
        "the note is Helm's, not the user's"
    );

    // The same switch, but the chat is archived (or stopped) after the switch's abort went out
    // and before the turn settled: the turn ends there. No note carries it on, no model is made
    // ready and no worker starts for it.
    for action in ["chat_archive", "chat_stop"] {
        let xc = h.create().await;
        h.send(&xc, "build it", "default").await;
        let mut xw = h.worker().await;
        xw.ready().await;
        let p = xw.expect("prompt").await;
        ack(&xw, &p).await;
        xw.emit(json!({"type": "agent_start"})).await;
        xw.emit(tool_start("tx1")).await;
        h.until("the actor has tx1 in hand", |h| tool_held(h, &xc, "tx1"))
            .await;
        h.call(
            "chat_set_model",
            json!({"chatId": &xc, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap();
        xw.emit(tool_end("tx1")).await;
        let abort = xw.expect("abort").await;
        let api = h.api.clone();
        let c2 = xc.clone();
        let joined =
            tokio::spawn(async move { api.call(&main(), action, json!({"chatId": c2})).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        xw.respond(
            &abort,
            json!({"state": "stopping", "cancelledSubmissionIds": []}),
        )
        .await;
        xw.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
            .await;
        let _ = tokio::time::timeout(Duration::from_secs(5), joined).await;
        while let Some(c) = xw.no_command_for(Duration::from_millis(500)).await {
            assert_ne!(c["type"], "prompt", "{action}: nothing carries the turn on");
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(500), h.workers.recv())
                .await
                .is_err(),
            "{action}: no worker starts for the carry-on"
        );
        assert!(
            !local.turns.lock().unwrap().iter().any(|t| t.chat_id == xc),
            "{action}: the local model is not made ready for it"
        );
    }

    // A turn that has replied and run a tool, nothing in flight now: carried on at once.
    let bc = h.create().await;
    let (opener, _) = h.send(&bc, "ship it", "default").await;
    let mut bw = h.worker().await;
    bw.ready().await;
    let p = bw.expect("prompt").await;
    ack(&bw, &p).await;
    bw.emit(json!({"type": "agent_start"})).await;
    reply(&h, &bw, "mb1", "Pushing now.").await;
    bw.emit(tool_start("tb1")).await;
    bw.emit(tool_end("tb1")).await;
    h.until("the tool call finished", |h| {
        h.col(&format!(
            "SELECT status FROM messages WHERE chat_id = '{bc}' AND tool_call_id = 'tb1'"
        )) == ["complete"]
    })
    .await;
    h.call(
        "chat_set_model",
        json!({"chatId": &bc, "model": "local/ollama/qwen3:8b"}),
    )
    .await
    .unwrap();
    let abort = bw.expect("abort").await;
    bw.respond(
        &abort,
        json!({"state": "stopping", "cancelledSubmissionIds": []}),
    )
    .await;
    bw.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
        .await;
    bw.expect("shutdown").await;
    let mut bl = h.worker().await;
    bl.ready().await;
    let note = bl.expect("prompt").await;
    assert_ne!(
        note["submissionId"],
        opener.as_str(),
        "its opening message is not sent a second time"
    );

    // A local chat's new effort, a call running: told to the worker at once, and at the call's
    // end the turn is carried over into a new one on the same worker.
    let ec = h.create().await;
    h.call(
        "chat_set_model",
        json!({"chatId": &ec, "model": "local/ollama/qwen3:8b"}),
    )
    .await
    .unwrap();
    h.send(&ec, "think it through", "default").await;
    let mut ew = h.worker().await;
    ew.ready().await;
    let p = ew.expect("prompt").await;
    ack(&ew, &p).await;
    ew.emit(json!({"type": "agent_start"})).await;
    ew.emit(tool_start("te1")).await;
    h.until("the actor has te1 in hand", |h| tool_held(h, &ec, "te1"))
        .await;
    h.call("chat_set_model", json!({"chatId": &ec, "effort": "max"}))
        .await
        .unwrap();
    let st = ew.expect("set_thinking_level").await;
    ew.respond(&st, json!({"effort": "max", "applies": "next_turn"}))
        .await;
    assert!(
        ew.no_command_for(Duration::from_millis(200))
            .await
            .is_none(),
        "the running call is left alone"
    );
    ew.emit(tool_end("te1")).await;
    let abort = ew.expect("abort").await;
    ew.respond(
        &abort,
        json!({"state": "stopping", "cancelledSubmissionIds": []}),
    )
    .await;
    ew.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
        .await;
    let note = ew.expect("prompt").await;
    assert!(
        note["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("[Effort changed]")),
        "the same worker carries the turn on: {note}"
    );

    // A local chat's new effort while the turn has done nothing yet (it waits at its server):
    // the turn is not stopped and sent to the back of the queue; the effort lands next turn.
    let qc = h.create().await;
    h.call(
        "chat_set_model",
        json!({"chatId": &qc, "model": "local/ollama/qwen3:8b"}),
    )
    .await
    .unwrap();
    h.send(&qc, "wait your turn", "default").await;
    let mut qw = h.worker().await;
    qw.ready().await;
    let p = qw.expect("prompt").await;
    ack(&qw, &p).await;
    qw.emit(json!({"type": "agent_start"})).await;
    h.until("running", |h| h.status(&qc) == "running").await;
    h.call("chat_set_model", json!({"chatId": &qc, "effort": "max"}))
        .await
        .unwrap();
    let st = qw.expect("set_thinking_level").await;
    qw.respond(&st, json!({"effort": "max", "applies": "next_turn"}))
        .await;
    assert!(
        qw.no_command_for(Duration::from_millis(300))
            .await
            .is_none(),
        "a turn waiting at its server is not stopped for an effort change"
    );
    assert!(
        texts(&h, &qc)
            .iter()
            .any(|t| t.contains("it counts from your next message")),
        "the transcript says when it lands"
    );

    // Local model A, a call running, switched to Claude and back to A before the call ends:
    // nothing is left to switch, so the turn is not stopped and no new worker starts.
    let ac = h.create().await;
    h.call(
        "chat_set_model",
        json!({"chatId": &ac, "model": "local/ollama/qwen3:8b"}),
    )
    .await
    .unwrap();
    h.send(&ac, "build it", "default").await;
    let mut aw = h.worker().await;
    aw.ready().await;
    let p = aw.expect("prompt").await;
    ack(&aw, &p).await;
    aw.emit(json!({"type": "agent_start"})).await;
    aw.emit(tool_start("ta1")).await;
    h.until("the actor has ta1 in hand", |h| tool_held(h, &ac, "ta1"))
        .await;
    for model in ["opus", "local/ollama/qwen3:8b"] {
        h.call("chat_set_model", json!({"chatId": &ac, "model": model}))
            .await
            .unwrap();
    }
    aw.emit(tool_end("ta1")).await;
    while let Some(c) = aw.no_command_for(Duration::from_millis(500)).await {
        assert!(
            !matches!(c["type"].as_str(), Some("abort" | "shutdown")),
            "back on the worker's own model: the turn goes on ({c})"
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(300), h.workers.recv())
            .await
            .is_err(),
        "no worker starts for the same model"
    );
}

/// An effort-only change on a local chat is retold to the live worker (which maps the effort
/// to the local model's thinking budget) instead of respawning it: no shutdown goes out and
/// no second worker starts. A model change still relaunches.
#[tokio::test(start_paused = true)]
async fn an_effort_change_on_a_local_chat_reaches_the_live_worker() {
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
    let rec = h
        .call("chat_set_model", json!({"chatId": &chat, "effort": "low"}))
        .await
        .unwrap();
    assert_eq!(rec["effort"], "low");
    let st = w.expect("set_thinking_level").await;
    assert_eq!(st["level"], "low", "the effort goes to the live worker");
    w.respond(&st, json!({})).await;
    assert!(
        w.no_command_for(Duration::from_millis(150)).await.is_none(),
        "no shutdown: the worker is kept, not respawned"
    );
    assert!(
        h.workers.try_recv().is_err(),
        "an effort-only change does not start a second worker"
    );
    assert_eq!(h.status(&chat), "idle");
    // A model change on the same local chat still relaunches: the model is part of the launch.
    h.call(
        "chat_set_model",
        json!({"chatId": &chat, "model": "local/ollama/llama3:8b"}),
    )
    .await
    .unwrap();
    w.expect("shutdown").await;
}

/// A chat that has started can change its model in either direction between a local model server
/// and Claude: the next worker resumes the chat's own Claude Code session, so the conversation
/// carries across the switch, and the transcript's notice row carries the changer's reason.
#[tokio::test(start_paused = true)]
async fn a_started_chat_moves_between_local_and_claude_in_both_directions() {
    let mut h = harness();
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
        queue: Mutex::new(None),
    });
    h.rt.set_local_models(local.clone());
    let chat = h.create().await;
    h.call("chat_set_model", json!({"chatId": &chat, "model": "opus"}))
        .await
        .unwrap();
    // The session's running totals after its k-th turn: each turn adds the same amount.
    let totals = |k: i64| {
        json!({"inputTokens": 20 * k, "outputTokens": 40 * k, "cacheReadTokens": 500 * k,
               "cacheWriteTokens": 60 * k, "costUsd": 0.5 * k as f64})
    };
    let mut cw = settled_turn(
        &mut h,
        &chat,
        "first on Claude",
        "m-1",
        "working on it",
        totals(1),
        "native-0",
    )
    .await;
    // (move to, the notice row it must write, the worker launches on the local server, the
    //  session the next worker resumes, and the session that turn settles as)
    for (k, (model, notice, on_local, resumes, session)) in [
        (
            "local/strata/alpha",
            "Model changed to alpha (local) — other provider",
            true,
            "native-0",
            "native-1",
        ),
        (
            "opus[1m]",
            "Model changed to opus[1m] — other provider",
            false,
            "native-1",
            "native-2",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let moved = h
            .call(
                "chat_set_model",
                json!({"chatId": &chat, "model": model, "reason": "other provider"}),
            )
            .await
            .unwrap();
        assert_eq!(moved["model"], model, "the chat moved to {model}");
        // The chat is idle, so the change takes its worker down now; the next send starts a new one.
        cw.expect("shutdown").await;
        cw.exit().await;
        cw = settled_turn(
            &mut h,
            &chat,
            &format!("a turn on {model}"),
            &format!("m-{session}"),
            "carried on from the other provider",
            totals(k as i64 + 2),
            session,
        )
        .await;
        assert_eq!(
            cw.req.local.is_some(),
            on_local,
            "{model}: the worker launches against the local server, not on Claude"
        );
        assert_eq!(
            cw.req.resume_session_id.as_deref(),
            Some(resumes),
            "{model}: the next worker resumes the conversation carried from the other provider"
        );
        let notes = h.col(&format!(
            "SELECT text FROM messages WHERE chat_id = '{chat}' AND role = 'context' ORDER BY id"
        ));
        assert!(
            notes.iter().any(|t| t == notice),
            "{model}: the transcript notice row is missing; rows are {notes:?}"
        );
    }
    // Each turn records only its own share of the running totals, whichever side it ran on; the
    // local turn costs nothing, and the Claude turn after it is not charged for the local one.
    assert_eq!(
        h.col("SELECT input_tokens || '/' || cache_read_tokens || '/' || cost_usd FROM chat_turn_usage ORDER BY timestamp, rowid"),
        ["20/500/0.5", "20/500/0.0", "20/500/0.5"]
    );
    cw.exit().await;
}

/// A running automatic chat is re-picked when its next message arrives: the chat moves quietly
/// onto the model the source's pick names (the entry's effort rides when it gives one, and the
/// chat keeps its own when the entry does not), and while a picture is in progress the move waits
/// and says what it waits on. A chat that already holds the picked model, and a source with no
/// list, leave the chat alone.
#[tokio::test(start_paused = true)]
async fn an_automatic_chat_is_re_picked_per_message_and_waits_out_a_picture() {
    let mut h = harness();
    use crate::submit::{insert_submission, NewSubmission};
    use crate::types::{SubmissionMode, SubmissionOrigin, SubmissionState};
    let local = Arc::new(FakeLocal {
        turns: Mutex::new(Vec::new()),
        outcome: Mutex::new(Ok("alpha-model".into())),
        gate: Mutex::new(None),
        finished: Mutex::new(Vec::new()),
        refreshed: Mutex::new(Vec::new()),
        picks: Mutex::new(vec![(
            crate::types::ChatSource::Telegram,
            ("local/strata/everyday".into(), Some("high".into())),
        )]),
        picture: Mutex::new(false),
        held_outcome: Mutex::new(None),
        limits: Mutex::default(),
        queue: Mutex::new(None),
    });
    h.rt.set_local_models(local.clone());
    let chat = h.create().await;
    let state = |h: &H| {
        h.col(&format!(
            "SELECT provider || '/' || model || '/' || thinking FROM chats WHERE id = '{chat}'"
        ))
    };
    // A source with no list never moves a chat (the app's list starts empty).
    assert_eq!(
        crate::local::re_pick(&h.rt, &chat, crate::types::ChatSource::App),
        None
    );
    // The next message: the chat moves onto the picked model, with the entry's effort.
    assert_eq!(
        crate::local::re_pick(&h.rt, &chat, crate::types::ChatSource::Telegram),
        None
    );
    assert_eq!(state(&h), ["strata/everyday/high"]);
    // The message after that: the chat already holds the picked model, nothing changes.
    assert_eq!(
        crate::local::re_pick(&h.rt, &chat, crate::types::ChatSource::Telegram),
        None
    );
    assert_eq!(state(&h), ["strata/everyday/high"]);
    // A different model picked while a picture is in progress: the move waits and names the chat
    // it waits on, and the chat stays where it is.
    *local.picks.lock().unwrap() = vec![(
        crate::types::ChatSource::Telegram,
        ("local/ollama/qwen3:8b".into(), None),
    )];
    *local.picture.lock().unwrap() = true;
    let waiting = crate::local::re_pick(&h.rt, &chat, crate::types::ChatSource::Telegram)
        .expect("the move waits while a picture is in progress");
    let title: String = h
        .col(&format!("SELECT title FROM chats WHERE id = '{chat}'"))
        .remove(0);
    assert!(
        waiting.contains("Waiting for a picture to finish") && waiting.contains(&title),
        "{waiting}"
    );
    assert_eq!(state(&h), ["strata/everyday/high"]);
    // A message from Telegram meanwhile is saved but kept from the local model, saying what it
    // waits on; a hand-over while the picture is still being made leaves it waiting.
    let sent = crate::submit::host_send(
        &h.rt,
        crate::submit::HostSend {
            chat_id: &chat,
            submission_id: "tg-during-picture",
            text: "are you there?",
            origin: crate::types::SubmissionOrigin::Telegram,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    assert!(!sent.delivered);
    let why = sent.held_reason.unwrap_or_default();
    assert!(
        why.contains("Waiting for a picture to finish") && why.contains("before loading everyday"),
        "{why}"
    );
    assert_eq!(h.state("tg-during-picture"), "saved");
    assert_eq!(crate::submit::flush_held(&h.rt), 0);
    assert_eq!(h.state("tg-during-picture"), "saved");
    // The picture is done: the move goes through, keeping the chat's own effort (the entry gives
    // none), and the kept message goes over.
    *local.picture.lock().unwrap() = false;
    assert_eq!(
        crate::local::re_pick(&h.rt, &chat, crate::types::ChatSource::Telegram),
        None
    );
    assert_eq!(state(&h), ["ollama/qwen3:8b/high"]);
    assert_eq!(crate::submit::flush_held(&h.rt), 1);

    // During a picture every automatic send to a local text chat waits, not only the phone's: a
    // brand-new automatic chat's first message, another chat's message and a finished wait. None
    // of them gets its model ready (that would load it onto the card mid-picture).
    async fn make(h: &H, model: &str) -> String {
        let made = h
            .call(
                "chat_create",
                json!({"cwd": h.work.to_string_lossy(), "source": "telegram", "model": model}),
            )
            .await
            .unwrap();
        made["id"].as_str().unwrap().to_owned()
    }
    fn send(
        h: &H,
        chat: &str,
        sid: &str,
        origin: SubmissionOrigin,
        wait: Option<(&str, &str)>,
    ) -> crate::submit::HostSent {
        crate::submit::host_send(
            &h.rt,
            crate::submit::HostSend {
                chat_id: chat,
                submission_id: sid,
                text: "a message for the local model",
                origin,
                page: None,
                kind: None,
                wait,
            },
        )
        .unwrap()
    }
    *local.picture.lock().unwrap() = true;
    let fresh = make(&h, "local/ollama/qwen3:8b").await;
    for (sid, origin, wait) in [
        ("first-of-new", SubmissionOrigin::Telegram, None),
        ("from-a-chat", SubmissionOrigin::OtherChat, None),
        (
            "wait-done",
            SubmissionOrigin::App,
            Some((chat.as_str(), "Watched chat")),
        ),
    ] {
        let sent = send(&h, &fresh, sid, origin, wait);
        assert!(!sent.delivered, "{sid}");
        assert!(
            sent.held_reason
                .unwrap_or_default()
                .contains("Waiting for a picture to finish"),
            "{sid}"
        );
        assert_eq!(h.state(sid), "saved", "{sid}");
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !local
            .turns
            .lock()
            .unwrap()
            .iter()
            .any(|t| t.chat_id == fresh),
        "nothing got the new chat's model ready during the picture"
    );
    // A person's own send is not held by the picture (the composer warns them instead).
    assert!(send(&h, &fresh, "a-typed-one", SubmissionOrigin::Typed, None).delivered);
    *local.picture.lock().unwrap() = false;

    // Another local server's model has the card while a chat works on it: an automatic send to a
    // chat on this one is held (never refused after a short wait), saying which chat it waits for,
    // and Send again or the idle tick keep it back. A person's saved message is not kept back.
    let busy = make(&h, "local/strata/everyday").await;
    let held = make(&h, "local/ollama/qwen3:8b").await;
    let later = make(&h, "local/strata/everyday").await;
    let typed = make(&h, "local/ollama/qwen3:8b").await;
    h.send(&busy, "work on it", "default").await;
    // The workers the hand-overs above started come first; they are kept, untouched.
    let mut others = Vec::new();
    let mut w = loop {
        let w = h.worker().await;
        if w.req.chat_id == busy {
            break w;
        }
        others.push(w);
    };
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    h.until("the busy chat works", |h| h.status(&busy) == "running")
        .await;
    local.limits.lock().unwrap().card = Some((
        "strata".to_owned(),
        crate::local::CardBusy {
            chat_id: busy.clone(),
            title: "Ana's plans".into(),
            model: "Model A".into(),
        },
    ));
    let sent = send(&h, &held, "for-the-card", SubmissionOrigin::Telegram, None);
    assert!(!sent.delivered);
    assert_eq!(
        sent.held_reason.as_deref(),
        Some("Waiting for Model A to finish answering in Ana's plans before loading qwen3:8b.")
    );
    assert!(crate::submit::kept_back(&h.rt, &held));
    h.db.write(|tx| {
        insert_submission(
            tx,
            &NewSubmission {
                id: "typed-saved",
                chat_id: &typed,
                text: "mine",
                mode: SubmissionMode::Prompt,
                state: SubmissionState::Saved,
                origin: SubmissionOrigin::Typed,
                priority: None,
                kind: None,
                now: helm_core::now_ms(),
            },
        )
    })
    .unwrap();
    assert!(
        !crate::submit::kept_back(&h.rt, &typed),
        "a person's saved message never waits for another chat's turn"
    );
    h.db.write(|tx| tx.execute("DELETE FROM submissions WHERE id = 'typed-saved'", []))
        .unwrap();
    // A hand-over while that chat still works leaves it waiting.
    crate::submit::flush_held(&h.rt);
    assert_eq!(h.state("for-the-card"), "saved");
    // Two chats taking turns on the loaded model must not starve it: a new automatic send to a
    // quiet chat on the busy server waits behind the older held one.
    tokio::time::advance(Duration::from_millis(1)).await;
    let behind = send(&h, &later, "behind-it", SubmissionOrigin::Schedule, None);
    assert!(!behind.delivered);
    let why = behind.held_reason.unwrap_or_default();
    assert!(
        why.contains("to have its turn on the graphics card first"),
        "{why}"
    );
    // The busy chat's turn ends, here with an error: the send that waited for the card goes over,
    // and the one behind it waits for that turn in turn (both cannot have the card at once).
    local.limits.lock().unwrap().card = None;
    w.emit(json!({"type": "agent_settled", "outcome": "error", "error": "API error"}))
        .await;
    h.until("the held send goes over at the turn's end", |h| {
        h.state("for-the-card") != "saved"
    })
    .await;
    assert_eq!(h.state("behind-it"), "saved");

    // A working chat whose model could not be made ready leaves its working status with no turn
    // to settle: what waited for its card goes then too, not only at some later turn's end.
    h.db.write(|tx| tx.execute("DELETE FROM submissions WHERE id = 'behind-it'", []))
        .unwrap();
    let refused = make(&h, "local/strata/everyday").await;
    let waits = make(&h, "local/ollama/qwen3:8b").await;
    let (open, gate) = std::sync::mpsc::channel();
    *local.gate.lock().unwrap() = Some(gate);
    *local.held_outcome.lock().unwrap() = Some(Err("The model could not be loaded.".into()));
    h.send(&refused, "work on it", "default").await;
    h.until("the chat's model is being made ready", |h| {
        h.status(&refused) == "starting"
    })
    .await;
    local.limits.lock().unwrap().card = Some((
        "strata".to_owned(),
        crate::local::CardBusy {
            chat_id: refused.clone(),
            title: "Ben's notes".into(),
            model: "Model A".into(),
        },
    ));
    let sent = send(
        &h,
        &waits,
        "for-the-refused",
        SubmissionOrigin::Telegram,
        None,
    );
    assert!(!sent.delivered);
    local.limits.lock().unwrap().card = None;
    open.send(()).unwrap();
    h.until("the refused chat is idle", |h| h.status(&refused) == "idle")
        .await;
    // Promptly: not only once some other local turn happens to end (here, the worker left
    // waiting above gives up after its ack time).
    let mut went = false;
    for _ in 0..1_000 {
        if h.state("for-the-refused") != "saved" {
            went = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        went,
        "the held send goes over when the preparation is refused"
    );
    // Not the message of a chat that has just failed and waits for its next try: that one keeps
    // to its own waits. A message sent to it since goes.
    let failed = make(&h, "local/ollama/qwen3:8b").await;
    let waits_on = |sid: &'static str, at: i64| {
        let failed = &failed;
        move |tx: &rusqlite::Transaction<'_>| {
            insert_submission(
                tx,
                &NewSubmission {
                    id: sid,
                    chat_id: failed,
                    text: "a message for the local model",
                    mode: SubmissionMode::Prompt,
                    state: SubmissionState::Saved,
                    origin: SubmissionOrigin::Schedule,
                    priority: None,
                    kind: None,
                    now: at,
                },
            )
        }
    };
    h.db.write(waits_on("tried", 100)).unwrap();
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET status = 'interrupted' WHERE id = ?1",
            [&failed],
        )?;
        tx.execute(
            "INSERT INTO chat_failures(chat_id, kind, error, began_at, last_at, state)
             VALUES (?1, 'local-server', 'busy', 200, 200, 'retrying')",
            [&failed],
        )
    })
    .unwrap();
    for state in ["retrying", "left"] {
        h.db.write(|tx| {
            tx.execute(
                "UPDATE chat_failures SET state = ?1 WHERE chat_id = ?2",
                [state, &failed],
            )
        })
        .unwrap();
        crate::submit::flush_held(&h.rt);
        crate::submit::turn_ended_on_card(&h.rt);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(h.state("tried"), "saved", "{state}");
    }
    // What nothing will hand over does not go first: a chat on another server is not held by it.
    let recent = helm_core::now_ms();
    h.db.write(|tx| {
        tx.execute(
            "DELETE FROM submissions WHERE state = 'saved' AND id <> 'tried'",
            [],
        )?;
        tx.execute(
            "UPDATE submissions SET created_at = ?1 WHERE id = 'tried'",
            [recent - 2000],
        )?;
        tx.execute(
            "UPDATE chat_failures SET last_at = ?1 WHERE chat_id = ?2",
            rusqlite::params![recent - 1000, failed],
        )
    })
    .unwrap();
    let other = make(&h, "local/strata/everyday").await;
    assert!(send(&h, &other, "not-behind", SubmissionOrigin::Schedule, None).delivered);
    // A message sent since the failure that no ending turn or hold hands over (as after a
    // restart) goes at the maintenance tick.
    h.db.write(waits_on("sent-since", recent - 500)).unwrap();
    tokio::time::advance(Duration::from_secs(20)).await;
    h.until("the later message goes", |h| {
        h.state("sent-since") != "saved" || h.state("tried") != "saved"
    })
    .await;
    drop(others);
}

/// A switch to a local model waits for the chat's background agents, but a message that would open
/// a turn must not go to the old worker meanwhile: the agents are stopped, with a notice, and the
/// message goes to a worker on the new model.
#[tokio::test(start_paused = true)]
async fn a_send_after_a_provider_switch_does_not_reach_the_old_worker_behind_its_agents() {
    let mut h = harness();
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
        queue: Mutex::new(None),
    });
    h.rt.set_local_models(local.clone());
    let chat = h.create().await;
    h.call("chat_set_model", json!({"chatId": &chat, "model": "opus"}))
        .await
        .unwrap();
    let small = json!({"inputTokens": 20, "outputTokens": 40, "cacheReadTokens": 500,
                       "cacheWriteTokens": 60, "costUsd": 0.5});
    let mut old = settled_turn(&mut h, &chat, "first", "m-1", "done", small, "native-0").await;
    old.emit(json!({"type": "subagent_start", "toolCallId": "sa_1", "name": "background job"}))
        .await;
    h.until("the agent is running", |h| {
        h.rt.live_thread(&chat)
            .is_some_and(|t| t.subagents_running == 1)
    })
    .await;
    h.call(
        "chat_set_model",
        json!({"chatId": &chat, "model": "local/strata/alpha"}),
    )
    .await
    .unwrap();
    assert!(
        old.no_command_for(Duration::from_millis(200))
            .await
            .is_none(),
        "the old worker stays while its agent runs"
    );
    h.send(&chat, "something private", "default").await;
    old.expect("shutdown").await;
    let mut fresh = h.worker().await;
    assert!(
        fresh.req.local.is_some(),
        "the message goes to the local model's worker"
    );
    fresh.ready().await;
    let p = fresh.expect("prompt").await;
    assert_eq!(p["text"], "something private");
    let notes = h.col(&format!(
        "SELECT text FROM messages WHERE chat_id = '{chat}' AND role = 'context' ORDER BY id"
    ));
    assert!(
        notes
            .iter()
            .any(|t| t.contains("Helpers and commands running in the background were stopped")),
        "{notes:?}"
    );
    old.exit().await;
    fresh.exit().await;
}

/// A message to a local chat that no turn, hold or picture will ever hand over (as after a
/// restart, with the chat left to the person) goes at the maintenance tick.
#[tokio::test(start_paused = true)]
async fn a_held_message_nothing_else_hands_over_goes_at_the_tick() {
    let h = harness();
    use crate::submit::{insert_submission, NewSubmission};
    use crate::types::{SubmissionMode, SubmissionOrigin, SubmissionState};
    h.rt.set_local_models(Arc::new(FakeLocal {
        turns: Mutex::new(Vec::new()),
        outcome: Mutex::new(Ok("alpha-model".into())),
        gate: Mutex::new(None),
        finished: Mutex::new(Vec::new()),
        refreshed: Mutex::new(Vec::new()),
        picks: Mutex::new(Vec::new()),
        picture: Mutex::new(false),
        held_outcome: Mutex::new(None),
        limits: Mutex::default(),
        queue: Mutex::new(None),
    }));
    let made = h
        .call(
            "chat_create",
            json!({"cwd": h.work.to_string_lossy(), "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap();
    let chat = made["id"].as_str().unwrap().to_owned();
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET status = 'interrupted' WHERE id = ?1",
            [&chat],
        )?;
        tx.execute(
            "INSERT INTO chat_failures(chat_id, kind, error, began_at, last_at, state)
             VALUES (?1, 'local-server', 'busy', 200, 200, 'left')",
            [&chat],
        )?;
        insert_submission(
            tx,
            &NewSubmission {
                id: "left-behind",
                chat_id: &chat,
                text: "a message for the local model",
                mode: SubmissionMode::Prompt,
                state: SubmissionState::Saved,
                origin: SubmissionOrigin::Telegram,
                priority: None,
                kind: None,
                now: 300,
            },
        )
    })
    .unwrap();
    h.until("the tick hands it over", |h| {
        h.state("left-behind") != "saved"
    })
    .await;
}
