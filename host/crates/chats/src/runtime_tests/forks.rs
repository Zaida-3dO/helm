//! Forks, side chats and edited messages.

use super::*;

/// A whole-chat fork copies the history, ends it with a boundary, is idempotent on the fork
/// id, and its first launch resumes the source's Claude session as a new one.
#[tokio::test(start_paused = true)]
async fn a_whole_chat_fork_copies_history_and_resumes_as_a_new_session() {
    let mut h = harness();
    let chat = h.create().await;
    let _w = first_turn(&mut h, &chat).await;
    let sessions = h.profile.path("sessions");
    crate::session_log::ClaudeBinding {
        native_session_id: Some("native-src".into()),
        cwd: h.work.to_string_lossy().into_owned(),
        last_leaf_id: None,
        harness_switch_id: None,
        updated_at: 1,
        fork_of: None,
    }
    .save(&sessions, &chat)
    .unwrap();
    let fid = uuid::Uuid::new_v4().to_string();
    let f = h
        .call("chat_fork", json!({"chatId": chat, "forkId": fid}))
        .await
        .unwrap();
    let fork = f["id"].as_str().unwrap().to_owned();
    assert_eq!(f["title"], "Fork · first");
    let again = h
        .call("chat_fork", json!({"chatId": chat, "forkId": fid}))
        .await
        .unwrap();
    assert_eq!(again["id"], fork.as_str(), "idempotent on the fork id");
    let clash = h
        .call(
            "chat_fork",
            json!({"chatId": chat, "forkId": fid, "messageId": 1}),
        )
        .await
        .unwrap_err();
    assert!(clash.message.contains("already in use"));
    let t = texts(&h, &fork);
    assert_eq!(
        t[..2],
        ["user:first".to_owned(), "assistant:answer one".to_owned()]
    );
    assert_eq!(t.last().unwrap(), "context:Forked from first");
    // The fork's first launch resumes the source's session with --fork-session.
    h.send(&fork, "carry on", "default").await;
    let w2 = h.worker().await;
    assert_eq!(w2.req.resume_session_id.as_deref(), Some("native-src"));
    assert!(w2.req.fork_session);
}

