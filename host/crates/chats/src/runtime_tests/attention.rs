//! What the user sees of many chats: attention, stalls, badges, the sidebar.

use super::*;

/// An approval puts the chat in Needs you and on the badge; answering it takes it off.
#[tokio::test(start_paused = true)]
async fn attention_follows_the_waiting_tracker() {
    let mut h = harness();
    let (chat, _, w) = running_turn(&mut h).await;
    let a = h.call("attention_get", json!({})).await.unwrap();
    assert_eq!(
        (a["busy"].as_u64(), a["badge"].as_u64()),
        (Some(1), Some(0))
    );
    assert_eq!(a["running"][0]["chatId"], chat.as_str());
    w.emit(json!({"type": "extension_ui_request", "id": "ui-1", "method": "select", "attention": "approval",
                  "title": "Run ls?", "options": ["Allow once", "Deny"]}))
        .await;
    // Wait for the approval's own row, not for any badge of 1: a badge can also rise from a
    // different group, and matching on the number alone let a stray event end the wait early.
    h.until("needs you published", |h| {
        h.events("attention").last().is_some_and(|e| {
            e["summary"]["needsYou"]
                .as_array()
                .is_some_and(|v| v.iter().any(|r| r["kind"] == "approval"))
        })
    })
    .await;
    let a = h.call("attention_get", json!({})).await.unwrap();
    assert_eq!(a["needsYou"][0]["kind"], "approval");
    let rev = a["revision"].as_i64().unwrap();
    let again = h.call("attention_get", json!({})).await.unwrap();
    assert_eq!(
        again["revision"].as_i64().unwrap(),
        rev,
        "no change, same revision"
    );
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    // The approval leaves Needs you; the clean finish is held in the finished group instead, not
    // listed as needing attention.
    h.until("needs you cleared", |h| {
        h.events("attention").last().is_some_and(|e| {
            e["summary"]["busy"] == 0
                && e["summary"]["needsYou"]
                    .as_array()
                    .is_some_and(|v| v.is_empty())
                && e["summary"]["unread"]
                    .as_array()
                    .is_some_and(|v| v.is_empty())
                && e["summary"]["finished"][0]["reason"] == "Finished; not read yet"
        })
    })
    .await;
}

/// A clean finish writes one completion, announced once, and holds the chat in the finished
/// group without counting it; the next turn drops it.
#[tokio::test(start_paused = true)]
async fn a_clean_turn_leaves_one_unread_completion() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    reply(&h, &w, "m1", "All done: the tests pass.").await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("completion announced", |h| {
        !h.events("completion").is_empty()
    })
    .await;
    let ev = h.events("completion");
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0]["completion"]["preview"], "All done: the tests pass.");
    let k = ev[0]["completion"]["id"].as_str().unwrap().to_owned();
    let a = h.call("attention_get", json!({})).await.unwrap();
    assert_eq!(a["badge"], 0, "a finished, unread chat is not counted");
    assert!(a["unread"].as_array().unwrap().is_empty(), "and not listed");
    assert_eq!(a["finished"][0]["chatId"], chat.as_str());
    // A new turn drops the completion.
    h.send(&chat, "again", "default").await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    h.until("dropped", |h| {
        h.col("SELECT id FROM chat_completions").is_empty()
    })
    .await;
    w.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
        .await;
    h.until("stopped", |h| h.status(&chat) == "stopped").await;
    assert!(
        h.col("SELECT id FROM chat_completions").is_empty(),
        "a stopped turn leaves none"
    );
    let _ = k;
}

