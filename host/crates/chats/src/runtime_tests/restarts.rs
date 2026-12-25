//! Crashes, kills and restarts: what is carried on, handed over again, or left alone.

use super::*;

/// The worker dying mid-turn interrupts the run and makes in-flight submissions uncertain.
#[tokio::test(start_paused = true)]
async fn a_worker_crash_interrupts_the_run() {
    let mut h = harness();
    let (chat, sid, w) = running_turn(&mut h).await;
    w.emit(json!({"type": "worker_error", "error": "claude crashed"}))
        .await;
    w.exit().await;
    h.until("interrupted", |h| h.status(&chat) == "interrupted")
        .await;
    assert_eq!(
        h.col(&format!("SELECT error FROM chats WHERE id = '{chat}'")),
        ["claude crashed"]
    );
    assert_eq!(h.state(&sid), "uncertain");
}

/// The outage watch's probe, always answered.
struct Reached;

impl crate::outage::Probe for Reached {
    fn reach(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + '_>> {
        Box::pin(async { true })
    }
}

/// A worker ended from outside mid-turn: the chat says so (not Node's warning), the exit is
/// logged as a crash, and the outage watch asks the chat to carry on once the wait is over,
/// resuming the conversation with the fixed prompt rather than re-running anything. A chat the
/// user stopped, whose worker died the same way, is never carried on, and neither is one whose
/// worker died before Claude read the turn's prompt (there is nothing to continue).
#[tokio::test(start_paused = true)]
async fn a_worker_killed_mid_turn_is_carried_on_after_the_wait_but_a_stopped_one_is_not() {
    // Every end here is the test's own kill line, never Helm's stop deadline: push that deadline
    // out so the scripted kill is the only thing that ends a worker, whatever the machine does.
    let mut h = harness_with(Limits {
        stop: Duration::from_secs(30),
        ..limits()
    });
    let (chat, sid, w) = running_turn(&mut h).await;
    w.emit(json!({"type": "submission_delivered", "submissionId": sid}))
        .await;
    h.until("delivered", |h| h.state(&sid) == "delivered").await;
    w.killed().await;
    h.until("interrupted", |h| h.status(&chat) == "interrupted")
        .await;
    assert_eq!(
        h.col(&format!("SELECT error FROM chats WHERE id = '{chat}'")),
        ["The worker process was ended from outside Helm while Claude Code was still running (exit code 1)."]
    );
    assert_eq!(h.state(&sid), "delivered");
    let exit_line = |h: &H, chat: &str| -> Value {
        let log = std::fs::read_to_string(h.profile.path("diagnostics/worker-exits.log")).unwrap();
        log.lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|l| l["kind"] == "exit" && l["chatId"] == chat)
            .unwrap()
    };
    let line = exit_line(&h, &chat);
    assert_eq!(
        (&line["crash"], &line["jobActive"], &line["hostAsked"]),
        (&json!(true), &json!(1), &json!(false))
    );

    // This chat's prompt was taken but never read: the message stays unsent, to recover.
    let (unread, unread_sid, w4) = running_turn(&mut h).await;
    w4.killed().await;
    h.until("unread chat interrupted", |h| {
        h.status(&unread) == "interrupted"
    })
    .await;
    assert_eq!(h.state(&unread_sid), "uncertain");
    let line = exit_line(&h, &unread);
    assert_eq!(
        (&line["crash"], &line["promptRead"], &line["hostAsked"]),
        (&json!(false), &json!(false), &json!(false))
    );

    // The second chat is stopped by the user, and its worker dies while it stops.
    let (stopped, _, mut w2) = running_turn(&mut h).await;
    let api = h.api.clone();
    let c2 = stopped.clone();
    let stop =
        tokio::spawn(async move { api.call(&main(), "chat_stop", json!({"chatId": c2})).await });
    w2.expect("abort").await;
    w2.killed().await;
    stop.await.unwrap().unwrap();
    h.until("stopped chat interrupted", |h| {
        h.status(&stopped) == "interrupted"
    })
    .await;
    assert_eq!(exit_line(&h, &stopped)["hostReason"], "stop");

    // A stop that settles, then a worker that ends itself: still an end Helm asked for.
    let (settled, _, mut w6) = running_turn(&mut h).await;
    let api = h.api.clone();
    let c6 = settled.clone();
    let stop =
        tokio::spawn(async move { api.call(&main(), "chat_stop", json!({"chatId": c6})).await });
    w6.expect("abort").await;
    w6.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
        .await;
    stop.await.unwrap().unwrap();
    w6.exit().await;
    h.until("settled chat's exit logged", |h| {
        std::fs::read_to_string(h.profile.path("diagnostics/worker-exits.log"))
            .is_ok_and(|l| l.contains(&format!("\"chatId\":\"{settled}\"")))
    })
    .await;
    assert_eq!(exit_line(&h, &settled)["hostReason"], "stop");

    // A crashed chat the user starts writing in is theirs: its crash is forgotten at the next
    // look, so clearing the draft later never brings a resume back.
    let (drafted, drafted_sid, w5) = running_turn(&mut h).await;
    w5.emit(json!({"type": "submission_delivered", "submissionId": drafted_sid}))
        .await;
    h.until("drafted delivered", |h| {
        h.state(&drafted_sid) == "delivered"
    })
    .await;
    w5.killed().await;
    h.until("drafted chat interrupted", |h| {
        h.status(&drafted) == "interrupted"
    })
    .await;
    assert_eq!(exit_line(&h, &drafted)["crash"], true);
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET draft = 'my own next step' WHERE id = ?1",
            [&drafted],
        )
    })
    .unwrap();

    let watch = crate::outage::OutageWatch::with_probe(h.rt.clone(), Arc::new(Reached));
    // Looks are timed from the crash itself, so a slow machine cannot make a wait look over.
    let now = h.rt.sh.exits.recent_crashes(helm_core::now_ms())[&chat].at_ms;
    let prompts = |h: &H, chat: &str| {
        h.col(&format!(
            "SELECT text FROM submissions WHERE chat_id = '{chat}' ORDER BY created_at, rowid"
        ))
    };
    watch.look_at(now).await;
    assert!(!h.rt.sh.exits.recent_crashes(now).contains_key(&drafted));
    h.db.write(|tx| tx.execute("UPDATE chats SET draft = '' WHERE id = ?1", [&drafted]))
        .unwrap();
    watch.look_at(now + 20_000).await;
    assert_eq!(prompts(&h, &chat), ["start"], "not before 30 s");
    watch.look_at(now + 31_000).await;
    let mut w3 = h.worker().await;
    w3.ready().await;
    let p = w3.expect("prompt").await;
    assert_eq!(p["text"], crate::outage::WORKER_EXIT_CONTINUATION_TEXT);
    assert_eq!(
        prompts(&h, &chat),
        ["start", crate::outage::WORKER_EXIT_CONTINUATION_TEXT]
    );
    // Long after: still nothing for the stopped or the unread chat, and no worker for either.
    watch.look_at(now + 30 * 60_000).await;
    assert_eq!(prompts(&h, &stopped), ["start"]);
    assert_eq!(prompts(&h, &unread), ["start"]);
    assert_eq!(prompts(&h, &drafted), ["start"]);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), h.workers.recv())
            .await
            .is_err(),
        "no worker for the stopped chat"
    );
}