/// A message fork stops at the chosen reply, starts a fresh session, and its first prompt
/// carries the history up to there, once.
#[tokio::test(start_paused = true)]
async fn a_message_fork_is_cut_at_the_reply_and_carries_it_once() {
    let mut h = harness();
    let chat = h.create().await;
    let mut w = first_turn(&mut h, &chat).await;
    finished_turn(&h, &mut w, &chat, "second", "m2", "answer two").await;
    let m1: i64 = h.col("SELECT id FROM messages WHERE source_key LIKE 'm:%:m1'")[0]
        .parse()
        .unwrap();
    let f = h
        .call(
            "chat_fork",
            json!({"chatId": chat, "forkId": uuid::Uuid::new_v4().to_string(), "messageId": m1}),
        )
        .await
        .unwrap();
    let fork = f["id"].as_str().unwrap().to_owned();
    assert_eq!(f["draft"], "", "a message fork starts with an empty draft");
    let t = texts(&h, &fork);
    assert!(t.contains(&"assistant:answer one".to_owned()));
    assert!(
        !t.iter().any(|x| x.contains("two")),
        "nothing after the reply"
    );
    h.send(&fork, "go on", "default").await;
    let mut w2 = h.worker().await;
    assert_eq!(w2.req.resume_session_id, None, "a fresh session");
    w2.ready().await;
    let p = w2.expect("prompt").await;
    let carried = p["context"].as_str().unwrap();
    assert!(carried.contains("User: first") && carried.contains("Assistant: answer one"));
    assert!(!carried.contains("answer two"));
    ack(&w2, &p).await;
    w2.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("fork idle", |h| h.status(&fork) == "idle").await;
    h.send(&fork, "next", "default").await;
    let p = w2.expect("prompt").await;
    assert!(p.get("context").is_none(), "carried once");
    // The user's own message is a checkpoint: the fork is cut just before it, its draft holds
    // that message's text, and the source keeps everything.
    let second = user_row(&h, &chat, "second");
    let back = h
        .call(
            "chat_fork",
            json!({"chatId": chat, "forkId": uuid::Uuid::new_v4().to_string(), "messageId": second}),
        )
        .await
        .unwrap();
    assert_eq!(back["draft"], "second");
    // What going back means, as the confirmation shows it: only the conversation comes back.
    let info = h
        .call(
            "checkpoint_info",
            json!({"chatId": chat, "messageId": second}),
        )
        .await
        .unwrap();
    assert_eq!(info["prompt"], "second");
    assert_eq!(info["messagesAfter"], 1);
    assert_eq!(info["filesRestored"], false);
    let t = texts(&h, back["id"].as_str().unwrap());
    assert!(t.contains(&"assistant:answer one".to_owned()));
    assert!(
        !t.iter().any(|x| x.contains("two")),
        "nothing from the message on"
    );
    assert_eq!(
        t.last().unwrap(),
        "context:Went back to before a message in first"
    );
    assert!(texts(&h, &chat).contains(&"assistant:answer two".to_owned()));
    // Before the very first message the fork starts empty.
    let first = user_row(&h, &chat, "first");
    let start = h
        .call(
            "chat_fork",
            json!({"chatId": chat, "forkId": uuid::Uuid::new_v4().to_string(), "messageId": first}),
        )
        .await
        .unwrap();
    assert_eq!(start["draft"], "first");
    assert!(!texts(&h, start["id"].as_str().unwrap())
        .iter()
        .any(|x| x.starts_with("user:") || x.starts_with("assistant:")));
    // A row that is not part of the chat is refused.
    let bad = h
        .call(
            "chat_fork",
            json!({"chatId": chat, "forkId": uuid::Uuid::new_v4().to_string(), "messageId": 999_999}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad.code, "refused");
    // A user row Helm wrote itself (a continuation, another chat's message) is no place to go
    // back to.
    h.db.write(|tx| {
        tx.execute(
            "UPDATE messages SET details = json_set(COALESCE(details, '{}'), '$.origin', 'app')
             WHERE id = ?1",
            [second],
        )
    })
    .unwrap();
    for (op, args) in [
        (
            "chat_fork",
            json!({"chatId": chat, "forkId": uuid::Uuid::new_v4().to_string(), "messageId": second}),
        ),
        (
            "checkpoint_info",
            json!({"chatId": chat, "messageId": second}),
        ),
    ] {
        assert_eq!(h.call(op, args).await.unwrap_err().code, "refused", "{op}");
    }
    // A reply that did not finish is no fork point either.
    h.db.write(|tx| {
        tx.execute(
            "UPDATE messages SET status = 'interrupted' WHERE chat_id = ?1 AND role = 'assistant' AND text = 'answer two'",
            [&chat],
        )
    })
    .unwrap();
    let cut_short: i64 = h.col(&format!(
        "SELECT id FROM messages WHERE chat_id = '{chat}' AND text = 'answer two'"
    ))[0]
        .parse()
        .unwrap();
    let refused = h
        .call(
            "chat_fork",
            json!({"chatId": chat, "forkId": uuid::Uuid::new_v4().to_string(), "messageId": cut_short}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, "refused");
    // An archived chat has to be restored before it is forked; a session that rolled over is
    // archived too, but it is still part of the chat the reader scrolls through, so its replies
    // stay fork points.
    h.db.write(|tx| {
        tx.execute(
            "UPDATE messages SET status = 'complete' WHERE id = ?1",
            [cut_short],
        )?;
        tx.execute("UPDATE chats SET archived = 1 WHERE id = ?1", [&chat])
    })
    .unwrap();
    let fork_args = || json!({"chatId": chat, "forkId": uuid::Uuid::new_v4().to_string(), "messageId": cut_short});
    let archived = h.call("chat_fork", fork_args()).await.unwrap_err();
    assert!(
        archived.message.contains("Restore this chat"),
        "{}",
        archived.message
    );
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET next_session_id = 'a-later-session' WHERE id = ?1",
            [&chat],
        )
    })
    .unwrap();
    assert!(
        h.call("chat_fork", fork_args()).await.is_ok(),
        "a rolled-over session forks"
    );
}

