//! Sends made by the app itself, and what rides along with a message.

use super::*;

/// A send from a button or a notification leaves the draft alone; a composer send clears it.
#[tokio::test(start_paused = true)]
async fn an_action_send_leaves_the_draft_untouched() {
    let h = harness();
    let chat = h.create().await;
    h.call(
        "draft_save",
        json!({"chatId": chat, "text": "half typed", "revision": 100}),
    )
    .await
    .unwrap();
    let send = |origin: &'static str| {
        let chat = chat.clone();
        let h = &h;
        async move {
            h.call(
                "chat_send",
                json!({"chatId": chat, "submissionId": uuid::Uuid::new_v4().to_string(),
                       "text": "Update", "action": "default", "draftRevision": 100, "origin": origin}),
            )
            .await
            .unwrap()
        }
    };
    let r = send("action").await;
    assert_eq!(
        r["chat"]["draft"], "half typed",
        "an action send never touches the draft"
    );
    let r = send("notification").await;
    assert_eq!(r["chat"]["draft"], "half typed");
    let r = send("page").await;
    assert_eq!(
        r["chat"]["draft"], "half typed",
        "a page send never touches the draft"
    );
    let r = send("composer").await;
    assert_eq!(
        r["chat"]["draft"], "",
        "a composer send clears the draft it sent"
    );
    let bad = h
        .call(
            "chat_send",
            json!({"chatId": chat, "submissionId": uuid::Uuid::new_v4().to_string(),
                   "text": "x", "action": "default", "draftRevision": 0, "origin": "robot"}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad.code, "bad_args");
}

/// A page's send stores the origin and its card words, so the transcript's page card survives a
/// reload; a plain send stores neither, a page's metadata on another origin is ignored, and a
/// send that carries a kind keeps it in both the waiting row and the transcript row, and a word
/// outside the closed set is refused.
#[tokio::test(start_paused = true)]
async fn a_page_send_keeps_its_origin_and_card_words() {
    let h = harness();
    let page = h.create().await;
    h.call(
        "chat_send",
        json!({"chatId": page, "submissionId": uuid::Uuid::new_v4().to_string(),
               "text": "Approve these five elements", "action": "default", "draftRevision": 0,
               "origin": "page", "pageTitle": "Approvals", "pageOverview": "- header\n- footer"}),
    )
    .await
    .unwrap();
    let other = h.create().await;
    h.call(
        "chat_send",
        json!({"chatId": other, "submissionId": uuid::Uuid::new_v4().to_string(),
               "text": "ignored card words", "action": "default", "draftRevision": 0,
               "origin": "action", "pageTitle": "No card here"}),
    )
    .await
    .unwrap();
    h.until("both sends wrote their user row", |h| {
        h.col("SELECT count(*) FROM messages WHERE role = 'user'")[0] == "2"
    })
    .await;
    let rows = h.col(
        "SELECT m.chat_id || '=' || COALESCE(json_extract(m.details, '$.origin'), 'typed')
           || '=' || COALESCE(json_extract(m.details, '$.pageTitle'), '-')
           || '=' || COALESCE(json_extract(m.details, '$.pageOverview'), '-')
         FROM messages m WHERE m.role = 'user' ORDER BY m.timestamp",
    );
    // The page row shows its card words, the action row shows none, and an unknown origin never
    // impersonates a page.
    let want = format!("{page}=page=Approvals=- header\n- footer");
    assert!(rows.contains(&want), "page card words: {rows:?}");
    assert!(
        rows.iter().any(|r| r == &format!("{other}=action=-=-")),
        "an action send keeps no card words: {rows:?}"
    );
    // The waiting list carries the same words while a send has no row yet.
    let held = h.create().await;
    h.call(
        "chat_send",
        json!({"chatId": held, "submissionId": "0f0f0f0f-0f0f-4f0f-8f0f-0f0f0f0f0f0f",
               "text": "queued page note", "action": "default", "draftRevision": 0,
               "origin": "page", "pageTitle": "Tracker", "pageOverview": "one line", "kind": "nudge"}),
    )
    .await
    .unwrap();
    let stored = h.col(
        "SELECT COALESCE(page_title, '-') || '/' || COALESCE(page_overview, '-') || '/' || COALESCE(kind, '-')
           FROM submission_meta WHERE submission_id = '0f0f0f0f-0f0f-4f0f-8f0f-0f0f0f0f0f0f'",
    );
    assert_eq!(stored, ["Tracker/one line/nudge"]);
    // A send that carries a kind keeps it on the transcript row too; a word outside the closed
    // set is refused at the door, never stored.
    let kinded = h.create().await;
    h.call(
        "chat_send",
        json!({"chatId": kinded, "submissionId": uuid::Uuid::new_v4().to_string(),
               "text": "steer now", "action": "default", "draftRevision": 0,
               "origin": "action", "kind": "steer"}),
    )
    .await
    .unwrap();
    let odd = h
        .call(
            "chat_send",
            json!({"chatId": kinded, "submissionId": uuid::Uuid::new_v4().to_string(),
                   "text": "odd kind", "action": "default", "draftRevision": 0,
                   "origin": "action", "kind": "telepathy"}),
        )
        .await
        .unwrap_err();
    assert_eq!(odd.code, "bad_args", "the kind set is closed at the op too");
    h.until("the kinded send wrote its user row", |h| {
        h.col(&format!(
            "SELECT count(*) FROM messages WHERE role = 'user' AND chat_id = '{kinded}'"
        ))[0]
            == "1"
    })
    .await;
    // (Counting only this chat: the queued page send above lands whenever its queue opens.)
    let kinds = h.col(&format!(
        "SELECT chat_id || '=' || COALESCE(json_extract(details, '$.kind'), '-')
               FROM messages WHERE role = 'user' AND chat_id = '{kinded}'"
    ));
    assert_eq!(
        kinds,
        [format!("{kinded}=steer")],
        "the kind reaches the row"
    );
}