/// Acknowledging the completion takes the chat out of the finished group, also when a summary
/// read lands between the write and the writer's own publish (the read must publish what it
/// found, or the event-only listeners such as the toast withdrawals never hear of it).
#[tokio::test(start_paused = true)]
async fn acknowledging_the_completion_clears_the_finished_row() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("completion", |h| !h.events("completion").is_empty())
        .await;
    h.until("finished", |h| {
        h.events("attention").last().is_some_and(|e| {
            e["summary"]["finished"]
                .as_array()
                .is_some_and(|v| !v.is_empty())
        })
    })
    .await;
    let k = h.events("completion")[0]["completion"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    h.call("completion_ack", json!({"chatId": chat, "completionId": k}))
        .await
        .unwrap();
    h.until("finished cleared", |h| {
        h.events("attention").last().is_some_and(|e| {
            e["summary"]["finished"]
                .as_array()
                .is_some_and(|v| v.is_empty())
        })
    })
    .await;
    // A second finish, marked read behind the publisher's back, then read through attention_get.
    h.send(&chat, "again", "default").await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("finished again", |h| {
        h.events("attention").last().is_some_and(|e| {
            e["summary"]["finished"]
                .as_array()
                .is_some_and(|v| !v.is_empty())
        })
    })
    .await;
    h.db.write(|tx| tx.execute("UPDATE chat_completions SET read = 1", []))
        .unwrap();
    let a = h.call("attention_get", json!({})).await.unwrap();
    assert!(
        a["finished"].as_array().unwrap().is_empty(),
        "a read completion is not held"
    );
    let last = h.events("attention").last().cloned().unwrap();
    assert_eq!(
        (&last["summary"]["badge"], &last["summary"]["revision"]),
        (&json!(0), &a["revision"]),
        "the read published the change it found"
    );
}