/// Placement and creation: a fork lands right below its source and later rows shift; a
/// side chat quotes its excerpt, is hidden from the list and is never placed.
#[tokio::test(start_paused = true)]
async fn forks_are_placed_below_the_source_and_side_chats_stay_hidden() {
    let mut h = harness();
    let a = h.create().await;
    let _w = first_turn(&mut h, &a).await;
    let b = h.create().await;
    h.db.write(|tx| {
        tx.execute("UPDATE chats SET position = 0 WHERE id = ?1", [&a])?;
        tx.execute("UPDATE chats SET position = 1 WHERE id = ?1", [&b])
    })
    .unwrap();
    let f = h
        .call(
            "chat_fork",
            json!({"chatId": a, "forkId": uuid::Uuid::new_v4().to_string()}),
        )
        .await
        .unwrap();
    let fork = f["id"].as_str().unwrap().to_owned();
    assert_eq!(
        h.col("SELECT id FROM chats WHERE position IS NOT NULL ORDER BY position"),
        [a.clone(), fork.clone(), b.clone()]
    );
    let sidebar = h.events("sidebar");
    assert_eq!(sidebar.last().unwrap()["chatIds"], json!([b, fork]));
    // A fork made from an earlier session of a roll-over chain: the archived row left the
    // sidebar when its place went to the successor, so the fork belongs beside the newest
    // session of the chain — not under the archived one's stale position.
    let (old, succ, after) = (h.create().await, h.create().await, h.create().await);
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET archived = 1, stack_id = ?1, next_session_id = ?2, position = 20 WHERE id = ?1",
            [&old, &succ],
        )?;
        tx.execute("UPDATE chats SET stack_id = ?1, prev_session_id = ?2, position = 30 WHERE id = ?3", [&old, &old, &succ])?;
        tx.execute("UPDATE chats SET position = 31 WHERE id = ?1", [&after])
    })
    .unwrap();
    let rf = h
        .call(
            "chat_fork",
            json!({"chatId": old, "forkId": uuid::Uuid::new_v4().to_string()}),
        )
        .await
        .unwrap();
    let rolled_fork = rf["id"].as_str().unwrap().to_owned();
    assert_eq!(
        h.col("SELECT id FROM chats WHERE position >= 20 ORDER BY position"),
        [
            old.clone(),
            succ.clone(),
            rolled_fork.clone(),
            after.clone()
        ],
        "below the chain's live session, with the next row shifted"
    );
    let mid: i64 = h.col(&format!(
        "SELECT id FROM messages WHERE chat_id = '{a}' AND source_key LIKE 'm:%:m1'"
    ))[0]
        .parse()
        .unwrap();
    let long = "x".repeat(16_001);
    let bad = h
        .call(
            "chat_fork",
            json!({"chatId": a, "forkId": uuid::Uuid::new_v4().to_string(), "messageId": mid, "side": true, "excerpt": long}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad.code, "bad_args");
    let side = h
        .call(
            "chat_fork",
            json!({"chatId": a, "forkId": uuid::Uuid::new_v4().to_string(), "messageId": mid, "side": true, "excerpt": "answer one"}),
        )
        .await
        .unwrap();
    assert_eq!(side["sideSourceId"], a.as_str());
    assert_eq!(side["draft"], "Regarding this excerpt:\n\n> answer one\n\n");
    assert_eq!(side["title"], "Side chat · first");
    let list = h.call("chat_list", json!({})).await.unwrap();
    assert!(
        !list
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == side["id"]),
        "hidden until promoted"
    );
    let refused = h
        .call(
            "chat_fork",
            json!({"chatId": side["id"], "forkId": uuid::Uuid::new_v4().to_string()}),
        )
        .await
        .unwrap_err();
    assert!(refused.message.contains("Promote"));
}