struct Ctx(Mutex<Vec<(String, u64)>>);

impl crate::seams::SendContextBuilder for Ctx {
    fn build(
        &self,
        _tx: &rusqlite::Transaction<'_>,
        chat_id: &str,
        payload: &Value,
        gen: crate::seams::ContextGen,
    ) -> Result<crate::seams::ContextBlock, crate::archive::Refusal> {
        self.0.lock().unwrap().push((chat_id.to_owned(), gen.0));
        if payload["refuse"] == true {
            return Err(crate::archive::Refusal::new(
                "refused",
                "no context for you",
            ));
        }
        Ok(crate::seams::ContextBlock {
            text: format!("Looking at: {}", payload["path"].as_str().unwrap_or("")),
        })
    }
}

/// The context builder runs for composer sends only; its block rides the prompt as
/// `context`; a refusal refuses the send; the generation counts worker launches.
#[tokio::test(start_paused = true)]
async fn composer_sends_carry_the_built_context_block() {
    use crate::types::SendOrigin;
    let mut h = harness();
    let chat = h.create().await;
    let ctx = Arc::new(Ctx(Mutex::new(vec![])));
    let builder = crate::seams::SendContext(ctx.clone());
    let rt = h.rt.clone();
    let c2 = chat.clone();
    let b2 = builder.clone();
    let refused = tokio::task::spawn_blocking(move || {
        crate::submit::chat_send(
            &rt,
            send_args(&c2, SendOrigin::Composer, json!({"refuse": true})),
            Some(&b2),
        )
    })
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(refused.message, "no context for you");
    assert!(
        h.col("SELECT id FROM submissions").is_empty(),
        "a refused send saves nothing"
    );
    let rt = h.rt.clone();
    let c2 = chat.clone();
    let b2 = builder.clone();
    tokio::task::spawn_blocking(move || {
        crate::submit::chat_send(
            &rt,
            send_args(&c2, SendOrigin::Composer, json!({"path": "src/a.rs"})),
            Some(&b2),
        )
    })
    .await
    .unwrap()
    .unwrap();
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["text"], "look");
    assert_eq!(p["context"], "Looking at: src/a.rs");
    assert_eq!(h.rt.context_gen(&chat).0, 1, "one worker launch so far");
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    let rt = h.rt.clone();
    let c2 = chat.clone();
    let b2 = builder.clone();
    tokio::task::spawn_blocking(move || {
        crate::submit::chat_send(
            &rt,
            send_args(&c2, SendOrigin::Action, json!({"path": "x"})),
            Some(&b2),
        )
    })
    .await
    .unwrap()
    .unwrap();
    let p = w.expect("prompt").await;
    assert!(
        p.get("context").is_none(),
        "only the composer's sends carry context"
    );
    let calls = ctx.0.lock().unwrap();
    assert_eq!(
        calls.len(),
        2,
        "the builder is not called for an action send"
    );
    assert_eq!(calls[1].1, 0, "before the first launch the generation is 0");
}