/// A busy chat reports a live state (generating, tool, waitingUser, silent) that the tick
/// maintains without asking any model. Only the silent one is flagged, and when it is, the flag,
/// the attention row and a note to a busy parent chat all say the same thing (at most one note
/// per child per hour, and none to an idle parent: a timer starts no model call); a running tool
/// call and a card waiting on the person never raise it, and the next output ends the whole
/// thing.
#[tokio::test(start_paused = true)]
async fn a_silent_running_chat_shows_as_stalled_until_output() {
    let mut h = harness_with(Limits {
        tick: Duration::from_millis(50),
        ..limits()
    });
    // The parent is mid-turn on a tool call, which is never silent, so only the child is flagged.
    let (parent, _, pw) = running_turn(&mut h).await;
    pw.emit(json!({"type": "tool_execution_start", "toolCallId": "pt", "toolName": "Bash", "args": {"command": "sleep"}, "stoppable": true}))
        .await;
    // The silent window starts parked (the harness default): on a loaded machine the start-up
    // itself can outlast a short window, which would let the first observed state be `silent`
    // rather than `generating`. The window is shortened once the turn is demonstrably open.
    let (chat, _, w) = running_turn(&mut h).await;
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET parent_chat_id = ?1 WHERE id = ?2",
            [&parent, &chat],
        )
    })
    .unwrap();
    let flag = |h: &H| {
        h.col(&format!(
            "SELECT stalled FROM chat_activity WHERE chat_id = '{chat}'"
        ))
    };
    let state = |h: &H| -> String {
        serde_json::from_str::<Value>(
            &h.col(&format!(
                "SELECT COALESCE(state, 'null') FROM chat_activity WHERE chat_id = '{chat}'"
            ))[0],
        )
        .unwrap()["kind"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(flag(&h), ["0"], "not flagged while the window is parked");
    h.until("generating", |h| state(h) == "generating").await;
    // One minute is 100 ms in the test limits: from here the silent window is a second.
    h.db.write(|tx| helm_core::prefs::set_generic(tx, "stallMinutes", &json!(10)))
        .unwrap();

    // A tool call genuinely running: the state names it, and it is never silent no matter how
    // long it runs.
    w.emit(json!({"type": "tool_execution_start", "toolCallId": "tc1", "toolName": "Bash", "args": {"command": "cargo build"}, "stoppable": true}))
        .await;
    h.until("tool", |h| state(h) == "tool").await;
    assert_eq!(
        h.col(&format!(
            "SELECT json_extract(state, '$.summary') FROM chat_activity WHERE chat_id = '{chat}'"
        )),
        ["Running a command"],
        "the state says in plain words what the call is doing"
    );
    tokio::time::sleep(Duration::from_millis(1150)).await;
    assert_eq!(flag(&h), ["0"], "a running tool call is not a silent");
    assert_eq!(state(&h), "tool", "and it keeps its state");
    w.emit(json!({"type": "tool_execution_end", "toolCallId": "tc1", "toolName": "Bash", "result": {"text": "done"}, "isError": false}))
        .await;

    // A card waiting on the person: a different state, and equally not a silent.
    w.emit(json!({"type": "extension_ui_request", "id": "ui-1", "method": "select", "attention": "approval",
                  "title": "Run ls?", "options": ["Allow once", "Deny"]}))
        .await;
    h.until("waitingUser", |h| state(h) == "waitingUser").await;
    tokio::time::sleep(Duration::from_millis(1150)).await;
    assert_eq!(flag(&h), ["0"], "waiting on the person is not a silent");
    h.call(
        "interaction_answer",
        json!({"chatId": chat, "requestId": "ui-1", "value": "Allow once"}),
    )
    .await
    .unwrap();

    // Now nothing is running and nothing answers: the silent arrives, and it is the one state
    // that raises a voice.
    h.until("stalled", |h| flag(h) == ["1"]).await;
    assert_eq!(state(&h), "silent", "the state says which one");
    let a = h.call("attention_get", json!({})).await.unwrap();
    assert_eq!(a["stalled"][0]["chatId"], chat.as_str());
    assert_eq!(a["badge"], 1);
    let got = h.call("chat_get", json!({"chatId": chat})).await.unwrap();
    assert_eq!(got["chat"]["stalled"], true);
    assert_eq!(got["chat"]["state"]["kind"], "silent");
    // The parent hears about it once, as a message it can act on.
    h.until("the parent was told", |h| {
        h.col(&format!(
            "SELECT m.origin FROM submissions s \
             JOIN submission_meta m ON m.submission_id = s.id \
             WHERE s.chat_id = '{parent}' AND m.origin = 'app'"
        )) == ["app"]
    })
    .await;
    assert!(
        h.col(&format!(
            "SELECT text FROM submissions WHERE chat_id = '{parent}' AND text LIKE 'Helm noticed%'"
        ))[0]
            .contains("silent for"),
        "the note says what and how long"
    );
    w.emit(json!({"type": "message_start", "message": {"id": "m9", "role": "assistant", "content": []}}))
        .await;
    h.until("unstalled", |h| flag(h) == ["0"]).await;
    h.until("generating again", |h| state(h) == "generating")
        .await;
    // The note goes once per hour per child: this chat recovered and went silent again, and the
    // parent is not told a second time.
    let notes = |h: &H| {
        h.col(&format!(
            "SELECT count(*) FROM submissions WHERE chat_id = '{parent}' AND text LIKE 'Helm noticed%'"
        ))
    };
    tokio::time::sleep(Duration::from_millis(1150)).await;
    h.until("stalled again", |h| flag(h) == ["1"]).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        notes(&h),
        ["1"],
        "a second spell adds nothing within the hour"
    );

    // A parent that is idle is left idle: its silent child raises the flag and nothing else.
    let idle = h.create().await;
    let (child2, _, _w2) = running_turn(&mut h).await;
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET parent_chat_id = ?1 WHERE id = ?2",
            [&idle, &child2],
        )
    })
    .unwrap();
    h.until("the second child is flagged", |h| {
        h.col(&format!(
            "SELECT stalled FROM chat_activity WHERE chat_id = '{child2}'"
        )) == ["1"]
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        h.col(&format!(
            "SELECT count(*) FROM submissions WHERE chat_id = '{idle}'"
        )),
        ["0"],
        "no turn is opened in an idle parent"
    );

    // A chat whose own helpers (tool servers, say) keep its process group at three from the
    // start still goes silent at the ordinary limit; only a group that grows past what it
    // began with (a build left running) stretches the limit and clears the flag.
    h.spawner.tree_at_launch.store(3, Ordering::SeqCst);
    let (c3, _, w3) = running_turn(&mut h).await;
    let flag3 = |h: &H| {
        h.col(&format!(
            "SELECT stalled FROM chat_activity WHERE chat_id = '{c3}'"
        ))
    };
    h.until("silent at the ordinary limit", |h| flag3(h) == ["1"])
        .await;
    w3.tree.store(4, Ordering::SeqCst);
    h.until("a grown group stretches the limit", |h| flag3(h) == ["0"])
        .await;
}

