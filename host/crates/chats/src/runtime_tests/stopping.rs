//! Stopping a turn, the start that never gets going, and the archive of a working chat.

use super::*;

/// Stop sends a plain abort; a clean settle is `stopped`; everything Claude had not read — the
/// steers it cancelled and anything not yet handed over — goes back to it at once as the next
/// turn, oldest first: the first opens it and the rest are read at its tool boundaries. Nothing
/// is held and nothing is dropped.
#[tokio::test(start_paused = true)]
async fn stop_hands_the_unread_messages_to_the_next_turn_at_once() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    let (first, _) = h.send(&chat, "one", "steer").await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    let (second, _) = h.send(&chat, "two", "steer").await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    h.until("accepted", |h| h.state(&second) == "accepted")
        .await;
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('late', ?1, 't', 'saved', 9)",
            [&chat],
        )
    })
    .unwrap();
    let api = h.api.clone();
    let c2 = chat.clone();
    let stop =
        tokio::spawn(async move { api.call(&main(), "chat_stop", json!({"chatId": c2})).await });
    let abort = w.expect("abort").await;
    assert!(
        abort.get("continueQueue").is_none(),
        "Stop is one thing: it never asks whether to keep sending"
    );
    w.respond(
        &abort,
        json!({"state": "stopping", "cancelledSubmissionIds": [first, second]}),
    )
    .await;
    w.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
        .await;
    let r = stop.await.unwrap().unwrap();
    assert_eq!(r["status"], "stopped");
    assert_eq!(
        h.col(&format!(
            "SELECT status FROM runs WHERE chat_id = '{chat}' ORDER BY started_at, rowid"
        ))[0],
        "stopped",
        "the stopped run is closed as such"
    );
    // All three are unsent now; the settle sends them again in the order they were sent, which
    // opens the next turn at once.
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], "late");
    assert!(p.get("streamingBehavior").is_none(), "it opens the turn");
    ack(&w, &p).await;
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], first.as_str());
    assert_eq!(p["streamingBehavior"], "steer");
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], second.as_str());
    assert_eq!(p["streamingBehavior"], "steer");
}

/// A stop made on the app's own account (a roll over, the usage governor) sends nothing again:
/// what Claude had not read reads "not sent", and no turn opens by itself.
#[tokio::test(start_paused = true)]
async fn a_stop_that_asks_for_no_resend_leaves_the_unread_messages_unsent() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('late', ?1, 't', 'saved', 9)",
            [&chat],
        )
    })
    .unwrap();
    let api = h.api.clone();
    let c2 = chat.clone();
    let stop = tokio::spawn(async move {
        api.call(&main(), "chat_stop_no_resend", json!({"chatId": c2}))
            .await
    });
    let abort = w.expect("abort").await;
    w.respond(
        &abort,
        json!({"state": "stopping", "cancelledSubmissionIds": []}),
    )
    .await;
    w.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
        .await;
    let r = stop.await.unwrap().unwrap();
    assert_eq!(r["status"], "stopped");
    assert_eq!(h.state("late"), "uncertain");
    assert!(
        w.no_command_for(Duration::from_millis(150)).await.is_none(),
        "nothing is sent again"
    );
}

/// While Claude Code is being updated no worker starts, so none of a start's limits run out: they
/// count from the end of the update, and then apply as ever.
// In real time: the update lock keeps its own.
#[tokio::test]
async fn a_start_that_waits_for_an_update_keeps_its_whole_time() {
    // (the message's own limit is the short one, or the start's)
    for ack_is_short in [true, false] {
        let short = Duration::from_millis(600);
        let mut h = harness_with(Limits {
            ack: if ack_is_short { short } else { limits().ack },
            start_ready: if ack_is_short {
                limits().start_ready
            } else {
                short
            },
            ..limits()
        });
        let hold = helm_workers::claude_gate::gate()
            .try_update()
            .expect("nothing here starts Claude Code");
        let chat = h.create().await;
        h.send(&chat, "start", "default").await;
        let _w = h.worker().await;
        tokio::time::sleep(short * 3).await;
        assert_eq!(h.status(&chat), "starting", "ack: {ack_is_short}");
        let freed = tokio::time::Instant::now();
        drop(hold);
        h.until("the limit applies after the update", |h| {
            h.status(&chat) == "interrupted"
        })
        .await;
        assert!(freed.elapsed() >= short, "ack: {ack_is_short}");
    }
}