/// A chat owed a continuation gets one prompt, of harness origin, resuming the native session;
/// once only.
#[tokio::test(start_paused = true)]
async fn a_restart_continuation_is_sent_once_with_the_native_session() {
    let mut h = harness();
    let chat = h.create().await;
    let sessions = h.profile.path("sessions");
    let cwd = h.col(&format!("SELECT p.path FROM chats c JOIN projects p ON p.id = c.project_id WHERE c.id = '{chat}'")).pop().unwrap();
    crate::session_log::ClaudeBinding {
        native_session_id: Some("native-7".into()),
        cwd,
        last_leaf_id: None,
        harness_switch_id: None,
        updated_at: 1,
        fork_of: None,
    }
    .save(&sessions, &chat)
    .unwrap();
    h.db.write(|tx| crate::schema::record_continuation(tx, &chat, 1))
        .unwrap();
    h.rt.start_continuations();
    h.rt.start_continuations();
    // The session's last recorded running totals: a resumed Claude Code starts from them.
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO chat_turn_usage(chat_id, entry_id, timestamp, native_session, input_tokens, output_tokens,
                 cache_read_tokens, cache_write_tokens, cost_usd, running)
             VALUES (?1, 's:old', 1, 'native-7', 0, 0, 0, 0, 1.0,
                 '{\"inputTokens\":100,\"outputTokens\":10,\"cacheReadTokens\":1000,\"cacheWriteTokens\":10,\"costUsd\":1.0}')",
            [&chat],
        )
    })
    .unwrap();
    let mut w = h.worker().await;
    assert_eq!(w.req.resume_session_id.as_deref(), Some("native-7"));
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["text"], crate::submit::CONTINUATION_TEXT);
    assert!(
        w.no_command_for(Duration::from_millis(200)).await.is_none(),
        "once"
    );
    // Turn shares: measured from the restored totals; then totals above the saved ones in every
    // field but grown by fewer tokens than the turn's own, so a fresh start (nothing was restored)
    // and all of them are new; then the totals drop (a /clear), so all of them are new; then a
    // result with no running totals counts its own tokens only.
    let main =
        json!({"inputTokens": 1, "outputTokens": 2, "cacheReadTokens": 3, "cacheWriteTokens": 4});
    let mut big = main.clone();
    big["inputTokens"] = json!(20);
    for (running, main) in [
        (
            json!({"inputTokens": 150, "outputTokens": 30, "cacheReadTokens": 1500, "cacheWriteTokens": 20, "costUsd": 1.25}),
            &main,
        ),
        (
            json!({"inputTokens": 160, "outputTokens": 32, "cacheReadTokens": 1505, "cacheWriteTokens": 22, "costUsd": 1.3}),
            &big,
        ),
        (
            json!({"inputTokens": 5, "outputTokens": 5, "cacheReadTokens": 5, "cacheWriteTokens": 5, "costUsd": 0.1}),
            &main,
        ),
        (json!(null), &main),
    ] {
        let mut e = main.clone();
        e["type"] = json!("usage");
        e["costUsd"] = json!(9.0);
        e["running"] = running;
        w.emit(e).await;
    }
    let shares = |h: &H| {
        h.col(&format!(
        "SELECT input_tokens || '/' || output_tokens || '/' || cache_read_tokens || '/' || cache_write_tokens || '/' || cost_usd
         FROM chat_turn_usage WHERE chat_id = '{chat}' AND entry_id != 's:old' ORDER BY timestamp, rowid"
    ))
    };
    h.until("four turns recorded", |h| shares(h).len() == 4)
        .await;
    assert_eq!(
        shares(&h),
        [
            "50/20/500/10/0.25",
            "160/32/1505/22/1.3",
            "5/5/5/5/0.1",
            "1/2/3/4/0.0"
        ]
    );
    let origin = h.col("SELECT origin FROM submission_meta");
    assert_eq!(
        origin,
        ["app"],
        "the restart continuation is the app's own send"
    );
}