/// A child that ends a turn without having reported (its last reply is a tool call printed as
/// text) tells its parent once, even when the parent is idle: an idle parent is the one that
/// would otherwise wait for ever. A turn that closes normally says nothing, and the next
/// unfinished turn is a new spell with a new note.
#[tokio::test(start_paused = true)]
async fn a_child_that_ends_its_turn_unfinished_tells_its_parent_once_per_spell() {
    let mut h = harness();
    let parent = h.create().await;
    let (child, _, mut w) = running_turn(&mut h).await;
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET parent_chat_id = ?1 WHERE id = ?2",
            [&parent, &child],
        )
    })
    .unwrap();
    let notes = |h: &H| {
        h.col(&format!(
            "SELECT text FROM submissions WHERE chat_id = '{parent}'              AND text LIKE 'Helm noticed:%ended its turn without reporting%'"
        ))
    };
    // The first turn ends with a blank reply: the idle parent is told, once.
    w.emit(json!({"type": "message_start", "message": {"id": "m1", "role": "assistant", "content": []}}))
        .await;
    w.emit(json!({"type": "message_end", "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "  "}], "status": "complete"}}))
        .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("the parent was told", |h| notes(h).len() == 1)
        .await;
    assert!(notes(&h)[0].contains("no closing reply"), "{:?}", notes(&h));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(notes(&h).len(), 1, "once per spell");
    // A turn that closes with words says nothing.
    finished_turn(&h, &mut w, &child, "again", "m2", "Done: all twelve pass.").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(notes(&h).len(), 1, "a normal close is not reported");
    // The next unfinished turn is a new spell.
    finished_turn(&h, &mut w, &child, "once more", "m3", "  ").await;
    h.until("a second note", |h| notes(h).len() == 2).await;
}

/// A local model that writes its tool call out as text in its reply does nothing: the chat is
/// sent one line to make the call itself, and a second such turn right after raises the flag and
/// tells the parent. A reply that explains the format, and a turn on a Claude model, are left
/// alone.
#[tokio::test(start_paused = true)]
async fn a_local_turn_that_writes_its_tool_call_as_text_is_nudged_once_then_flagged() {
    const MARKUP: &str = "<tool_call>
<function=Bash>
<parameter=command>
ls
</parameter>
</function>
</tool_call>";
    let mut h = harness();
    h.rt.set_local_models(Arc::new(FakeLocal {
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
    }));
    let parent = h.create().await;
    let chat = h.create().await;
    h.call(
        "chat_set_model",
        json!({"chatId": &chat, "model": "local/ollama/qwen3:8b"}),
    )
    .await
    .unwrap();
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET parent_chat_id = ?1 WHERE id = ?2",
            [&parent, &chat],
        )
    })
    .unwrap();
    let nudges = |h: &H| {
        h.col(&format!(
            "SELECT COUNT(*) FROM submissions WHERE chat_id = '{chat}'              AND text LIKE '%tool call written out as text%'"
        ))
    };
    let flags = |h: &H| {
        h.col(&format!(
            "SELECT question FROM chat_flags WHERE chat_id = '{chat}'"
        ))
    };
    let notes = |h: &H| {
        h.col(&format!(
            "SELECT COUNT(*) FROM submissions WHERE chat_id = '{parent}'              AND text LIKE 'Helm noticed:%tool calls came out as text%'"
        ))
    };
    h.send(&chat, "list the files", "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let turn = |w: FakeWorker, mid: &'static str, text: &'static str| async move {
        w.emit(json!({"type": "agent_start"})).await;
        w.emit(json!({"type": "message_start", "message": {"id": mid, "role": "assistant", "content": []}}))
            .await;
        w.emit(json!({"type": "message_end", "message": {"id": mid, "role": "assistant", "content": [{"type": "text", "text": text}], "status": "complete"}}))
            .await;
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        w
    };
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    let mut w = turn(w, "m1", MARKUP).await;
    // One nudge goes out, as the next prompt; the chat is not flagged yet.
    let p = w.expect("prompt").await;
    assert!(
        p["text"]
            .as_str()
            .unwrap()
            .contains("tool call written out as text"),
        "{p}"
    );
    assert!(flags(&h).is_empty() && notes(&h) == ["0"]);
    ack(&w, &p).await;
    let mut w = turn(w, "m2", MARKUP).await;
    // Markup again right after the nudge: the flag and the note to the parent, and no third try.
    h.until("flagged", |h| flags(h).len() == 1).await;
    assert!(
        flags(&h)[0].contains("tool calls failed"),
        "{:?}",
        flags(&h)
    );
    h.until("the parent was told", |h| notes(h) == ["1"]).await;
    assert!(w.no_command_for(Duration::from_millis(300)).await.is_none());
    assert_eq!(nudges(&h), ["1"], "one nudge only");
    // A turn that explains the format is left alone.
    h.send(&chat, "how do I write a call?", "default").await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    let mut w = turn(
        w,
        "m3",
        "Write it like this:
```
<tool_call>{}</tool_call>
```
and send it as the reply.",
    )
    .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    assert!(w.no_command_for(Duration::from_millis(300)).await.is_none());
    assert_eq!(nudges(&h), ["1"], "an explanation is not nudged");
}

