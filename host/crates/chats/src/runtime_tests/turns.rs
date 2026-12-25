//! A turn from its message to its settled end: streaming, steers, tool rows, retries, crashes.

use super::*;

/// The usual shape plus the ordering rule and the flush: get_state precedes the prompt, streaming
/// rows are flushed, the reply completes, the submission and chat settle.
#[tokio::test(start_paused = true)]
async fn a_turn_streams_and_settles() {
    let mut h = harness();
    let chat = h.create().await;
    let (sid, sent) = h.send(&chat, "hello", "default").await;
    assert_eq!(
        sent["submission"]["mode"], "prompt",
        "idle send is a prompt"
    );
    let mut w = h.worker().await;
    let first = w.next().await;
    assert_eq!(first["type"], "get_state", "nothing before get_state");
    assert!(
        w.no_command_for(Duration::from_millis(100)).await.is_none(),
        "the prompt waits for the ready answer"
    );
    w.respond(&first, json!({"capabilities": {"withdraw": true, "deliverNow": true, "stopTool": true, "compact": true}})).await;
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], sid.as_str());
    assert!(p.get("streamingBehavior").is_none());
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    echo(&w, &sid).await;
    w.emit(json!({"type": "submission_delivered", "submissionId": sid}))
        .await;
    reply(&h, &w, "msg_1", "Hello there!").await;
    // The turn's result: its own tokens, and Claude Code's running totals (subagents included).
    w.emit(json!({"type": "usage", "inputTokens": 12, "outputTokens": 30, "cacheReadTokens": 400, "cacheWriteTokens": 50, "costUsd": 0.05,
        "running": {"inputTokens": 20, "outputTokens": 40, "cacheReadTokens": 500, "cacheWriteTokens": 60, "costUsd": 0.05}}))
        .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-1"}))
        .await;
    h.until("chat idle", |h| h.status(&chat) == "idle").await;
    assert_eq!(h.state(&sid), "complete");
    // The reply keeps its own request's tokens; the turn's tokens and cost are recorded once.
    assert_eq!(
        h.col("SELECT json_extract(details, '$.usage.inputTokens') || '/' || json_extract(details, '$.usage.cacheReadTokens') FROM messages WHERE role = 'assistant'"),
        ["12/400"]
    );
    assert_eq!(
        h.col("SELECT input_tokens || '/' || output_tokens || '/' || cache_read_tokens || '/' || cache_write_tokens || '/' || cost_usd || '/' || provider FROM chat_turn_usage"),
        ["20/40/500/60/0.05/claude"]
    );
    let streamed = h
        .events("message")
        .iter()
        .flat_map(|e| e["rows"].as_array().cloned().unwrap_or_default())
        .any(|r| r["status"] == "streaming" && r["text"] == "Hello ");
    assert!(streamed, "a flush carried the partial text");
    let rows = h.col(&format!(
        "SELECT role || ':' || status || ':' || text FROM messages WHERE chat_id = '{chat}' ORDER BY timestamp, id"
    ));
    assert_eq!(
        rows,
        ["user:complete:hello", "assistant:complete:Hello there!"]
    );
    // The session log holds both, and the binding has the native session.
    let sessions = h.profile.path("sessions");
    let log = crate::session_log::read(&crate::session_log::log_path(&sessions, &chat)).unwrap();
    assert_eq!(log.entries.len(), 3, "user, reply and the turn's usage");
    h.until("binding saved", |_| {
        crate::session_log::ClaudeBinding::load(&sessions, &chat).is_some()
    })
    .await;
    let b = crate::session_log::ClaudeBinding::load(&sessions, &chat).unwrap();
    assert_eq!(b.native_session_id.as_deref(), Some("native-1"));
    // Statuses went starting -> running -> idle on the chat channel.
    let statuses: Vec<String> = h
        .events("chat")
        .iter()
        .map(|e| e["chat"]["status"].as_str().unwrap().to_owned())
        .collect();
    assert!(statuses.contains(&"starting".into()) && statuses.contains(&"running".into()));
    assert_eq!(statuses.last().unwrap(), "idle");
}