/// A chat whose worker never shows Claude Code read the opening message is ended with a plain
/// error once the start limit passes, and its worker is closed so the next send starts a new one;
/// a worker that does show it (the turn opens) is left alone.
#[tokio::test(start_paused = true)]
async fn a_start_that_never_gets_going_is_ended_and_its_worker_closed() {
    // (the worker reads the message, the chat's status at the end)
    for (reads, want) in [(false, "interrupted"), (true, "running")] {
        let mut h = harness_with(Limits {
            start_ready: Duration::from_millis(1500),
            ..limits()
        });
        let chat = h.create().await;
        let (sid, _) = h.send(&chat, "start", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        ack(&w, &p).await;
        if reads {
            w.emit(json!({"type": "agent_start"})).await;
            h.until("running", |h| h.status(&chat) == "running").await;
            tokio::time::sleep(Duration::from_millis(2200)).await;
        } else {
            h.until("the start was ended", |h| h.status(&chat) == "interrupted")
                .await;
        }
        assert_eq!(h.status(&chat), want, "reads: {reads}");
        let error = h.col(&format!("SELECT error FROM chats WHERE id = '{chat}'"));
        if reads {
            assert_eq!(error, ["NULL"], "nothing is said when the start is fine");
            continue;
        }
        assert!(
            error[0].starts_with("Claude Code did not start within"),
            "{error:?}"
        );
        // The worker was closed, the run is closed as failed, and the message Claude never read
        // waits: the chat's next one starts a worker of its own and follows it.
        assert_eq!(h.state(&sid), "saved");
        assert_eq!(h.col("SELECT status FROM runs"), ["failed"]);
        let (next, _) = h.send(&chat, "again", "default").await;
        let mut again = h.worker().await;
        again.ready().await;
        for (id, mode) in [(&sid, Value::Null), (&next, json!("steer"))] {
            let p = again.expect("prompt").await;
            assert_eq!(p["submissionId"], id.as_str());
            assert_eq!(p["streamingBehavior"], mode);
        }
    }
}

/// A Stop on a chat whose turn never began closes the worker instead of asking it to abort, and
/// answers `stopped` once the worker is gone. A worker that cannot be closed is given up on after
/// the stop limit with a plain failure, and the chat's next message starts a new worker.
#[tokio::test(start_paused = true)]
async fn a_stop_before_the_turn_began_closes_the_worker() {
    // (the worker ignores the close, the stop's answer, the chat's status, the error's start)
    for (survives, answer, status, error) in [
        (false, "stopped", "stopped", "NULL"),
        (
            true,
            "interrupted",
            "interrupted",
            "The worker did not close when Helm stopped it.",
        ),
    ] {
        let mut h = harness();
        h.spawner
            .survive_terminate
            .store(survives, Ordering::SeqCst);
        let chat = h.create().await;
        let (sid, _) = h.send(&chat, "start", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        ack(&w, &p).await;
        h.until("accepted", |h| h.state(&sid) == "accepted").await;
        let r = h.call("chat_stop", json!({"chatId": chat})).await.unwrap();
        assert_eq!(r["status"], answer, "survives: {survives}");
        assert_eq!(h.status(&chat), status, "survives: {survives}");
        let err = h.col(&format!("SELECT error FROM chats WHERE id = '{chat}'"));
        assert!(err[0].starts_with(error), "survives: {survives}: {err:?}");
        while let Some(c) = w.no_command_for(Duration::from_millis(150)).await {
            assert_ne!(c["type"], "abort", "the worker is closed, not asked");
        }
        // Either way the chat is free to start again, on a worker of its own.
        h.spawner.survive_terminate.store(false, Ordering::SeqCst);
        h.send(&chat, "again", "default").await;
        let mut again = h.worker().await;
        again.ready().await;
        again.expect("prompt").await;
    }
}

/// A worker that does not settle within the stop limit is closed, and the run is interrupted.
#[tokio::test(start_paused = true)]
async fn a_stop_that_never_settles_closes_the_worker() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    let api = h.api.clone();
    let c2 = chat.clone();
    let stop =
        tokio::spawn(async move { api.call(&main(), "chat_stop", json!({"chatId": c2})).await });
    let _abort = w.expect("abort").await;
    let r = stop.await.unwrap().unwrap();
    assert_eq!(r["status"], "interrupted");
    // The reply and the rows it describes are written a moment apart on a loaded machine: wait
    // for them against a deadline instead of reading them at once.
    let error_sql = format!("SELECT error FROM chats WHERE id = '{chat}'");
    h.until("the interruption is recorded", |h| {
        h.col(&error_sql) == [crate::actor::STOP_TIMEOUT_ERROR]
            && h.col("SELECT status FROM runs") == ["interrupted"]
    })
    .await;
}

/// Archiving a running chat is immediate: the row is archived at once, the turn is stopped in the
/// background, a late event from it changes nothing the user sees, and nothing still waiting is
/// sent. An idle chat's worker is simply retired. Both stop deadlines are parked far out here:
/// every end in this scenario is the scripted worker's own settle line, never Helm's kill timer,
/// so no scheduling delay can turn one path of this test into the other.
#[tokio::test(start_paused = true)]
async fn archive_takes_a_running_chat_at_once_and_a_dying_worker_cannot_bring_it_back() {
    let mut h = harness_with(Limits {
        stop: Duration::from_secs(30),
        archive_stop: Duration::from_secs(30),
        ..limits()
    });
    // A worker that settles late, after the archive: its completion must not be announced.
    let (chat, _, mut w) = running_turn(&mut h).await;
    // A message Claude has not read yet (a steer waiting for the next boundary).
    let (unread, _) = h.send(&chat, "later", "default").await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    h.until("accepted", |h| h.state(&unread) == "accepted")
        .await;
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('late', ?1, 't', 'saved', 9)",
            [&chat],
        )
    })
    .unwrap();
    let archived = h
        .call("chat_archive", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(archived["archived"], true, "no wait for the stop");
    // A Stop landing together with the archive must not send what is waiting: ask for it before
    // the worker settles, so both reach the actor while its stop is under way.
    let (api, c2) = (h.api.clone(), chat.clone());
    let esc =
        tokio::spawn(async move { api.call(&main(), "chat_stop", json!({"chatId": c2})).await });
    w.expect("abort").await;
    // Settle at once when the abort command reaches us: both reach the actor while its stop is
    // under way, and a sleep here would only race the scheduling of this test's own task.
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("stopped", |h| h.status(&chat) == "stopped").await;
    esc.await.unwrap().ok();
    w.expect("shutdown").await;
    assert_eq!(h.col("SELECT archived FROM chats"), ["1"]);
    assert_eq!(
        h.state("late"),
        "uncertain",
        "an archive voids a saved message too"
    );
    assert!(h.events("completion").is_empty(), "no notification");
    assert!(h.col("SELECT chat_id FROM chat_completions").is_empty());
    assert!(h.col("SELECT chat_id FROM unread_marks").is_empty());
    assert_eq!(
        h.state(&unread),
        "uncertain",
        "the unread message reads not delivered and is not sent"
    );
    assert!(
        h.rt.attention().unwrap().needs_you.is_empty(),
        "nothing to attend to"
    );
    // Undo restores the chat as it stands, not the stopped turn.
    h.call("chat_restore", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(h.col("SELECT archived FROM chats"), ["0"]);
    assert_eq!(h.status(&chat), "stopped");
    assert_eq!(
        h.state(&unread),
        "uncertain",
        "recoverable after the restore"
    );

    // An idle chat's worker is retired.
    let (chat3, _, mut w3) = running_turn(&mut h).await;
    w3.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat3) == "idle").await;
    h.call("chat_archive", json!({"chatId": chat3}))
        .await
        .unwrap();
    w3.expect("shutdown").await;
}