/// A muted chat leaves the badge and every group, but keep-awake still counts it.
#[tokio::test(start_paused = true)]
async fn a_muted_chat_is_out_of_the_badge_but_still_busy() {
    let mut h = harness();
    let (chat, _, w) = running_turn(&mut h).await;
    w.emit(json!({"type": "extension_ui_request", "id": "ui-1", "method": "select", "attention": "approval",
                  "title": "Run ls?", "options": ["Allow once", "Deny"]}))
        .await;
    h.until("needs you", |h| {
        h.events("attention")
            .last()
            .is_some_and(|e| e["summary"]["badge"] == 1)
    })
    .await;
    let m = h
        .call("chat_mute", json!({"chatId": chat, "muted": true}))
        .await
        .unwrap();
    assert_eq!(m["muted"], true);
    let a = h.call("attention_get", json!({})).await.unwrap();
    assert_eq!(
        (a["badge"].as_u64(), a["busy"].as_u64()),
        (Some(0), Some(1))
    );
    assert!(a["needsYou"].as_array().unwrap().is_empty());
    assert!(
        a["running"].as_array().unwrap().is_empty(),
        "the tray leaves it out"
    );
    h.call("chat_mute", json!({"chatId": chat, "muted": false}))
        .await
        .unwrap();
    let a = h.call("attention_get", json!({})).await.unwrap();
    assert_eq!(a["badge"], 1);
}

async fn badge_of(h: &H) -> Value {
    h.call("attention_get", json!({})).await.unwrap()["badge"].clone()
}