/// Resend replaces the message and everything after it; the old branch is kept inactive,
/// its submissions are superseded, the worker restarts fresh and gets the edited text.
#[tokio::test(start_paused = true)]
async fn an_edit_replaces_the_branch_and_keeps_the_old_one_inactive() {
    let mut h = harness();
    let chat = h.create().await;
    let mut w = first_turn(&mut h, &chat).await;
    finished_turn(&h, &mut w, &chat, "second", "m2", "answer two").await;
    let second = user_row(&h, &chat, "second");
    let o = h
        .call(
            "message_edit_open",
            json!({"chatId": chat, "messageId": second}),
        )
        .await
        .unwrap();
    assert_eq!(o["text"], "second");
    let stale = h
        .call(
            "message_resend",
            json!({"chatId": chat, "messageId": second, "revision": o["revision"].as_i64().unwrap() + 1,
                   "submissionId": uuid::Uuid::new_v4().to_string(), "text": "x"}),
        )
        .await
        .unwrap_err();
    assert!(stale.message.contains("changed while you were editing"));
    h.call(
        "draft_save",
        json!({"chatId": chat, "text": "my draft", "revision": helm_core::now_ms() + 5}),
    )
    .await
    .unwrap();
    let sid = uuid::Uuid::new_v4().to_string();
    h.call(
        "message_resend",
        json!({"chatId": chat, "messageId": second, "revision": o["revision"],
               "submissionId": sid, "text": "second, edited"}),
    )
    .await
    .unwrap();
    // Phase two waits for the worker to close; a message that arrives meanwhile (a phone message,
    // a schedule) is not part of the replaced branch and still goes out after the edit.
    let (held, _) = h.send(&chat, "arrived while closing", "default").await;
    w.expect("shutdown").await;
    w.exit().await;
    let mut w2 = h.worker().await;
    assert_eq!(
        w2.req.resume_session_id, None,
        "Claude's session cannot be cut, so it starts fresh"
    );
    w2.ready().await;
    let p = w2.expect("prompt").await;
    assert_eq!(p["text"], "second, edited");
    let p2 = w2.expect("prompt").await;
    assert_eq!(p2["submissionId"], held.as_str());
    let carried = p["context"].as_str().unwrap();
    assert!(carried.contains("User: first") && !carried.contains("answer two"));
    let t = texts(&h, &chat);
    assert!(t.contains(&"user:first".to_owned()) && t.contains(&"assistant:answer one".to_owned()));
    assert!(
        !t.iter()
            .any(|x| x == "user:second" || x.contains("answer two")),
        "{t:?}"
    );
    assert!(t.iter().any(|x| x.starts_with("context:Message edited")));
    let inactive = h.col(&format!(
        "SELECT text FROM messages WHERE chat_id = '{chat}' AND active = 0 ORDER BY id"
    ));
    assert_eq!(inactive, ["second", "answer two"], "the old branch is kept");
    let old = h.col(&format!(
        "SELECT state FROM submissions WHERE chat_id = '{chat}' AND text = 'second'"
    ));
    assert_eq!(old, ["superseded"]);
    let draft = h.col(&format!("SELECT draft FROM chats WHERE id = '{chat}'"));
    assert_eq!(draft, ["my draft"], "the draft is left alone");
}