/// After an update, a chat that was working is told the versions, and the chat that asked for the
/// update is told whether it took, even though it had no continuation of its own. Each gets one
/// prompt and the update's record is taken once. When Helm came back on the old version, the
/// asker hears that the update did not take and the working chat gets the plain continuation.
#[tokio::test(start_paused = true)]
async fn an_update_note_reaches_the_working_chats_and_the_one_that_asked() {
    let h = harness();
    let diagnostics = h.rt.sh.cfg.profile_dir.join("diagnostics");
    let running = env!("CARGO_PKG_VERSION");
    let texts = |h: &H, chat: &str| {
        h.col(&format!(
            "SELECT text FROM submissions WHERE chat_id = '{chat}' ORDER BY created_at"
        ))
    };
    // (from, the asker's prompt must hold, the working chat's prompt must hold)
    let cases: &[(&str, &[&str], &str)] = &[
        (
            "0.0.1",
            &["0.0.1", running, "app_update check"],
            "updated from 0.0.1",
        ),
        (
            running,
            &["did not take", "app_update check"],
            crate::submit::CONTINUATION_TEXT,
        ),
    ];
    for (from, asker_holds, working_holds) in cases {
        let asker = h.create().await;
        let working = h.create().await;
        h.db.write(|tx| crate::schema::record_continuation(tx, &working, 1))
            .unwrap();
        helm_core::trail::note_update_resume(
            &diagnostics,
            &helm_core::trail::UpdateResume {
                from: (*from).to_owned(),
                to: "9.9.9".into(),
                caller_chat_id: Some(asker.clone()),
                at_ms: helm_core::now_ms(),
            },
        );
        h.rt.start_continuations();
        h.rt.start_continuations();
        let said = texts(&h, &asker);
        assert_eq!(said.len(), 1, "{from}: the asker is told once: {said:?}");
        for want in *asker_holds {
            assert!(said[0].contains(want), "{from}: {want} in {}", said[0]);
        }
        let said = texts(&h, &working);
        assert_eq!(
            said.len(),
            1,
            "{from}: the working chat is told once: {said:?}"
        );
        assert!(said[0].contains(working_holds), "{from}: {}", said[0]);
        assert!(
            !diagnostics.join("update-resume.json").exists(),
            "{from}: the record is taken"
        );
    }
}