/// A chat that has not started is offered its project's startup text with its first message: the
/// text rides the prompt ahead of the rest of the context, one visible line says so, a roll-over
/// successor's predecessor is passed on, and a chat that has run is never asked again.
#[tokio::test(start_paused = true)]
async fn a_new_chats_first_message_carries_the_startup_text_and_a_started_chat_is_not_asked() {
    use crate::types::SendOrigin;
    struct Seam(Mutex<Vec<(String, Option<String>)>>);
    impl crate::seams::StartupSeam for Seam {
        fn first_send(
            &self,
            _tx: &rusqlite::Transaction<'_>,
            _chat_id: &str,
            submission_id: &str,
            predecessor: Option<&str>,
        ) -> rusqlite::Result<Option<crate::seams::StartupInjection>> {
            self.0
                .lock()
                .unwrap()
                .push((submission_id.to_owned(), predecessor.map(Into::into)));
            Ok(Some(crate::seams::StartupInjection {
                context: "Startup: make a worktree.".into(),
                row: "Startup instructions were added to this chat".into(),
            }))
        }
    }
    let mut h = harness();
    let chat = h.create().await;
    let seam = Arc::new(Seam(Mutex::new(vec![])));
    h.rt.set_startup_seam(seam.clone());
    h.rt.db()
        .write(|tx| {
            tx.execute(
                "INSERT INTO chat_succession(chat_id, predecessor_id) VALUES (?1, 'old-chat')",
                [&chat],
            )
        })
        .unwrap();
    let builder = crate::seams::SendContext(Arc::new(Ctx(Mutex::new(vec![]))));
    let rt = h.rt.clone();
    let (c2, b2) = (chat.clone(), builder.clone());
    tokio::task::spawn_blocking(move || {
        crate::submit::chat_send(
            &rt,
            send_args(&c2, SendOrigin::Composer, json!({"path": "src/a.rs"})),
            Some(&b2),
        )
    })
    .await
    .unwrap()
    .unwrap();
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(
        p["context"], "Startup: make a worktree.\n\nLooking at: src/a.rs",
        "the startup text comes first"
    );
    assert_eq!(
        h.col("SELECT text FROM messages WHERE role = 'context' AND json_extract(details, '$.contextKind') = 'startup'"),
        ["Startup instructions were added to this chat"]
    );
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    let rt = h.rt.clone();
    let c2 = chat.clone();
    tokio::task::spawn_blocking(move || {
        crate::submit::chat_send(&rt, send_args(&c2, SendOrigin::Action, json!({})), None)
    })
    .await
    .unwrap()
    .unwrap();
    let p = w.expect("prompt").await;
    assert!(
        p.get("context").is_none(),
        "a chat that has run carries no startup text"
    );
    assert_eq!(
        seam.0
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.1.clone())
            .collect::<Vec<_>>(),
        [Some("old-chat".to_owned())],
        "asked once, with the predecessor"
    );
}

/// A rule that was not there when the chat's prompt was built arrives hidden on the next message,
/// with one visible Rules row, and never again in the same context. The harness has no rules
/// section of its own, so the test records the launch itself — a launch that showed nothing.
#[tokio::test(start_paused = true)]
async fn a_rule_added_after_the_launch_rides_the_next_message_once() {
    use crate::types::SendOrigin;
    let mut h = harness();
    let chat = h.create().await;
    // A first message with no rules anywhere: nothing about rules rides it.
    let rt = h.rt.clone();
    let c2 = chat.clone();
    tokio::task::spawn_blocking(move || {
        crate::submit::chat_send(&rt, send_args(&c2, SendOrigin::Composer, json!({})), None)
    })
    .await
    .unwrap()
    .unwrap();
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert!(
        p.get("context").is_none(),
        "a plain first message carries no hidden context"
    );
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    // The launch showed no rules; now one joins the everyone layer.
    helm_skills::triggers::record_launch(&chat, Vec::new());
    let dir = h.profile.path("knowledge/everyone/rules");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("keep-notes.md"),
        "---\nsummary: End reports with the folder.\n---\n# Keep notes\n\nAlways end a report with the folder it covers.\n",
    )
    .unwrap();
    let rt = h.rt.clone();
    let c2 = chat.clone();
    tokio::task::spawn_blocking(move || {
        crate::submit::chat_send(&rt, send_args(&c2, SendOrigin::Action, json!({})), None)
    })
    .await
    .unwrap()
    .unwrap();
    let p = w.expect("prompt").await;
    let ctx = p["context"].as_str().unwrap_or_default().to_owned();
    assert!(
        ctx.contains("[Helm rule]"),
        "the new rule rides the message: {ctx}"
    );
    assert!(ctx.contains("Keep notes"), "whole, with its text");
    assert_eq!(
        h.col("SELECT text FROM messages WHERE role = 'context' AND json_extract(details, '$.contextKind') = 'rules'"),
        ["Rules added: Keep notes"],
        "one visible Rules row"
    );
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    // The same context again: the rule was spent, nothing rides and no second row appears.
    let rt = h.rt.clone();
    let c2 = chat.clone();
    tokio::task::spawn_blocking(move || {
        crate::submit::chat_send(&rt, send_args(&c2, SendOrigin::Action, json!({})), None)
    })
    .await
    .unwrap()
    .unwrap();
    let p = w.expect("prompt").await;
    assert!(
        p.get("context").is_none(),
        "a spent rule does not ride again in the same context"
    );
    assert_eq!(
        h.col("SELECT text FROM messages WHERE role = 'context' AND json_extract(details, '$.contextKind') = 'rules'"),
        ["Rules added: Keep notes"],
        "still just the one row"
    );
}