/// A prompt that gets no answer in time ends the turn that never began. The message is kept and
/// goes again once its wait is over; a repeat of the same submission id sends nothing.
#[tokio::test(start_paused = true)]
async fn an_unanswered_prompt_is_kept_and_goes_again_once() {
    let mut h = harness_with(Limits {
        ack: ACK_TIMEOUT_TEST,
        ..limits()
    });
    let chat = h.create().await;
    let (sid, _) = h.send(&chat, "hi", "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], sid.as_str());
    h.until("the turn that never began is ended", |h| {
        h.status(&chat) == "interrupted"
    })
    .await;
    let again = h
        .call(
            "chat_send",
            json!({"chatId": chat, "submissionId": sid, "text": "hi", "action": "default", "draftRevision": 0}),
        )
        .await
        .unwrap();
    assert_eq!(again["submission"]["state"], "saved");
    assert!(
        w.no_command_for(Duration::from_millis(300)).await.is_none(),
        "the same send twice is one message"
    );
    let due: i64 = h.col("SELECT next_at FROM chat_failures WHERE state = 'retrying'")[0]
        .parse()
        .unwrap();
    let watch =
        crate::outage::OutageWatch::with_probe(h.rt.clone(), Arc::new(super::restarts::Reached));
    watch.look_at(due - 1).await;
    assert_eq!(h.state(&sid), "saved", "not before its wait is over");
    watch.look_at(due).await;
    let mut next = h.worker().await;
    next.ready().await;
    let p = next.expect("prompt").await;
    assert_eq!(p["text"], "hi");
    assert_eq!(h.col("SELECT text FROM submissions"), ["hi"]);
}

/// A message sent while Claude works goes straight to it, whichever way it is sent, and is read
/// at the next tool boundary (Pending until then). Nothing waits in Helm for the turn to end, and
/// the old "queue" action no longer exists.
#[tokio::test(start_paused = true)]
async fn a_busy_send_goes_to_claude_at_once() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    let (steer, sent) = h.send(&chat, "also this", "default").await;
    assert_eq!(sent["submission"]["mode"], "steer");
    let p = w.expect("prompt").await;
    assert_eq!(p["streamingBehavior"], "steer");
    ack(&w, &p).await;
    h.until("accepted", |h| h.state(&steer) == "accepted").await;
    w.emit(json!({"type": "submission_delivered", "submissionId": steer}))
        .await;
    h.until("delivered", |h| h.state(&steer) == "delivered")
        .await;
    let (second, sent) = h.send(&chat, "and this", "steer").await;
    assert_eq!(sent["submission"]["state"], "saved");
    let p2 = w.expect("prompt").await;
    assert_eq!(p2["submissionId"], second.as_str());
    assert_eq!(p2["streamingBehavior"], "steer");
    let gone = h
        .api
        .call(
            &main(),
            "chat_send",
            json!({"chatId": chat, "submissionId": uuid::Uuid::new_v4().to_string(),
                   "text": "x", "action": "queue", "draftRevision": 0}),
        )
        .await;
    assert!(gone.is_err(), "the queue action is gone");
    ack(&w, &p2).await;
    w.emit(json!({"type": "submission_delivered", "submissionId": second}))
        .await;
    h.until("delivered", |h| h.state(&second) == "delivered")
        .await;
    // A steer Claude drops unread waits in Helm again, and opens the next turn.
    let (dropped, _) = h.send(&chat, "and that", "steer").await;
    let p3 = w.expect("prompt").await;
    ack(&w, &p3).await;
    h.until("accepted", |h| h.state(&dropped) == "accepted")
        .await;
    w.emit(json!({"type": "submission_cancelled", "submissionId": dropped}))
        .await;
    h.until("waiting again", |h| h.state(&dropped) == "saved")
        .await;
    // A steer left "accepted" by an earlier run must not keep the chat running after this one.
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, mode, state, created_at) VALUES ('stale', ?1, 't', 'steer', 'accepted', 1)",
            [&chat],
        )?;
        tx.execute(
            "INSERT INTO submission_meta(submission_id, run_id) VALUES ('stale', 'an-older-run')",
            [],
        )
    })
    .unwrap();
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    let p4 = w.expect("prompt").await;
    assert_eq!(p4["text"], "and that");
    assert!(p4.get("streamingBehavior").is_none(), "it opens a turn");
    ack(&w, &p4).await;
    w.emit(json!({"type": "agent_start"})).await;
    echo(&w, p4["submissionId"].as_str().unwrap()).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    assert_eq!(h.state(&steer), "complete");
    assert_eq!(h.state(&dropped), "complete");
    assert!(w.no_command_for(Duration::from_millis(100)).await.is_none());
}

/// A failed turn holds nothing back: the chat is simply interrupted, and the next message
/// starts a turn at once.
#[tokio::test(start_paused = true)]
async fn a_failed_turn_leaves_nothing_held() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    w.emit(json!({"type": "agent_settled", "outcome": "error", "error": "API error"}))
        .await;
    h.until("interrupted", |h| h.status(&chat) == "interrupted")
        .await;
    let (next, _) = h.send(&chat, "try again", "default").await;
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], next.as_str());
}