/// Messages an interrupted or closed Helm never handed over are sent at once on the next start,
/// never held: in a chat with no continuation the first opens a turn and the rest are read as it
/// works; in a chat that gets a continuation they all follow it as steers. A row an older version
/// left in its retired waiting state reads the same.
#[tokio::test(start_paused = true)]
async fn a_restart_hands_over_what_was_never_sent() {
    let mut h = harness();
    let db = h.db.clone();
    let seed = move |chat: &str, ids: &[&str]| {
        db.write(|tx| {
            for (i, id) in ids.iter().enumerate() {
                tx.execute(
                    "INSERT INTO submissions(id, chat_id, text, mode, state, created_at)
                     VALUES (?1, ?2, ?1, 'steer', 'saved', ?3)",
                    rusqlite::params![id, chat, i as i64],
                )?;
                tx.execute(
                    "INSERT INTO submission_meta(submission_id) VALUES (?1)",
                    [id],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    };
    // No continuation: the first message starts the turn, the second is read as it works.
    let plain = h.create().await;
    seed(&plain, &["p1", "p2"]);
    h.db.write(|tx| {
        tx.execute(
            "UPDATE submissions SET state = 'queued' WHERE id = 'p2'",
            [],
        )
    })
    .unwrap();
    h.rt.start_continuations();
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], "p1");
    assert!(p.get("streamingBehavior").is_none());
    ack(&w, &p).await;
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], "p2");
    assert_eq!(p["streamingBehavior"], "steer");
    // A continuation goes first; what was waiting follows it as steers.
    let resumed = h.create().await;
    seed(&resumed, &["r1"]);
    h.db.write(|tx| crate::schema::record_continuation(tx, &resumed, 1))
        .unwrap();
    h.rt.start_continuations();
    let mut w2 = h.worker().await;
    w2.ready().await;
    let p = w2.expect("prompt").await;
    assert_eq!(p["text"], crate::submit::CONTINUATION_TEXT);
    let p = w2.expect("prompt").await;
    assert_eq!(p["submissionId"], "r1");
    assert_eq!(p["streamingBehavior"], "steer");
}

/// The drain records a continuation for the running chat and sends shutdown.
#[tokio::test(start_paused = true)]
async fn the_quit_drain_records_continuations_and_shuts_workers_down() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    let running = h.rt.running_titles();
    assert_eq!(running.len(), 1);
    let rt = h.rt.clone();
    let drain = tokio::spawn(async move { rt.drain().await });
    let s = w.expect("shutdown").await;
    assert_eq!(s["type"], "shutdown");
    w.exit().await;
    tokio::time::timeout(Duration::from_secs(5), drain)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h.col("SELECT chat_id FROM restart_continuations"), [chat]);
}

/// Archiving, or changing the model, drops a pending restart continuation.
#[tokio::test(start_paused = true)]
async fn a_changed_chat_loses_its_pending_continuation() {
    let h = harness();
    let a = h.create().await;
    let b = h.create().await;
    h.db.write(|tx| {
        crate::schema::record_continuation(tx, &a, 1)?;
        crate::schema::record_continuation(tx, &b, 1)
    })
    .unwrap();
    h.call("chat_archive", json!({"chatId": a})).await.unwrap();
    h.call("chat_set_model", json!({"chatId": b, "effort": "low"}))
        .await
        .unwrap();
    assert!(h
        .col("SELECT chat_id FROM restart_continuations")
        .is_empty());
}