/// An undelivered consent decision: the upkeep redelivers under the same submission id,
/// and a repeat of that id never reaches the agent a second time.
#[tokio::test(start_paused = true)]
async fn a_host_send_repeated_under_one_submission_id_is_delivered_once() {
    use crate::submit::{host_send, HostSend};
    let mut h = harness();
    let chat = h.create().await;
    let send = |h: &H| {
        host_send(
            &h.rt,
            HostSend {
                chat_id: &chat,
                submission_id: "decision-1",
                text: "[Helm] The user allowed it.",
                origin: crate::types::SubmissionOrigin::App,
                page: None,
                kind: None,
                wait: None,
            },
        )
    };
    send(&h).unwrap();
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], "decision-1");
    ack(&w, &p).await;
    send(&h).unwrap();
    send(&h).unwrap();
    assert!(
        w.no_command_for(Duration::from_millis(300))
            .await
            .filter(|c| c["type"] == "prompt")
            .is_none(),
        "a retry under the same id is not sent again"
    );
    assert_eq!(
        h.col("SELECT count(*) FROM submissions WHERE id = 'decision-1'"),
        ["1"]
    );
}

/// A saved submission the hand-off never ran for (the host stopped first): a retry under the
/// same id hands it to the chat then, instead of reporting "saved" forever and leaving the
/// caller to retry an impossible send.
#[tokio::test(start_paused = true)]
async fn a_host_send_retry_hands_over_a_saved_row_the_first_hand_off_missed() {
    use crate::submit::{host_send, HostSend};
    let mut h = harness();
    let chat = h.create().await;
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, mode, state, created_at)
                 VALUES ('heal-1', ?1, '[Helm] A wait finished.', 'prompt', 'saved', 9)",
            [&chat],
        )
    })
    .unwrap();
    let sent = host_send(
        &h.rt,
        HostSend {
            chat_id: &chat,
            submission_id: "heal-1",
            text: "[Helm] A wait finished.",
            origin: crate::types::SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    assert!(
        sent.delivered,
        "the chat takes the row it had already saved"
    );
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["submissionId"], "heal-1", "the saved row reaches Claude");
    assert_eq!(p["text"], "[Helm] A wait finished.");
    // A second retry while it is already on its way must not send it again.
    ack(&w, &p).await;
    let again = host_send(
        &h.rt,
        HostSend {
            chat_id: &chat,
            submission_id: "heal-1",
            text: "[Helm] A wait finished.",
            origin: crate::types::SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    assert!(again.delivered);
    assert!(
        w.no_command_for(Duration::from_millis(300))
            .await
            .filter(|c| c["type"] == "prompt")
            .is_none(),
        "a row further than saved is never sent twice"
    );
}

/// A retry under one id is answered exactly as a new send to that chat would be when the chat
/// cannot take it: "busy" while it is stopping, so a retrier like the consent upkeep sends the
/// decision again at the next tick (and the stop's own carry hands the saved row over); and
/// "refused" once the chat is archived, so the upkeep stops retrying a chat that is gone and the
/// row is never carried to a worker.
#[tokio::test(start_paused = true)]
async fn a_retry_answers_like_a_new_send_when_the_chat_cannot_take_it() {
    use crate::submit::{host_send, HostSend};
    // This scenario is a stop that settles: its worker answers and finishes. The stop's kill
    // deadline is deliberately far out — nothing here tests the kill, and a scheduled-out
    // machine could fire it between the scripted worker's answer and its settle line.
    let mut h = harness_with(Limits {
        stop: Duration::from_secs(30),
        ..limits()
    });
    let (chat, _, mut w) = running_turn(&mut h).await;
    let decision = |id: &'static str| {
        host_send(
            &h.rt,
            HostSend {
                chat_id: &chat,
                submission_id: id,
                text: "[Helm] The user allowed it.",
                origin: crate::types::SubmissionOrigin::App,
                page: None,
                kind: None,
                wait: None,
            },
        )
    };
    // A saved row whose hand-off never ran, as an upkeep tick leaves it when the host stopped
    // first: the chat now stops with the row unsent.
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, mode, state, created_at)
                 VALUES ('decision-1', ?1, '[Helm] The user allowed it.', 'prompt', 'saved', 9)",
            [&chat],
        )
    })
    .unwrap();
    let api = h.api.clone();
    let c2 = chat.clone();
    let stop =
        tokio::spawn(async move { api.call(&main(), "chat_stop", json!({"chatId": c2})).await });
    let abort = w.expect("abort").await;
    h.until("stopping", |h| h.status(&chat) == "stopping").await;
    let err = decision("decision-1").unwrap_err();
    assert_eq!(
        err.code, "busy",
        "a stopping chat is answered like a new send, not as a delivery: the upkeep retries"
    );
    assert!(
        err.message.contains("stopping"),
        "and says why: {}",
        err.message
    );
    // The stop's own carry takes the unsent row as the next turn; a later retry of the same id
    // then reads it as already on its way instead of sending it twice.
    w.respond(
        &abort,
        json!({"state": "stopping", "cancelledSubmissionIds": []}),
    )
    .await;
    w.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
        .await;
    stop.await.unwrap().unwrap();
    let p = w.expect("prompt").await;
    assert_eq!(
        p["submissionId"], "decision-1",
        "the carry hands the decision over"
    );
    ack(&w, &p).await;
    let sent = decision("decision-1").unwrap();
    assert!(
        sent.delivered,
        "a retry of a row further than saved is a delivery"
    );
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    // Archived: the permanent answer, and the row is never carried anywhere.
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, mode, state, created_at)
                 VALUES ('decision-2', ?1, '[Helm] The user allowed it.', 'prompt', 'saved', 9)",
            [&chat],
        )
    })
    .unwrap();
    h.call("chat_archive", json!({"chatId": chat}))
        .await
        .unwrap();
    let err = decision("decision-2").unwrap_err();
    assert_eq!(err.code, "refused", "an archived chat never takes the note");
    assert_eq!(
        h.state("decision-2"),
        "uncertain",
        "archiving marks the unsent row uncertain — never carried, never resent"
    );
}