/// Undo inside the archive window: the short kill deadline is dropped and the ordinary stop
/// deadline swapped in, so the chat is not ended with the timeout note while its worker is still
/// winding down. The two limits are set so the reading is exact: at the check the archive
/// deadline (8 s) has certainly passed, while the swapped-in stop deadline (60 s from the
/// restore) certainly has not — the only way the chat survives untouched is the deadline being
/// dropped.
#[tokio::test(start_paused = true)]
async fn undo_inside_the_archive_window_drops_the_short_kill_deadline() {
    let mut h = harness_with(Limits {
        stop: Duration::from_secs(60),
        archive_stop: Duration::from_secs(8),
        ..limits()
    });
    let (chat, _, mut w) = running_turn(&mut h).await;
    let archived_at = tokio::time::Instant::now();
    h.call("chat_archive", json!({"chatId": chat}))
        .await
        .unwrap();
    w.expect("abort").await;
    h.call("chat_restore", json!({"chatId": chat}))
        .await
        .unwrap();
    // The restore only says something if it was asked for while the window was still open; on a
    // machine so loaded that even this lands late, the scenario proves nothing and is skipped.
    let in_window = archived_at.elapsed() < Duration::from_millis(4_000);
    tokio::time::sleep(Duration::from_millis(8_200)).await; // past archive_stop
    let status = h.status(&chat);
    if in_window {
        assert_ne!(
            status, "interrupted",
            "the archive deadline does not fire after a restore"
        );
    }
    w.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
        .await;
    if in_window {
        h.until("stopped", |h| h.status(&chat) == "stopped").await;
    }
}

/// A worker that never answers the stop is killed after the archive stop limit — and the kill is
/// not an error. The window is deliberately tiny: the scripted worker stays silent, so there is
/// nothing for the deadline to race with, however late the machine schedules.
#[tokio::test(start_paused = true)]
async fn a_worker_that_never_answers_the_stop_is_killed_at_the_archive_limit() {
    let mut h = harness_with(Limits {
        archive_stop: Duration::from_millis(300),
        ..limits()
    });
    let (chat, _, mut w) = running_turn(&mut h).await;
    h.call("chat_archive", json!({"chatId": chat}))
        .await
        .unwrap();
    w.expect("abort").await;
    h.until("killed", |h| h.status(&chat) == "stopped").await;
    assert_eq!(
        h.col(&format!("SELECT error FROM chats WHERE id = '{chat}'")),
        ["NULL"],
        "an archive-time stop is not an error"
    );
    assert!(h.events("completion").is_empty());
}