/// A crash between stage and apply is repaired at startup; the message waits for Recover.
#[tokio::test(start_paused = true)]
async fn a_crash_between_stage_and_apply_is_repaired_at_startup() {
    let mut h = harness();
    let chat = h.create().await;
    let mut w = first_turn(&mut h, &chat).await;
    finished_turn(&h, &mut w, &chat, "second", "m2", "answer two").await;
    let first = user_row(&h, &chat, "first");
    let o = crate::edit::open(&h.db, &chat, first).unwrap();
    let sid = uuid::Uuid::new_v4().to_string();
    crate::edit::stage(
        &h.db,
        &h.profile.path("sessions"),
        &h.profile.path("attachments"),
        &crate::types::MessageResendArgs {
            chat_id: chat.clone(),
            message_id: first,
            revision: o.revision,
            submission_id: sid.clone(),
            text: "first, edited".into(),
            english: None,
        },
    )
    .unwrap();
    // "Crash": nothing applied it. Startup recovery does.
    crate::edit::recover_all(&h.db, &h.profile.path(""), 1);
    assert!(h.col("SELECT chat_id FROM pending_edits").is_empty());
    assert_eq!(
        h.state(&sid),
        "rejected",
        "kept for Recover, never sent unseen"
    );
    let active = h.col(&format!(
        "SELECT role || ':' || text FROM messages WHERE chat_id = '{chat}' AND active = 1 AND role != 'context'"
    ));
    assert!(
        active.is_empty(),
        "everything from the edited message on is inactive: {active:?}"
    );
    // Applying again changes nothing.
    crate::edit::recover_all(&h.db, &h.profile.path(""), 2);
    let log = crate::session_log::read(&crate::session_log::log_path(
        &h.profile.path("sessions"),
        &chat,
    ))
    .unwrap();
    let markers = log
        .entries
        .iter()
        .filter(|e| e["id"].as_str().is_some_and(|i| i.starts_with("c:edit:")))
        .count();
    assert_eq!(markers, 1);
    let marker = log
        .entries
        .iter()
        .find(|e| e["id"].as_str().is_some_and(|i| i.starts_with("c:edit:")))
        .unwrap();
    assert!(
        marker["parentId"].is_null(),
        "the branch starts where the first message did"
    );
    // A staged edit that cannot be applied (its session log is shorter than when it was staged)
    // is rejected and its staging row removed, not left to fail at every start.
    let broken = h.create().await;
    let _w2 = first_turn(&mut h, &broken).await;
    let first = user_row(&h, &broken, "first");
    let o = crate::edit::open(&h.db, &broken, first).unwrap();
    let sid = uuid::Uuid::new_v4().to_string();
    crate::edit::stage(
        &h.db,
        &h.profile.path("sessions"),
        &h.profile.path("attachments"),
        &crate::types::MessageResendArgs {
            chat_id: broken.clone(),
            message_id: first,
            revision: o.revision,
            submission_id: sid.clone(),
            text: "first, edited".into(),
            english: None,
        },
    )
    .unwrap();
    std::fs::remove_file(crate::session_log::log_path(
        &h.profile.path("sessions"),
        &broken,
    ))
    .unwrap();
    crate::edit::recover_all(&h.db, &h.profile.path(""), 3);
    assert!(h.col("SELECT chat_id FROM pending_edits").is_empty());
    assert_eq!(h.state(&sid), "rejected");
    // The repair leaves the chat editable: the same message can be staged again, and that is
    // not refused as a second pending edit.
    let o = crate::edit::open(&h.db, &broken, first).unwrap();
    let again = uuid::Uuid::new_v4().to_string();
    crate::edit::stage(
        &h.db,
        &h.profile.path("sessions"),
        &h.profile.path("attachments"),
        &crate::types::MessageResendArgs {
            chat_id: broken.clone(),
            message_id: first,
            revision: o.revision,
            submission_id: again.clone(),
            text: "first, edited again".into(),
            english: None,
        },
    )
    .unwrap();
    assert_eq!(
        h.col("SELECT chat_id FROM pending_edits"),
        std::slice::from_ref(&broken)
    );
}

/// A message whose only content is its picture is content for an edit too: the open reports it
/// as having attachments, an empty edit stages (carrying a fresh copy of the picture), and the
/// same empty edit on a plain text message stays refused.
#[tokio::test(start_paused = true)]
async fn an_image_only_message_edits_with_empty_text() {
    let mut h = harness();
    let chat = h.create().await;
    first_turn_with_image(&mut h, &chat).await;
    let first = user_row(&h, &chat, "first");
    let o = crate::edit::open(&h.db, &chat, first).unwrap();
    assert!(o.has_attachments, "the message carries a picture");
    let sid = uuid::Uuid::new_v4().to_string();
    crate::edit::stage(
        &h.db,
        &h.profile.path("sessions"),
        &h.profile.path("attachments"),
        &crate::types::MessageResendArgs {
            chat_id: chat.clone(),
            message_id: first,
            revision: o.revision,
            submission_id: sid.clone(),
            text: String::new(),
            english: None,
        },
    )
    .unwrap();
    assert_eq!(h.state(&sid), "saved");
    // The picture rides the new submission as its own copy.
    let copies: i64 = h.col(&format!(
        "SELECT count(*) FROM chat_attachments WHERE submission_id = '{sid}'"
    ))[0]
        .parse()
        .unwrap();
    assert_eq!(copies, 1, "the empty edit keeps the picture");
    // Control: the same empty edit on a message with nothing attached is refused.
    let plain = h.create().await;
    let _w = first_turn(&mut h, &plain).await;
    let row = user_row(&h, &plain, "first");
    let o = crate::edit::open(&h.db, &plain, row).unwrap();
    assert!(!o.has_attachments, "a plain message carries nothing");
    let err = crate::edit::stage(
        &h.db,
        &h.profile.path("sessions"),
        &h.profile.path("attachments"),
        &crate::types::MessageResendArgs {
            chat_id: plain,
            message_id: row,
            revision: o.revision,
            submission_id: uuid::Uuid::new_v4().to_string(),
            text: "  ".into(),
            english: None,
        },
    )
    .unwrap_err();
    assert_eq!(err.message, "There is nothing to send.");
}