/// A full worker channel: with every slot but one taken, ordinary commands do not fit and
/// an interrupt still does, without waiting.
#[tokio::test(start_paused = true)]
async fn a_full_channel_keeps_its_last_slot_for_interrupts() {
    use crate::runtime::enqueue;
    let (tx, mut rx) = mpsc::channel::<crate::actor::Cmd>(3);
    assert!(enqueue(&tx, crate::actor::Cmd::Retire).is_ok());
    assert!(enqueue(&tx, crate::actor::Cmd::Retire).is_ok());
    assert!(
        enqueue(&tx, crate::actor::Cmd::Retire).is_err(),
        "a best-effort command never takes the reserved slot"
    );
    assert!(
        enqueue(&tx, crate::actor::Cmd::Dispatch(String::new())).is_err(),
        "nor does a send soon"
    );
    assert!(
        enqueue(&tx, crate::actor::Cmd::Terminate).is_ok(),
        "an interrupt takes it"
    );
    assert!(enqueue(&tx, crate::actor::Cmd::Terminate).is_err());
    for _ in 0..3 {
        rx.recv().await.unwrap();
    }
    assert!(rx.try_recv().is_err(), "nothing extra was queued");
}

/// A "send soon" retries a full channel until a slot frees, and gives the command back
/// once its window has passed.
#[tokio::test(start_paused = true)]
async fn a_send_soon_waits_for_a_slot_then_gives_up_after_its_window() {
    use crate::runtime::{enqueue, send_soon};
    let (tx, mut rx) = mpsc::channel::<crate::actor::Cmd>(2);
    assert!(enqueue(&tx, crate::actor::Cmd::Retire).is_ok());
    let sender = tx.clone();
    let waiting = tokio::spawn(async move {
        send_soon(
            &sender,
            crate::actor::Cmd::Dispatch(String::new()),
            Duration::from_secs(5),
        )
        .await
        .is_ok()
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!waiting.is_finished(), "it waits while the channel is full");
    assert!(matches!(rx.recv().await, Some(crate::actor::Cmd::Retire)));
    assert!(waiting.await.unwrap(), "delivered once a slot freed");
    assert!(matches!(
        rx.recv().await,
        Some(crate::actor::Cmd::Dispatch(_))
    ));

    // The archive's stop is retried in the background when the channel is full, not dropped.
    assert!(enqueue(&tx, crate::actor::Cmd::Retire).is_ok());
    assert!(enqueue(&tx, crate::actor::Cmd::Terminate).is_ok());
    crate::runtime::enqueue_or_retry(
        &tokio::runtime::Handle::current(),
        tx.clone(),
        crate::actor::Cmd::Archived,
        Duration::from_secs(5),
    );
    assert!(matches!(rx.recv().await, Some(crate::actor::Cmd::Retire)));
    assert!(matches!(
        rx.recv().await,
        Some(crate::actor::Cmd::Terminate)
    ));
    assert!(matches!(rx.recv().await, Some(crate::actor::Cmd::Archived)));

    assert!(enqueue(&tx, crate::actor::Cmd::Retire).is_ok());
    let started = tokio::time::Instant::now();
    let r = send_soon(
        &tx,
        crate::actor::Cmd::Dispatch(String::new()),
        Duration::from_millis(200),
    )
    .await;
    assert!(
        matches!(r, Err(crate::actor::Cmd::Dispatch(_))),
        "given back after the window"
    );
    assert!(started.elapsed() >= Duration::from_millis(200));
}

/// A worker exiting unexpectedly: after a crash the next send relaunches the worker, and
/// the uncertain submission is not replayed into it.
#[tokio::test(start_paused = true)]
async fn after_a_worker_crash_the_next_send_relaunches_without_replaying() {
    let mut h = harness();
    let (chat, lost, w) = running_turn(&mut h).await;
    w.exit().await;
    h.until("interrupted", |h| h.status(&chat) == "interrupted")
        .await;
    assert_eq!(h.state(&lost), "uncertain");
    let (next, _) = h.send(&chat, "again", "default").await;
    let mut w2 = h.worker().await;
    w2.ready().await;
    let p = w2.expect("prompt").await;
    assert_eq!(
        p["submissionId"],
        next.as_str(),
        "only the new message is sent"
    );
    assert_eq!(p["text"], "again");
    ack(&w2, &p).await;
    assert!(
        w2.no_command_for(Duration::from_millis(300))
            .await
            .filter(|c| c["type"] == "prompt")
            .is_none(),
        "the uncertain submission is never resent"
    );
    assert_eq!(h.state(&lost), "uncertain");
}