/// Addressing or snoozing takes a chat out of the groups until new activity.
#[tokio::test(start_paused = true)]
async fn addressed_and_snoozed_chats_leave_the_groups() {
    let h = harness();
    let chat = h.create().await;
    h.call("unread_mark", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(badge_of(&h).await, 1);
    let soon = helm_core::now_ms() + 60_000;
    h.call("attention_snooze", json!({"chatId": chat, "until": soon}))
        .await
        .unwrap();
    assert_eq!(badge_of(&h).await, 0, "snoozed");
    let bad = h
        .call("attention_snooze", json!({"chatId": chat, "until": 5}))
        .await
        .unwrap_err();
    assert_eq!(bad.code, "bad_args");
    h.call("attention_snooze", json!({"chatId": chat, "until": null}))
        .await
        .unwrap();
    assert_eq!(badge_of(&h).await, 1, "unsnoozed");
    tokio::time::sleep(Duration::from_millis(5)).await;
    h.call("attention_address", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(badge_of(&h).await, 0, "addressed");
    // New activity (a draft saved is a chat change) brings it back.
    tokio::time::sleep(Duration::from_millis(5)).await;
    h.call(
        "draft_save",
        json!({"chatId": chat, "text": "x", "revision": helm_core::now_ms() + 10}),
    )
    .await
    .unwrap();
    assert_eq!(badge_of(&h).await, 1, "activity resurfaces it");
}

/// The chat's open-item state: one small blob holding the transcript cards it has opened
/// and whether its sidebar row is expanded, so the chat shows the same on every PC. Writes
/// merge field by field (the sidebar's toggle and the cards never erase each other); folded
/// is the default, stored as no state.
async fn set_sidebar(h: &H, chat: &str, state: Value) -> Result<Value, helm_ipc::ApiError> {
    h.call(
        "chat_set_sidebar_state",
        json!({"chatId": chat, "state": state}),
    )
    .await
}

#[tokio::test(start_paused = true)]
async fn sidebar_state_follows_the_chat() {
    let h = harness();
    let chat = h.create().await;
    let col = || {
        h.col(&format!(
            "SELECT sidebar_state FROM chats WHERE id = '{chat}'"
        ))
    };
    let set = |state: Value| set_sidebar(&h, &chat, state);
    // A new chat holds no state: the record leaves it out and the column is NULL.
    let g = h.call("chat_get", json!({"chatId": &chat})).await.unwrap();
    assert!(
        g["chat"]["sidebarState"].is_null(),
        "a new chat is all folded"
    );
    assert_eq!(col(), ["NULL"]);
    // Opening a card stores the state and answers with the fresh record.
    let r = set(json!({"v": 1, "openCards": [42]})).await.unwrap();
    assert_eq!(r["sidebarState"]["openCards"], json!([42]));
    assert_eq!(col(), ["{\"v\":1,\"openCards\":[42]}"]);
    // Every window hears it from the chat's own record. No refresh: that would re-read the newest
    // page and drop the older ones a reader has scrolled up through.
    assert_eq!(
        h.events("chat").last().unwrap()["chat"]["sidebarState"]["openCards"],
        json!([42])
    );
    assert!(h.events("refresh").is_empty());
    // The sidebar's toggle merges: expanding keeps the opened cards...
    set(json!({"v": 1, "expanded": true})).await.unwrap();
    assert_eq!(col(), ["{\"v\":1,\"expanded\":true,\"openCards\":[42]}"]);
    // ...and a card patch keeps the row's expansion.
    set(json!({"v": 1, "openCards": [42, 7]})).await.unwrap();
    assert_eq!(col(), ["{\"v\":1,\"expanded\":true,\"openCards\":[42,7]}"]);
    // Folding the row is a real sentence: it drops the expanded flag but keeps the cards.
    set(json!({"v": 1, "expanded": false})).await.unwrap();
    assert_eq!(col(), ["{\"v\":1,\"openCards\":[42,7]}"]);
    // An empty card list folds every card; with nothing open at all the row stores null.
    set(json!({"v": 1, "openCards": []})).await.unwrap();
    assert_eq!(col(), ["NULL"]);
    // null resets whatever was there.
    set(json!({"v": 1, "expanded": true, "openCards": [1]}))
        .await
        .unwrap();
    set(Value::Null).await.unwrap();
    assert_eq!(col(), ["NULL"]);
    // A write that changes nothing leaves the row alone, and a write that does changes
    // nothing else: opening a card is not activity, so `updated_at` never moves.
    let stamp = || {
        h.col(&format!("SELECT updated_at FROM chats WHERE id = '{chat}'"))
            .pop()
            .unwrap()
    };
    let before = stamp();
    set(json!({"v": 1, "openCards": [3]})).await.unwrap();
    assert_ne!(col(), ["NULL"]);
    assert_eq!(stamp(), before, "the state write leaves the age alone");
    let r = set(json!({"v": 1, "openCards": [3]})).await.unwrap();
    assert_eq!(r["sidebarState"]["openCards"], json!([3]));
    assert_eq!(stamp(), before, "an equal write is a no-op");
    // The chat_get answer carries the state whole.
    let g = h.call("chat_get", json!({"chatId": &chat})).await.unwrap();
    assert_eq!(g["chat"]["sidebarState"]["openCards"], json!([3]));
    // Refusals: unknown chat; a version this build cannot read; a negative card id; an
    // over-long card list. A call naming no state is not a refusal: it reads as the null.
    let e = h
        .call(
            "chat_set_sidebar_state",
            json!({"chatId": "nope", "state": {"v": 1, "expanded": true}}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, "not_found");
    assert_eq!(
        set(json!({"v": 2, "expanded": true}))
            .await
            .unwrap_err()
            .code,
        "bad_args"
    );
    assert_eq!(
        set(json!({"v": 1, "openCards": [-1]}))
            .await
            .unwrap_err()
            .code,
        "bad_args"
    );
    let many: Vec<i64> = (0..257).collect();
    assert_eq!(
        set(json!({"v": 1, "openCards": many}))
            .await
            .unwrap_err()
            .code,
        "bad_args"
    );
    // A call that names no state reads as the null: everything folded again.
    set(json!({"v": 1, "expanded": true})).await.unwrap();
    let r = h
        .call("chat_set_sidebar_state", json!({"chatId": &chat}))
        .await
        .unwrap();
    assert!(
        r["sidebarState"].is_null(),
        "a call naming no state is the reset"
    );
    assert_eq!(col(), ["NULL"]);
}

/// A stalled flag the host died with is cleared by startup recovery, so the next turn's
/// output leaves it clear; an idle chat never reads as stalled.
#[tokio::test(start_paused = true)]
async fn a_stalled_flag_left_by_a_crash_is_cleared_and_never_shows_on_an_idle_chat() {
    let mut h = harness();
    let chat = h.create().await;
    let seed = |h: &H| {
        h.db.write(|tx| {
            tx.execute(
                "INSERT INTO chat_activity(chat_id, last_activity_at, stalled) VALUES (?1, 0, 1)
                 ON CONFLICT(chat_id) DO UPDATE SET stalled = 1",
                [&chat],
            )
        })
        .unwrap();
    };
    seed(&h);
    let got = h.call("chat_get", json!({"chatId": chat})).await.unwrap();
    assert_eq!(
        got["chat"]["stalled"], false,
        "an idle chat never reads stalled"
    );
    let a = h.call("attention_get", json!({})).await.unwrap();
    assert_eq!(a["stalled"], json!([]));

    // "Restart": startup recovery runs before any actor exists.
    helm_core::recovery::run(&h.db, &crate::schema::tests::registry()).unwrap();
    let flag = |h: &H| {
        h.col(&format!(
            "SELECT stalled FROM chat_activity WHERE chat_id = '{chat}'"
        ))
    };
    assert_eq!(flag(&h), ["0"]);

    h.send(&chat, "go", "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    h.until("running", |h| h.status(&chat) == "running").await;
    w.emit(json!({"type": "message_start", "message": {"id": "m1", "role": "assistant", "content": []}}))
        .await;
    // The stall window is parked above this test's whole span (see `harness_with_services`), so
    // no upkeep tick can re-flag the chat while it runs. The flag still reading 0 says recovery
    // cleared it and the new turn left it clear; the old 100 ms sleep here only raced the
    // actor's scheduling and could prove nothing either way.
    assert_eq!(
        flag(&h),
        ["0"],
        "output during the next turn leaves it clear"
    );
    let a = h.call("attention_get", json!({})).await.unwrap();
    assert_eq!(
        a["stalled"],
        json!([]),
        "not counted as stalled from the start"
    );
}

#[tokio::test(start_paused = true)]
async fn the_idle_check_flags_a_quiet_chat_once_and_new_activity_clears_it() {
    let h = harness();
    let chat = h.create().await;
    let quiet_since = helm_core::now_ms() - 20 * 60_000;
    h.db.write(|tx| {
        tx.execute("UPDATE chats SET updated_at = ?1 WHERE id = ?2", rusqlite::params![quiet_since, chat])?;
        tx.execute(
            "INSERT INTO messages(chat_id, source_key, role, text, timestamp) VALUES (?1, 'u1', 'user', 'finish the migration', ?2)",
            rusqlite::params![chat, quiet_since],
        )
    })
    .unwrap();
    *h.spawner.triage.lock().unwrap() =
        Ok((true, "The migration still fails on the last step.".into()));
    let jobs = || h.spawner.triage_jobs.lock().unwrap().len();
    let flagged = || h.rt.attention().unwrap().flagged;
    // Wide like `H::until`: the verdict rides a helper thread and an actor write, both of which
    // a saturated machine can delay by tens of seconds.
    let wait_for = |want: usize| async move {
        for _ in 0..2_000 {
            if flagged().len() == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!("expected {want} flagged chats");
    };

    crate::triage::pass(&h.rt.sh);
    wait_for(1).await;
    let s = h.rt.attention().unwrap();
    assert_eq!(
        (s.badge, s.flagged[0].kind),
        (1, crate::types::AttentionKind::Triage)
    );
    assert_eq!(
        s.flagged[0].reason,
        "The migration still fails on the last step."
    );
    let job = h.spawner.triage_jobs.lock().unwrap()[0].clone();
    assert_eq!(job["turns"][0]["text"], "finish the migration");
    assert_eq!(job["status"], "idle");

    // Once per quiet stretch (the 30 s gap and the checked stamp both say no).
    crate::triage::pass(&h.rt.sh);
    assert_eq!(jobs(), 1);

    // Triage off hides the flag; on again, it is back; new activity clears it for good.
    let set = |v: Value| {
        h.db.write(|tx| helm_core::prefs::set_generic(tx, "taskTriage", &v))
            .unwrap()
    };
    set(json!({"enabled": false, "delayMinutes": 15, "prompt": null}));
    assert!(flagged().is_empty());
    set(json!({"enabled": true, "delayMinutes": 15, "prompt": null}));
    assert_eq!(flagged().len(), 1);
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET updated_at = ?1 WHERE id = ?2",
            rusqlite::params![helm_core::now_ms(), chat],
        )
    })
    .unwrap();
    assert!(
        flagged().is_empty(),
        "the verdict was for the earlier activity"
    );
}