/// Edits are refused while the chat works, and only for the user's sent messages.
#[tokio::test(start_paused = true)]
async fn edits_are_refused_while_busy_and_for_replies() {
    let mut h = harness();
    let chat = h.create().await;
    let mut w = first_turn(&mut h, &chat).await;
    let reply_id: i64 = h.col(&format!(
        "SELECT id FROM messages WHERE chat_id = '{chat}' AND role = 'assistant'"
    ))[0]
        .parse()
        .unwrap();
    let r = h
        .call(
            "message_edit_open",
            json!({"chatId": chat, "messageId": reply_id}),
        )
        .await
        .unwrap_err();
    assert!(r.message.contains("Only your own"));
    let first = user_row(&h, &chat, "first");
    h.send(&chat, "busy now", "default").await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    h.until("running", |h| h.status(&chat) == "running").await;
    let busy = h
        .call(
            "message_edit_open",
            json!({"chatId": chat, "messageId": first}),
        )
        .await
        .unwrap_err();
    assert!(busy.message.contains("Wait for the turn"));
}

async fn side_fork(h: &H, a: &str, mid: i64) -> String {
    h.call(
        "chat_fork",
        json!({"chatId": a, "forkId": uuid::Uuid::new_v4().to_string(), "messageId": mid, "side": true, "excerpt": "answer one"}),
    )
    .await
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A side chat is promoted into the list, or discarded (confirm needed once it sent).
#[tokio::test(start_paused = true)]
async fn side_chats_are_promoted_or_discarded() {
    let mut h = harness();
    let a = h.create().await;
    let _w = first_turn(&mut h, &a).await;
    let mid: i64 = h.col(&format!(
        "SELECT id FROM messages WHERE chat_id = '{a}' AND role = 'assistant'"
    ))[0]
        .parse()
        .unwrap();
    let s1 = side_fork(&h, &a, mid).await;
    let p = h
        .call(
            "side_chat_resolve",
            json!({"chatId": s1, "action": "promote"}),
        )
        .await
        .unwrap();
    assert!(p["sideSourceId"].is_null());
    let list = h.call("chat_list", json!({})).await.unwrap();
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == s1.as_str()),
        "promoted chats are listed"
    );
    let again = h
        .call(
            "side_chat_resolve",
            json!({"chatId": s1, "action": "discard"}),
        )
        .await
        .unwrap_err();
    assert_eq!(again.code, "refused", "a promoted chat is not discarded");
    let s2 = side_fork(&h, &a, mid).await;
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('x1', ?1, 't', 'complete', 1)",
            [&s2],
        )
    })
    .unwrap();
    let need = h
        .call(
            "side_chat_resolve",
            json!({"chatId": s2, "action": "discard"}),
        )
        .await
        .unwrap_err();
    assert_eq!(need.code, "confirm");
    h.call(
        "side_chat_resolve",
        json!({"chatId": s2, "action": "discard", "confirmed": true}),
    )
    .await
    .unwrap();
    assert!(h
        .col(&format!("SELECT id FROM chats WHERE id = '{s2}'"))
        .is_empty());
    assert!(h
        .events("chat_removed")
        .iter()
        .any(|e| e["chatId"] == s2.as_str()));
}