/// A message typed in another language goes to the agent in English, wherever its words are handed
/// over; the chat keeps what was typed, and the row says what the agent got.
#[tokio::test(start_paused = true)]
async fn what_was_typed_in_another_language_reaches_the_agent_in_english() {
    let mut h = harness();
    let chat = h.create().await;
    let mut w = first_turn(&mut h, &chat).await;
    let english = json!({"text": "Yes, run it", "rough": true});
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": uuid::Uuid::new_v4().to_string(), "text": "Si, ejecutalo",
               "action": "default", "draftRevision": 0, "english": english}),
    )
    .await
    .unwrap();
    let p = w.expect("prompt").await;
    assert_eq!(p["text"], "Yes, run it");
    ack(&w, &p).await;
    echo(&w, p["submissionId"].as_str().unwrap()).await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    let row = user_row(&h, &chat, "Si, ejecutalo");
    let kept = h.col(&format!(
        "SELECT json_extract(details, '$.english') FROM messages WHERE id = {row}"
    ));
    assert_eq!(serde_json::from_str::<Value>(&kept[0]).unwrap(), english);
    // A fork's first prompt carries it in English.
    let log = crate::session_log::read(&crate::session_log::log_path(
        &h.profile.path("sessions"),
        &chat,
    ))
    .unwrap();
    let carried = crate::fork::carry_text(&log.entries).unwrap();
    assert!(carried.contains("User: Yes, run it") && !carried.contains("ejecutalo"));
    // An edit is a message of its own, with its own English.
    let o = crate::edit::open(&h.db, &chat, row).unwrap();
    assert_eq!(o.text, "Si, ejecutalo");
    h.call(
        "message_resend",
        json!({"chatId": chat, "messageId": row, "revision": o.revision,
               "submissionId": uuid::Uuid::new_v4().to_string(), "text": "No, espera",
               "english": {"text": "No, wait"}}),
    )
    .await
    .unwrap();
    w.expect("shutdown").await;
    w.exit().await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["text"], "No, wait");
}