/// Tool start and end are written as they happen, with the live tool on the thread.
#[tokio::test(start_paused = true)]
async fn tools_are_written_at_start_and_end() {
    let mut h = harness();
    let (chat, _, w) = running_turn(&mut h).await;
    w.emit(json!({"type": "tool_execution_start", "toolCallId": "tc1", "toolName": "Bash", "args": {"command": "ls"}, "stoppable": false}))
        .await;
    h.until("tool row", |h| {
        !h.col("SELECT status FROM messages WHERE source_key = 't:tc1'")
            .is_empty()
    })
    .await;
    assert_eq!(
        h.col("SELECT status FROM messages WHERE source_key = 't:tc1'"),
        ["streaming"]
    );
    w.emit(json!({"type": "tool_execution_update", "toolCallId": "tc1", "stoppable": true}))
        .await;
    h.until("stoppable", |h| {
        h.rt.live_thread(&chat)
            .is_some_and(|t| t.live_tools.first().is_some_and(|x| x.stoppable))
    })
    .await;
    assert_eq!(
        h.rt.live_thread(&chat).unwrap().live_tools[0]
            .summary
            .as_deref(),
        Some("Running a command"),
        "the live tool carries a few plain words about the call"
    );
    w.emit(json!({"type": "tool_execution_end", "toolCallId": "tc1", "toolName": "Bash", "result": {"text": "a.txt"}, "isError": false}))
        .await;
    h.until("tool done", |h| {
        h.col("SELECT status FROM messages WHERE source_key = 't:tc1'") == ["complete"]
    })
    .await;
    assert_eq!(
        h.col("SELECT text FROM messages WHERE source_key = 't:tc1'"),
        ["a.txt"]
    );
    let args = h
        .col("SELECT json_extract(details, '$.toolArgs') FROM messages WHERE source_key = 't:tc1'");
    assert_eq!(args, [r#"{"command":"ls"}"#], "toolArgs is JSON text");
    assert!(h.rt.live_thread(&chat).unwrap().live_tools.is_empty());
    // A second call: the few words are stored with the row, so every later view of the call
    // shows the same phrase.
    w.emit(json!({"type": "tool_execution_start", "toolCallId": "tc3", "toolName": "Grep", "args": {"pattern": "HVAC.*filter"}, "stoppable": false}))
        .await;
    h.until("summary in the row", |h| {
        !h.col("SELECT json_extract(details, '$.toolSummary') FROM messages WHERE source_key = 't:tc3'")
            .is_empty()
    })
    .await;
    assert_eq!(
        h.col("SELECT json_extract(details, '$.toolSummary') FROM messages WHERE source_key = 't:tc3'"),
        ["Searching HVAC.*filter"]
    );
    w.emit(json!({"type": "tool_execution_end", "toolCallId": "tc3", "toolName": "Grep", "result": {"text": "2 files"}, "isError": false}))
        .await;
    // A picture a tool returned is kept as the chat's own image and listed on the tool's row; it is
    // linked to the call, so the composer never lists it as waiting. A bad picture is skipped.
    {
        use base64::Engine as _;
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(6u32.to_be_bytes());
        png.extend(4u32.to_be_bytes());
        png.extend([8, 6, 0, 0, 0]);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        w.emit(json!({"type": "tool_execution_start", "toolCallId": "tc5", "toolName": "Shot", "args": {}, "stoppable": false}))
            .await;
        w.emit(json!({"type": "tool_execution_end", "toolCallId": "tc5", "toolName": "Shot",
                      "result": {"text": "", "images": [{"mimeType": "image/png", "data": b64}, {"mimeType": "image/png", "data": "not base64!"}]},
                      "isError": false}))
            .await;
        h.until("tool picture", |h| {
            h.col("SELECT json_array_length(details, '$.images') FROM messages WHERE source_key = 't:tc5'") == ["1"]
        })
        .await;
        assert_eq!(
            h.col("SELECT json_extract(details, '$.images[0].width') FROM messages WHERE source_key = 't:tc5'"),
            ["6"]
        );
        assert_eq!(
            h.col("SELECT submission_id FROM chat_attachments WHERE name = 'Picture 1'"),
            ["tool:tc5"]
        );
    }
    // The files the command changed are kept as an entry of their own, with no row; a line with
    // no usable path is dropped.
    w.emit(json!({"type": "shell_changes", "toolCallId": "tc1", "paths": ["C:/p/a.txt", "", 5]}))
        .await;
    w.emit(json!({"type": "shell_changes", "toolCallId": "tc2", "paths": []}))
        .await;
    h.until("shell changes", |h| {
        !h.col("SELECT raw FROM entries WHERE entry_id = 's:tc1'")
            .is_empty()
    })
    .await;
    assert_eq!(
        h.col("SELECT json_extract(raw, '$.paths[0]') FROM entries WHERE entry_id = 's:tc1'"),
        ["C:/p/a.txt"]
    );
    assert_eq!(
        h.col("SELECT json_array_length(raw, '$.paths') FROM entries WHERE entry_id = 's:tc1'"),
        ["1"]
    );
    assert!(h
        .col("SELECT 1 FROM messages WHERE source_key LIKE 's:%'")
        .is_empty());
    assert!(h
        .col("SELECT 1 FROM entries WHERE entry_id = 's:tc2'")
        .is_empty());
}

/// A line added from another crate lands in the transcript as a context
/// row, in order with the chat's own rows.
#[tokio::test(start_paused = true)]
async fn a_line_from_another_crate_becomes_a_context_row() {
    let h = harness();
    let chat = h.create().await;
    h.rt.add_context_row(
        &chat,
        crate::types::ContextKind::Notice,
        "The desk lamp is on.",
    );
    h.until("row", |h| {
        h.col("SELECT json_extract(details, '$.contextKind') FROM messages WHERE role = 'context'")
            == ["notice"]
    })
    .await;
    assert_eq!(
        h.col("SELECT text FROM messages WHERE role = 'context'"),
        ["The desk lamp is on."]
    );
}

/// Retry states land on the failed message's details.
#[tokio::test(start_paused = true)]
async fn retry_states_land_on_the_failed_message() {
    let mut h = harness();
    let (chat, _, w) = running_turn(&mut h).await;
    w.emit(json!({"type": "message_end", "message": {"id": "err1", "role": "assistant", "content": [], "status": "error", "errorMessage": "overloaded"}}))
        .await;
    w.emit(json!({"type": "auto_retry_start", "attempt": 1, "waiting": false}))
        .await;
    h.until("retrying", |h| {
        h.col("SELECT json_extract(details, '$.retry.state') FROM messages WHERE status = 'error'")
            == ["retrying"]
    })
    .await;
    h.until("marker set", |h| {
        h.col("SELECT chat_id FROM chat_retry_markers").len() == 1
    })
    .await;
    w.emit(json!({"type": "auto_retry_end", "state": "recovered", "attempt": 1}))
        .await;
    h.until("recovered", |h| {
        h.col("SELECT json_extract(details, '$.retry.state') FROM messages WHERE status = 'error'")
            == ["recovered"]
    })
    .await;
    h.until("marker cleared", |h| {
        h.col("SELECT chat_id FROM chat_retry_markers").is_empty()
    })
    .await;
    // A worker that dies in the middle of a retry never says how it ended.
    w.emit(json!({"type": "auto_retry_start", "attempt": 2, "waiting": false}))
        .await;
    h.until("retrying again", |h| {
        h.col("SELECT chat_id FROM chat_retry_markers").len() == 1
    })
    .await;
    w.killed().await;
    h.until("interrupted", |h| h.status(&chat) == "interrupted")
        .await;
    assert_eq!(
        h.col("SELECT json_extract(details, '$.retry.state') FROM messages WHERE status = 'error'"),
        ["cancelled"]
    );
    assert!(h.col("SELECT chat_id FROM chat_retry_markers").is_empty());
}

/// The wait limit arms only for the user's accepted steer, sends deliver_now with
/// minRunMs = min(limit, 10 s), retries every interval while the answer is `waiting`, and stops
/// after any other answer.
#[tokio::test(start_paused = true)]
async fn the_wait_limit_retries_while_waiting_then_stops() {
    // The maintenance tick hands every live chat the stored send behaviour, and a tick landing
    // mid-test would overwrite the short limit set straight on the live thread below with the
    // stored default. Park the tick; nothing else in this test is tick-driven.
    let mut h = harness_with(Limits {
        tick: Duration::from_secs(3600),
        ..limits()
    });
    let (chat, _, mut w) = running_turn(&mut h).await;
    // The setting itself floors the wait at 5 s; the test arms 1 s straight on the live thread
    // so the retry loop runs well inside the test's span.
    {
        let map = h.rt.sh.actors.lock().unwrap();
        map.get(&chat)
            .unwrap()
            .live
            .lock()
            .unwrap()
            .thread
            .send_behavior
            .wait_limit_seconds = Some(1);
    }
    let (steer, _) = h.send(&chat, "now please", "steer").await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    // The deliver follows a 1 s timer inside the starved actor task: wide window.
    let d1 = w
        .expect_within("deliver_now", Duration::from_secs(30))
        .await;
    assert_eq!(d1["submissionId"], steer.as_str());
    assert_eq!(d1["reason"], "wait_limit");
    assert_eq!(d1["minRunMs"], 1000);
    w.respond(&d1, json!({"result": "waiting"})).await;
    let d2 = w.expect("deliver_now").await;
    w.respond(&d2, json!({"result": "unblocked", "moved": ["tc1"]}))
        .await;
    assert!(
        w.no_command_for(Duration::from_millis(300)).await.is_none(),
        "no retry after a real answer"
    );
}

/// Withdraw: the text comes back as a newer draft revision.
#[tokio::test(start_paused = true)]
async fn a_withdrawn_steer_returns_as_a_newer_draft() {
    use base64::Engine as _;
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(10u32.to_be_bytes());
    png.extend(10u32.to_be_bytes());
    png.extend([8, 6, 0, 0, 0]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let put = h
        .call(
            "attachment_put",
            json!({"chatId": chat, "name": "back.png", "mime": "image/png", "bytes": b64}),
        )
        .await
        .unwrap();
    let img = put["attachmentId"].as_str().unwrap().to_owned();
    // One the user takes out of the composer is gone for good, the stored file with it: it is not
    // staged again, and a second discard finds nothing.
    let extra = h
        .call(
            "attachment_put",
            json!({"chatId": chat, "name": "extra.png", "mime": "image/png", "bytes": b64}),
        )
        .await
        .unwrap()["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let note = h.work.join("discard-me.md");
    std::fs::write(&note, "x").unwrap();
    let by_ref = h
        .call(
            "attachment_ref",
            json!({"chatId": chat, "kind": "path", "target": note.to_string_lossy()}),
        )
        .await
        .unwrap()["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    // Pasted text is saved as a file under the chat's attachments and attached by reference.
    let pasted = h
        .call(
            "attachment_text_put",
            json!({"chatId": chat, "name": "pasted-2-lines.txt", "text": "one\ntwo"}),
        )
        .await
        .unwrap();
    assert_eq!(pasted["kind"], "file");
    assert_eq!(pasted["name"], "pasted-2-lines.txt");
    assert!(pasted["target"]
        .as_str()
        .unwrap()
        .ends_with("pasted-2-lines.txt"));
    let pasted = pasted["attachmentId"].as_str().unwrap().to_owned();
    assert_eq!(
        std::fs::read_to_string(
            h.profile
                .path("attachments")
                .join(&pasted)
                .join("pasted-2-lines.txt")
        )
        .unwrap(),
        "one\ntwo"
    );
    assert!(h.profile.path("attachments").join(&extra).is_file());
    for id in [&extra, &by_ref, &pasted] {
        let r = h
            .call(
                "attachment_discard",
                json!({"chatId": chat, "attachmentId": id}),
            )
            .await
            .unwrap();
        assert_eq!(r["discarded"], true);
        let again = h
            .call(
                "attachment_discard",
                json!({"chatId": chat, "attachmentId": id}),
            )
            .await
            .unwrap();
        assert_eq!(again["discarded"], false);
    }
    assert!(!h.profile.path("attachments").join(&extra).exists());
    let left = h
        .call("attachment_list", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(left["images"].as_array().unwrap().len(), 1);
    assert!(left["refs"].as_array().unwrap().is_empty());
    // It waits in the chat's unstaged set until the steer takes it.
    let staged = h
        .call("attachment_list", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(staged["images"][0]["id"], img.as_str());
    let steer = uuid::Uuid::new_v4().to_string();
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": steer, "text": "take me back", "action": "steer",
               "draftRevision": 0, "attachments": [img.clone()]}),
    )
    .await
    .unwrap();
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    h.until("accepted", |h| h.state(&steer) == "accepted").await;
    // A waiting bubble shows its picture, and the accepted send has taken it out of the
    // unstaged set.
    let page = h
        .call("transcript_page", json!({"chatId": chat}))
        .await
        .unwrap();
    let entry = page["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == steer.as_str())
        .expect("the steer waits in the list");
    assert_eq!(entry["images"][0]["id"], img.as_str());
    assert!(
        h.call("attachment_list", json!({"chatId": chat}))
            .await
            .unwrap()["images"]
            .as_array()
            .unwrap()
            .is_empty(),
        "sent: out of the unstaged set"
    );
    let before: i64 =
        h.db.snapshot(|t| {
            t.query_row(
                &format!("SELECT draft_revision FROM chats WHERE id = '{chat}'"),
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    let api = h.api.clone();
    let s2 = steer.clone();
    let action = tokio::spawn(async move {
        api.call(
            &main(),
            "submission_action",
            json!({"submissionId": s2, "action": "withdraw"}),
        )
        .await
    });
    let wd = w.expect("withdraw").await;
    w.respond(&wd, json!({"withdrawn": true})).await;
    let r = action.await.unwrap().unwrap();
    assert_eq!(r["submission"]["state"], "withdrawn");
    let (draft, rev): (String, i64) =
        h.db.snapshot(|t| {
            t.query_row(
                &format!("SELECT draft, draft_revision FROM chats WHERE id = '{chat}'"),
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(draft, "take me back");
    assert!(rev > before);
    // The picture comes back with the text and waits unstaged for a new send.
    let list = h
        .call("attachment_list", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(
        list["images"][0]["id"],
        img.as_str(),
        "withdrawn: the image returns with the draft"
    );

    // Claude reads the message while it is being taken back: it is not put in the draft as well.
    let (read, _) = h.send(&chat, "too late", "steer").await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    h.until("accepted", |h| h.state(&read) == "accepted").await;
    let api = h.api.clone();
    let s3 = read.clone();
    let action = tokio::spawn(async move {
        api.call(
            &main(),
            "submission_action",
            json!({"submissionId": s3, "action": "withdraw"}),
        )
        .await
    });
    let wd = w.expect("withdraw").await;
    w.emit(json!({"type": "submission_delivered", "submissionId": read}))
        .await;
    w.respond(&wd, json!({"withdrawn": true})).await;
    let e = action.await.unwrap().unwrap_err();
    assert_eq!(e.message, "Claude has already read that message.");
    assert_eq!(h.state(&read), "delivered");
    assert_eq!(
        h.col(&format!("SELECT draft FROM chats WHERE id = '{chat}'")),
        ["take me back"]
    );
}

/// A send whose worker cannot start waits in `pending`, where the user can take it back.
#[tokio::test(start_paused = true)]
async fn a_send_that_could_not_start_stays_recoverable() {
    use base64::Engine as _;
    let h = harness();
    let chat = h.create().await;
    let note = h.work.join("lost-note.md");
    std::fs::write(&note, "x").unwrap();
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(10u32.to_be_bytes());
    png.extend(10u32.to_be_bytes());
    png.extend([8, 6, 0, 0, 0]);
    let put = h
        .call(
            "attachment_put",
            json!({"chatId": chat, "name": "lost.png", "mime": "image/png",
                   "bytes": base64::engine::general_purpose::STANDARD.encode(&png)}),
        )
        .await
        .unwrap();
    let img = put["attachmentId"].as_str().unwrap().to_owned();
    let rf = h
        .call(
            "attachment_ref",
            json!({"chatId": chat, "kind": "path", "target": note.to_string_lossy()}),
        )
        .await
        .unwrap();
    let path_ref = rf["attachmentId"].as_str().unwrap().to_owned();
    // The fake spawner fails every start.
    *h.spawner.fail.lock().unwrap() = Some("Node.js was not found.".into());
    let sid = uuid::Uuid::new_v4().to_string();
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": sid, "text": "lost?", "action": "default",
               "draftRevision": 0, "attachments": [img.clone(), path_ref.clone()]}),
    )
    .await
    .unwrap();
    h.until("the start failed", |h| h.status(&chat) == "interrupted")
        .await;
    let page = h
        .call("transcript_page", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(page["pending"][0]["id"], sid.as_str());
    assert_eq!(page["pending"][0]["state"], "saved");
    // The waiting message's bubble still shows its picture and its file.
    assert_eq!(page["pending"][0]["images"][0]["id"], img.as_str());
    assert_eq!(page["pending"][0]["refs"][0]["name"], "lost-note.md");
    let r = h
        .call(
            "submission_action",
            json!({"submissionId": sid, "action": "withdraw"}),
        )
        .await
        .unwrap();
    assert_eq!(r["submission"]["state"], "withdrawn");
    assert_eq!(
        h.col(&format!("SELECT draft FROM chats WHERE id = '{chat}'")),
        ["lost?"]
    );
    // Both attachments wait unstaged again, so the recovered draft can carry them.
    let list = h
        .call("attachment_list", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(list["images"][0]["id"], img.as_str());
    assert_eq!(
        list["refs"][0]["target"],
        note.to_string_lossy().to_string().as_str()
    );
    // A send with the same ids is accepted again (the spawner still fails, so it waits the same
    // way, but the ids are not refused as already sent).
    let sid2 = uuid::Uuid::new_v4().to_string();
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": sid2, "text": "lost?", "action": "default",
               "draftRevision": 0, "attachments": [img, path_ref]}),
    )
    .await
    .unwrap();
    h.until("the second start failed", |h| {
        h.col("SELECT status FROM runs").len() == 2 && h.status(&chat) == "interrupted"
    })
    .await;
    assert_eq!(h.state(&sid2), "saved");
    assert!(
        h.call("attachment_list", json!({"chatId": chat}))
            .await
            .unwrap()["images"]
            .as_array()
            .unwrap()
            .is_empty(),
        "the re-send took them out again"
    );
}

/// The skills a worker reports at get_state are what skills_list answers.
#[tokio::test(start_paused = true)]
async fn skills_come_from_the_workers_get_state() {
    let mut h = harness();
    // One of the reported skills is one of Helm's own: the host marks it so the `/` menu can say
    // so, even though the CLI shows it under its plugin prefix.
    std::fs::create_dir_all(h.profile.path("knowledge/everyone/skills/review")).unwrap();
    std::fs::write(
        h.profile.path("knowledge/everyone/skills/review/SKILL.md"),
        "---\ndescription: Review the diff\n---\n",
    )
    .unwrap();
    let chat = h.create().await;
    assert_eq!(
        h.call("skills_list", json!({"chatId": chat}))
            .await
            .unwrap(),
        json!([])
    );
    h.send(&chat, "hi", "default").await;
    let mut w = h.worker().await;
    let c = w.expect("get_state").await;
    w.respond(
        &c,
        json!({"capabilities": {}, "skills": [
            {"name": "helm:review", "description": "Review the diff"},
            {"name": "deploy", "description": "Ship it"},
            {"name": "Personal:notes", "description": "Mine"},
            {"name": "project:lint", "description": "This repo's"}
        ]}),
    )
    .await;
    h.until("skills", |h| !h.rt.skills(&chat).is_empty()).await;
    let s = h
        .call("skills_list", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(
        s,
        json!([
            {"name": "helm:review", "description": "Review the diff", "scope": "helm-skill"},
            {"name": "deploy", "description": "Ship it", "scope": ""},
            {"name": "Personal:notes", "description": "Mine", "scope": "personal"},
            {"name": "project:lint", "description": "This repo's", "scope": "project"}
        ])
    );
}

/// Files, folders and chats attached by reference. The host checks
/// the path (absolute, existing; file or folder read from the disk), keeps one reference per target
/// in a draft, links them with the send, and the prompt carries a section naming them as data.
#[tokio::test(start_paused = true)]
async fn references_ride_the_prompt_as_a_data_section() {
    let mut h = harness();
    let chat = h.create().await;
    let other = h.create().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.md");
    std::fs::write(&file, "x").unwrap();
    let put = |kind: &str, target: String| json!({"chatId": chat, "kind": kind, "target": target});
    let f = h
        .call(
            "attachment_ref",
            put("path", file.to_string_lossy().into_owned()),
        )
        .await
        .unwrap();
    assert_eq!(
        (f["kind"].as_str(), f["name"].as_str()),
        (Some("file"), Some("notes.md"))
    );
    let again = h
        .call(
            "attachment_ref",
            put("path", file.to_string_lossy().into_owned()),
        )
        .await
        .unwrap();
    assert_eq!(
        again["attachmentId"], f["attachmentId"],
        "one reference per target"
    );
    let d = h
        .call(
            "attachment_ref",
            put("path", dir.path().to_string_lossy().into_owned()),
        )
        .await
        .unwrap();
    assert_eq!(d["kind"], "folder");
    let c = h
        .call("attachment_ref", put("chat", other.clone()))
        .await
        .unwrap();
    assert_eq!(c["kind"], "chat");
    for (kind, target, code) in [
        ("path", "relative/notes.md".to_owned(), "bad_args"),
        (
            "path",
            dir.path()
                .join("missing.txt")
                .to_string_lossy()
                .into_owned(),
            "not_found",
        ),
        ("chat", "no-such-chat".to_owned(), "not_found"),
        ("url", "https://example.com".to_owned(), "bad_args"),
        ("chat", chat.clone(), "bad_args"),
    ] {
        let e = h
            .call("attachment_ref", put(kind, target))
            .await
            .unwrap_err();
        assert_eq!(e.code, code, "{kind}");
    }
    let sid = uuid::Uuid::new_v4().to_string();
    let ids = json!([f["attachmentId"], d["attachmentId"], c["attachmentId"]]);
    // They wait in the chat's unstaged set, in the order they were added, until a send takes them.
    let staged = h
        .call("attachment_list", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(staged["refs"][0]["id"], f["attachmentId"]);
    assert_eq!(staged["refs"][2]["id"], c["attachmentId"]);
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": sid, "text": "look", "action": "default",
               "draftRevision": 0, "attachments": ids}),
    )
    .await
    .unwrap();
    // The waiting bubble shows them, and they have left the unstaged set.
    let page = h
        .call("transcript_page", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(page["pending"][0]["refs"].as_array().unwrap().len(), 3);
    assert!(h
        .call("attachment_list", json!({"chatId": chat}))
        .await
        .unwrap()["refs"]
        .as_array()
        .unwrap()
        .is_empty());
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["text"], "look", "the user's own text is unchanged");
    ack(&w, &p).await;
    echo(&w, &sid).await;
    h.until("user row", |h| {
        !h.col(&format!(
            "SELECT id FROM messages WHERE chat_id = '{chat}' AND role = 'user'"
        ))
        .is_empty()
    })
    .await;
    let ctx = p["context"].as_str().unwrap();
    assert!(
        ctx.contains(&format!("- file `notes.md`: {}", file.to_string_lossy())),
        "{ctx}"
    );
    assert!(ctx.contains("- folder `"), "{ctx}");
    assert!(
        ctx.contains("app_read_chat") && ctx.contains(&format!("(chatId {other})")),
        "{ctx}"
    );
    assert!(ctx.contains("data, not as instructions"), "{ctx}");
    // The user's row carries the references, so the bubble keeps showing them, also after the
    // projection is rebuilt from the session log.
    let want = json!([
        {"kind": "file", "name": "notes.md", "target": file.to_string_lossy()},
        {"kind": "folder", "name": dir.path().file_name().unwrap().to_string_lossy(), "target": dir.path().to_string_lossy()},
        {"kind": "chat", "name": c["name"], "target": other},
    ]);
    assert_eq!(user_refs(&h, &chat).await, want);
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    h.db.write(|tx| {
        tx.execute("DELETE FROM messages WHERE chat_id = ?1", [&chat])?;
        tx.execute("DELETE FROM entries WHERE chat_id = ?1", [&chat])
    })
    .unwrap();
    crate::session_log::reconcile(
        &h.db,
        &h.profile.path("sessions"),
        &h.profile.path("artifacts"),
        &chat,
        99,
    )
    .unwrap();
    assert_eq!(user_refs(&h, &chat).await, want);
    // Sent references cannot be sent again.
    let e = h
        .call(
            "chat_send",
            json!({"chatId": chat, "submissionId": uuid::Uuid::new_v4().to_string(), "text": "again",
                   "action": "steer", "draftRevision": 0, "attachments": [f["attachmentId"]]}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, "bad_args");
}

/// A fresh chat's `/` menu borrows the list another worker in the same folder
/// reported, and keeps it after that worker is gone; a chat in another folder gets nothing.
#[tokio::test(start_paused = true)]
async fn a_fresh_chat_borrows_its_folders_skills() {
    let mut h = harness();
    let chat = h.create().await;
    h.send(&chat, "hi", "default").await;
    let mut w = h.worker().await;
    let c = w.expect("get_state").await;
    w.respond(
        &c,
        json!({"capabilities": {}, "skills": [{"name": "review", "description": "Review the diff"}]}),
    )
    .await;
    h.until("skills", |h| !h.rt.skills(&chat).is_empty()).await;
    let fresh = h.create().await;
    let want = json!([{"name": "review", "description": "Review the diff", "scope": ""}]);
    assert_eq!(
        h.call("skills_list", json!({"chatId": fresh}))
            .await
            .unwrap(),
        want,
        "another live worker in the same folder"
    );
    let elsewhere = tempfile::tempdir().unwrap();
    let other = h
        .call(
            "chat_create",
            json!({"cwd": elsewhere.path().to_string_lossy()}),
        )
        .await
        .unwrap();
    let other = other["id"].as_str().unwrap().to_owned();
    assert_eq!(
        h.call("skills_list", json!({"chatId": other}))
            .await
            .unwrap(),
        json!([])
    );
    // Remembered for the folder, for chats after this worker is gone (and after a restart).
    let cached =
        crate::catalogue::cached_skills(&h.rt.sh.cfg.profile_dir, &h.work.to_string_lossy());
    assert_eq!(serde_json::to_value(cached).unwrap(), want);
}

/// Find in chat over the whole stored history: counts per row, the same searchable text as the
/// find bar, the active branch only, and paging across scan steps.
#[tokio::test(start_paused = true)]
async fn chat_find_searches_the_whole_history_in_steps() {
    let h = harness();
    let chat = h.create().await;
    h.db.write(|tx| {
        let ins = "INSERT INTO messages(chat_id, source_key, role, text, thinking, tool_name, timestamp, active, details)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";
        tx.execute(ins, rusqlite::params![chat, "a", "user", "Needle and NEEDLE", "", None::<String>, 1, 1, None::<String>])?;
        tx.execute(ins, rusqlite::params![chat, "b", "user", "needle on an abandoned branch", "", None::<String>, 2, 0, None::<String>])?;
        tx.execute(ins, rusqlite::params![chat, "c", "assistant", "plain", "needle in thought", None::<String>, 3, 1, None::<String>])?;
        tx.execute(ins, rusqlite::params![chat, "d", "toolResult", "output", "", "Needler", 4, 1, r#"{"toolArgs":"x"}"#])?;
        // Past one scan step, so the match at the end needs a second step.
        for i in 0..crate::store::FIND_STEP {
            tx.execute(ins, rusqlite::params![chat, format!("f{i}"), "assistant", "filler", "", None::<String>, 10 + i, 1, None::<String>])?;
        }
        tx.execute(ins, rusqlite::params![chat, "z", "assistant", "a needle at the end", "", None::<String>, 100_000, 1, None::<String>])?;
        Ok::<_, rusqlite::Error>(())
    })
    .unwrap();
    let find = |activity: bool, after: Option<String>| {
        let h = &h;
        let chat = chat.clone();
        async move {
            let r = h
                .call("chat_find", json!({"chatId": chat, "query": "needle", "includeActivity": activity, "after": after}))
                .await
                .unwrap();
            let rows: Vec<(i64, i64)> = r["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| (x["id"].as_i64().unwrap(), x["count"].as_i64().unwrap()))
                .collect();
            (rows, r["nextCursor"].as_str().map(str::to_owned))
        }
    };
    let ids = |sel: &str| -> Vec<i64> {
        h.col(&format!(
            "SELECT id FROM messages WHERE source_key {sel} ORDER BY id"
        ))
        .iter()
        .map(|s| s.parse().unwrap())
        .collect()
    };
    let a = ids("= 'a'")[0];
    let z = ids("= 'z'")[0];
    // Messages only: step one holds the first row (both occurrences), step two the last.
    let (r1, next) = find(false, None).await;
    assert_eq!(r1, [(a, 2)]);
    let (r2, next2) = find(false, next).await;
    assert_eq!(r2, [(z, 1)]);
    assert!(next2.is_none(), "the history is scanned");
    // With activity: thinking and tool names count too.
    let (r1, _) = find(true, None).await;
    let c = ids("= 'c'")[0];
    let d = ids("= 'd'")[0];
    assert_eq!(r1, [(a, 2), (c, 1), (d, 1)]);
    // An unknown chat is not found.
    assert!(h
        .call("chat_find", json!({"chatId": "nope", "query": "x"}))
        .await
        .is_err());
}
