//! Rolling over, and a chat archiving itself.

use super::*;

/// Roll over asks the agent for a hand-off, starts a successor in the same folder whose first
/// message carries it, archives the old chat and opens the new one. A chat with no reply, or one
/// that is working, is refused.
#[tokio::test(start_paused = true)]
async fn roll_over_hands_the_work_to_a_successor_and_archives_the_old_chat() {
    let mut h = harness();
    let chat = h.create().await;
    let none = h
        .call("chat_roll_over", json!({"chatId": chat}))
        .await
        .unwrap_err();
    assert!(none.message.contains("no replies"), "{}", none.message);
    let (sid, _) = h.send(&chat, "build the thing", "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    echo(&w, &sid).await;
    reply(&h, &w, "msg_1", "Built part one.").await;
    let busy = h
        .call("chat_roll_over", json!({"chatId": chat}))
        .await
        .unwrap_err();
    assert!(busy.message.contains("working"), "{}", busy.message);
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    // The chat belongs to someone other than the home person, and is shown to a second profile.
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chats SET profile_id = 'p-sam' WHERE id = ?1",
            [&chat],
        )?;
        tx.execute(
            "INSERT INTO chat_shares(chat_id, profile_id) VALUES (?1, 'p-ann')",
            [&chat],
        )
    })
    .unwrap();

    let started = h
        .call("chat_roll_over", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(started["started"], true);
    let p = w.expect("prompt").await;
    assert!(p["text"].as_str().unwrap().contains("rolled over"));
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    let text = "Goal: finish it. Left to do: part two.";
    w.emit(json!({"type": "message_start", "message": {"id": "msg_2", "role": "assistant", "content": []}}))
        .await;
    w.emit(json!({"type": "message_end", "message": {"id": "msg_2", "role": "assistant", "content": [{"type": "text", "text": text}], "status": "complete"}}))
        .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;

    let mut w2 = h.worker().await;
    w2.ready().await;
    let first = w2.expect("prompt").await;
    let text = first["text"].as_str().unwrap();
    assert!(
        text.contains(&chat) && text.contains("Left to do: part two."),
        "{text}"
    );
    // The successor's first turn is already under the old chat's person, not the home profile.
    let succ = h.col(&format!(
        "SELECT chat_id FROM chat_succession WHERE predecessor_id = '{chat}'"
    ))[0]
        .clone();
    assert_eq!(
        h.col(&format!(
            "SELECT profile_id || '/' || (SELECT group_concat(profile_id) FROM chat_shares WHERE chat_id = '{succ}') FROM chats WHERE id = '{succ}'"
        )),
        ["p-sam/p-ann"],
        "the owner and shares are set before the first turn"
    );
    h.until("old chat archived", |h| {
        h.col(&format!("SELECT archived FROM chats WHERE id = '{chat}'")) == ["1"]
    })
    .await;
    h.until("new chat opened", |h| {
        !h.events("shell_open_chat").is_empty()
    })
    .await;
    let opened = h.events("shell_open_chat").remove(0);
    let new = opened["chatId"].as_str().unwrap().to_owned();
    assert_ne!(new, chat);
    assert_eq!(
        opened["ifViewing"].as_str(),
        Some(chat.as_str()),
        "the window follows only while the old chat is still on screen"
    );
    // The successor keeps the old chat's title exactly: same work, same name, no marker.
    let old_title = h.col(&format!("SELECT title FROM chats WHERE id = '{chat}'"))[0].clone();
    assert!(!old_title.is_empty());
    assert_eq!(
        h.col(&format!("SELECT title FROM chats WHERE id = '{new}'")),
        [old_title.as_str()],
        "the successor carries the old chat's title as it is"
    );
    assert_eq!(
        opened["title"].as_str(),
        Some(old_title.as_str()),
        "the notice names the successor by that title: {opened:?}"
    );
    assert_eq!(
        h.col(&format!("SELECT project_id = (SELECT project_id FROM chats WHERE id = '{chat}') FROM chats WHERE id = '{new}'")),
        ["1"]
    );
    // The roll over ended in one write: the old chat archived and both sessions linked into
    // one stack, named for the oldest of them.
    assert_eq!(
        h.col(&format!(
            "SELECT COALESCE(next_session_id = '{new}', 0) FROM chats WHERE id = '{chat}'"
        )),
        ["1"],
        "the archived chat's row points at its successor"
    );
    assert_eq!(
        h.col(&format!(
            "SELECT COALESCE(prev_session_id = '{chat}', 0) || '/' || COALESCE(next_session_id, 'x') FROM chats WHERE id = '{new}'"
        )),
        ["1/x"],
        "the successor points back and is the stack's newest session"
    );
    assert_eq!(
        h.col(&format!(
            "SELECT stack_id FROM chats WHERE id IN ('{chat}', '{new}') ORDER BY created_at"
        )),
        [chat.as_str(), chat.as_str()],
        "both sessions carry one stack id, named for the oldest"
    );
    // One call from either session gives the whole stack, oldest first, with the newest named.
    let stack = h.call("chat_stack", json!({"chatId": chat})).await.unwrap();
    assert_eq!(stack["stackId"].as_str(), Some(chat.as_str()));
    assert_eq!(stack["latestId"].as_str(), Some(new.as_str()));
    let listed: Vec<&str> = stack["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(listed, [chat.as_str(), new.as_str()]);
    // The successor's window still shows only the successor's rows...
    let own = h
        .call("transcript_page", json!({"chatId": new}))
        .await
        .unwrap();
    let texts = |page: &Value| -> Vec<String> {
        page["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["text"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    assert!(
        !texts(&own).iter().any(|t| t.contains("Built part one")),
        "the newest session's page stays inside the session"
    );
    // ...and one stack page from it reads the whole chat: it runs on into the archived
    // session in one order and marks where they meet. (The successor's first turn is still
    // running, so its session has only the hand-off message; the page reaches the archived
    // session's words in the same call.)
    let p1 = h
        .call("transcript_page", json!({"chatId": new, "stack": true}))
        .await
        .unwrap();
    let p1_texts = texts(&p1);
    assert!(
        p1_texts.iter().any(|t| t.contains("Built part one")),
        "the archived session's words keep their text: {p1_texts:?}"
    );
    assert!(
        p1_texts.first().unwrap().contains("build the thing"),
        "the page starts at the stack's first message"
    );
    assert_eq!(
        p1["hasNewer"],
        json!(false),
        "the window's newest row ends the page"
    );
    let ids: Vec<i64> = p1["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_i64().unwrap())
        .collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len(), "no row comes back twice");
    let marks = p1["sessionMarks"].as_array().unwrap();
    assert_eq!(marks.len(), 1, "one boundary between the two sessions");
    assert_eq!(marks[0]["sessionId"].as_str(), Some(chat.as_str()));
    assert_eq!(marks[0]["title"].as_str(), Some(old_title.as_str()));
    // The whole stack fit in one page, so there is no older page to ask for.
    assert!(
        p1["olderCursor"].is_null(),
        "the walk reached the stack's start: {}",
        p1["olderCursor"]
    );
    // Find reaches a word only the archived session has, from the newest window.
    let found = h
        .call("stack_find", json!({"chatId": new, "query": "part one"}))
        .await
        .unwrap();
    let hits = found["rows"].as_array().unwrap();
    assert!(!hits.is_empty(), "the oldest session answers");
    assert!(
        hits.iter()
            .all(|r| r["sessionId"].as_str() == Some(chat.as_str())),
        "the word sits in the archived session: {hits:?}"
    );
    // A jump into the archived session centres there and runs on to the newer session: the
    // one window reaches through the stack from any entry point.
    let first_old = h.col(&format!(
        "SELECT id FROM messages WHERE chat_id = '{chat}' AND text LIKE 'build the thing%'"
    ))[0]
        .parse::<i64>()
        .unwrap();
    let jumped = h
        .call(
            "transcript_page",
            json!({"chatId": new, "stack": true, "around": first_old}),
        )
        .await
        .unwrap();
    let jumped_texts = texts(&jumped);
    assert!(jumped_texts.first().unwrap().contains("build the thing"));
    assert!(
        jumped_texts.iter().any(|t| t.contains("part two")),
        "the jump's page runs past the successor boundary"
    );
    assert!(!jumped["sessionMarks"].as_array().unwrap().is_empty());
    // An order to send a message that has since moved to the successor, reaching the old chat
    // (or any other), leaves it alone: sent from there it would read "Sending" for good.
    let bystander = h.create().await;
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('moved', ?1, 'late', 'saved', 1)",
            [&new],
        )
    })
    .unwrap();
    for other in [&chat, &bystander] {
        h.rt.command(other, crate::actor::Cmd::Dispatch("moved".into()))
            .unwrap();
    }
    let_pass(Duration::from_millis(200)).await;
    assert_eq!(
        h.col("SELECT state || ' ' || (SELECT count(*) FROM messages WHERE source_key = 'u:moved') FROM submissions WHERE id = 'moved'"),
        ["saved 0"]
    );
}

/// One host-tool call from a chat's worker, answered as the worker reads it.
async fn worker_call(
    h: &H,
    w: &FakeWorker,
    chat: &str,
    call: &str,
    op: &str,
    args: Value,
) -> Value {
    let id = uuid::Uuid::new_v4().to_string();
    let dir = crate::hostcalls::tools_dir(&h.profile.path(""), chat).join(&id);
    std::fs::create_dir_all(&dir).unwrap();
    w.emit(
        json!({"type": "chat_request", "id": id, "operation": op, "args": args,
                  "caller": {"child": false, "toolCallId": call}}),
    )
    .await;
    for _ in 0..500 {
        if let Ok(b) = std::fs::read(dir.join("response.json")) {
            return serde_json::from_slice(&b).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no answer to {op}");
}

/// The host tools a chat calls in these tests, answered by the harness's own ops.
fn with_host_tools(h: &H) {
    let mut reg = helm_hosttools::HostToolRegistry::new();
    crate::tools::register_host_tools(&mut reg);
    let merged = helm_hosttools::surface::FACADES;
    reg.facade(*merged.iter().find(|f| f.name == "app_chat").unwrap());
    h.rt.attach_host(crate::hostcalls::HostSeam {
        ctx: h.api.ctx().clone(),
        tools: Arc::new(helm_hosttools::HostTools::new(Arc::new(reg)).with_ops(h.api.clone())),
        lines: Arc::new(helm_hosttools::WorkerLines::new()),
    });
}

/// One step of the model: a message that makes `calls` (id, tool, arguments), each then running
/// under the source the worker works out for it.
async fn step(w: &FakeWorker, message: &str, calls: &[(&str, &str, &Value)]) {
    let content: Vec<Value> = calls
        .iter()
        .map(|(id, name, args)| json!({"type": "toolCall", "id": id, "name": name, "arguments": args}))
        .collect();
    w.emit(json!({"type": "message_end", "message": {"id": message, "role": "assistant", "status": "complete", "content": content}}))
        .await;
    for (id, name, args) in calls {
        let source = match name.strip_prefix("mcp__").and_then(|n| n.split_once("__")) {
            Some(("helm", "app_mcp_call")) => {
                json!({"kind": "mcp", "server": "MCP", "tool": args["name"]})
            }
            Some(("helm", tool)) => json!({"kind": "host", "server": "Helm", "tool": tool}),
            Some((server, tool)) => json!({"kind": "mcp", "server": server, "tool": tool}),
            None => json!({"kind": "native", "server": "Claude Code", "tool": name}),
        };
        w.emit(json!({"type": "tool_execution_start", "toolCallId": id, "toolName": name, "args": args, "toolSource": source, "stoppable": false}))
            .await;
    }
}

/// A call of the step came back, with `error` when it failed.
async fn returned(w: &FakeWorker, id: &str, name: &str, error: Option<&str>) {
    w.emit(json!({"type": "tool_execution_end", "toolCallId": id, "toolName": name, "result": {"text": error.unwrap_or("{\"delivered\":true}")}, "isError": error.is_some()}))
        .await;
}

/// The chat archives itself through `tool`, alone in its step. Answers what the tool said.
async fn archives_itself(h: &H, w: &FakeWorker, chat: &str, tool: &str) -> Value {
    let args = json!({"action": "archive", "chatId": chat, "archived": true});
    step(w, "msg_archive", &[("tc_archive", tool, &args)]).await;
    let answer = worker_call(
        h,
        w,
        chat,
        "tc_archive",
        "app_set_chat_archived",
        json!({"chatId": chat}),
    )
    .await;
    returned(w, "tc_archive", tool, None).await;
    answer
}

const ARCHIVE: &str = "mcp__helm__app_set_chat_archived";
/// How a call to a chat that does not exist fails.
const NO_CHAT: &str = "There is no chat with that id.";

/// The notices that say why `chat` was not archived.
fn stays_open(chat: &str) -> String {
    format!(
        "SELECT text FROM messages WHERE chat_id = '{chat}' AND role = 'context' AND text LIKE 'This chat was not archived%'"
    )
}

/// A chat that archives itself in the same step as another call is archived once its turn is
/// over, and only if that call worked. A hand-off message sent beside the archive lands, and the
/// chat is archived after; a call that failed, or had not come back when the turn ended, leaves
/// the chat open with a notice that names the call and why. A call that failed in an earlier
/// step of the turn does the same, unless a later call of the same tool went through.
#[tokio::test(start_paused = true)]
async fn a_chat_archiving_itself_waits_for_the_other_calls_of_its_step() {
    let mut h = harness();
    with_host_tools(&h);
    let receiver = h.create().await;
    let missing = uuid::Uuid::new_v4().to_string();
    // (the call made beside the archive, the chat it messages, what the notice must say)
    for (label, to, notice) in [
        ("worked", receiver.as_str(), ""),
        (
            "failed",
            missing.as_str(),
            "app_send_message failed (There is no chat with that id.",
        ),
        (
            "unfinished",
            "",
            "Bash was still running when the agent stopped",
        ),
    ] {
        let (chat, _, w) = running_turn(&mut h).await;
        let (send_tool, send_args) = match label {
            "unfinished" => ("Bash", json!({"command": "sleep 600"})),
            _ => (
                "mcp__helm__app_send_message",
                json!({"chatId": to, "message": "Ana's hand-off", "kind": "completed", "mode": "steer"}),
            ),
        };
        let archive_args = json!({"chatId": chat, "archived": true});
        step(
            &w,
            "msg_step",
            &[
                ("tc_send", send_tool, &send_args),
                ("tc_archive", ARCHIVE, &archive_args),
            ],
        )
        .await;
        let (sent, archive) = if label == "unfinished" {
            let archive = worker_call(
                &h,
                &w,
                &chat,
                "tc_archive",
                "app_set_chat_archived",
                archive_args,
            )
            .await;
            (None, archive)
        } else {
            let (sent, archive) = tokio::join!(
                worker_call(
                    &h,
                    &w,
                    &chat,
                    "tc_send",
                    "app_send_message",
                    send_args.clone()
                ),
                worker_call(
                    &h,
                    &w,
                    &chat,
                    "tc_archive",
                    "app_set_chat_archived",
                    archive_args
                )
            );
            (Some(sent), archive)
        };
        assert_eq!(archive["ok"], true, "{label}: {archive}");
        assert_eq!(archive["result"]["archivePending"], true, "{label}");
        if let Some(sent) = &sent {
            let error = (sent["ok"] != true).then(|| sent["error"].as_str().unwrap_or_default());
            returned(&w, "tc_send", send_tool, error).await;
        }
        returned(&w, "tc_archive", ARCHIVE, None).await;
        let archived = format!("SELECT archived FROM chats WHERE id = '{chat}'");
        assert_eq!(
            h.col(&archived),
            ["0"],
            "{label}: held until the turn is over"
        );
        // The worker ends the turn once the step has returned.
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        let notices = stays_open(&chat);
        if label == "worked" {
            h.until("archived once the turn is over", |h| {
                h.col(&archived) == ["1"]
            })
            .await;
            assert_eq!(
                h.col(&format!(
                    "SELECT COUNT(*) FROM submissions WHERE chat_id = '{receiver}' AND text LIKE '%Ana''s hand-off%'"
                )),
                ["1"],
                "the hand-off landed"
            );
            assert!(h.col(&notices).is_empty());
            // The receiving chat was started by the message: take its worker out of the way.
            let _receiver_worker = h.worker().await;
        } else {
            h.until("a notice names the call", |h| !h.col(&notices).is_empty())
                .await;
            let text = h.col(&notices).remove(0);
            assert!(text.contains(notice), "{label}: {text}");
            assert!(text.contains("It stays open"), "{label}: {text}");
            assert_eq!(h.col(&archived), ["0"], "{label}: stays open");
        }
    }

    // The whole turn counts, not only the archive's own step: a call that failed in an earlier step
    // keeps the chat open, unless a later one did the same thing to the same target or the failure
    // lost nothing.
    let send = "mcp__helm__app_send_message";
    let chat_tool = "mcp__helm__app_chat";
    let generic = "mcp__helm__app_mcp_call";
    let update = |chat: &str| json!({"action": "update", "chatId": chat});
    let hand_off = |chat: &str| json!({"chatId": chat, "message": "Ana's hand-off"});
    // Long enough that the row keeps only part of the arguments.
    let long_hand_off =
        |chat: &str| json!({"chatId": chat, "message": "Ana's hand-off. ".repeat(400)});
    let complete = |summary: &str| json!({"name": "mcp_agent_standup_complete_item_0123456789ab", "arguments": {"id": "a1", "summary": summary}});
    let long_summary = "Built and tested. ".repeat(420);
    // (label, the earlier calls as (tool, arguments, error), the tool the archive call is made
    // with, the call the notice names when the chat stays open)
    type Call<'a> = (&'a str, Value, Option<&'a str>);
    let rows: Vec<(&str, Vec<Call>, &str, Option<&str>)> = vec![
        (
            "a long hand-off retried to the same chat",
            vec![
                (send, long_hand_off("ben"), Some(NO_CHAT)),
                (send, long_hand_off("ben"), None),
            ],
            ARCHIVE,
            None,
        ),
        (
            "a long hand-off retried to a different chat",
            vec![
                (send, long_hand_off("ben"), Some(NO_CHAT)),
                (send, long_hand_off("cy"), None),
            ],
            ARCHIVE,
            Some("app_send_message"),
        ),
        (
            "a hand-off that failed and was not retried",
            vec![(send, hand_off("ben"), Some(NO_CHAT))],
            ARCHIVE,
            Some("app_send_message"),
        ),
        (
            "a retry of an action on a different chat",
            vec![
                (chat_tool, update("ben"), Some(NO_CHAT)),
                (chat_tool, update("cy"), None),
            ],
            ARCHIVE,
            Some("app_chat"),
        ),
        (
            "a failed update, then the archive made through the same tool",
            vec![(chat_tool, update("ben"), Some(NO_CHAT))],
            chat_tool,
            Some("app_chat"),
        ),
        (
            "the same action retried on the same chat",
            vec![
                (chat_tool, update("ben"), Some(NO_CHAT)),
                (chat_tool, update("ben"), None),
            ],
            chat_tool,
            None,
        ),
        (
            "failures that lose nothing: the shell, a read, a call a hook refused",
            vec![
                (
                    "Bash",
                    json!({"command": "cargo test"}),
                    Some("exit code 1"),
                ),
                (
                    "mcp__helm__app_read_chat",
                    json!({"chatId": "ben"}),
                    Some(NO_CHAT),
                ),
                (
                    "mcp__notes__nudge",
                    json!({}),
                    Some("PreToolUse:mcp__notes__nudge hook error: use the notes tool"),
                ),
            ],
            chat_tool,
            None,
        ),
        (
            "an archive call that was refused, then this one",
            vec![(
                chat_tool,
                json!({"action": "archive", "chatId": "$self"}),
                Some(NO_CHAT),
            )],
            chat_tool,
            None,
        ),
        (
            "a board write that failed, then went through the generic tool",
            vec![
                (
                    "mcp__agent_standup__complete_item",
                    json!({"id": "a1"}),
                    Some(NO_CHAT),
                ),
                (generic, complete("Built."), None),
            ],
            chat_tool,
            None,
        ),
        (
            "a board write that never went through, with a report too long to keep",
            vec![(generic, complete(&long_summary), Some(NO_CHAT))],
            chat_tool,
            Some("agent_standup_complete_item"),
        ),
        (
            "a next chat that did not start",
            vec![(
                "mcp__helm__app_create_chat",
                json!({"title": "Part two"}),
                Some(NO_CHAT),
            )],
            ARCHIVE,
            Some("app_create_chat"),
        ),
        (
            "a question that was never asked",
            vec![(
                "mcp__helm__app_telegram_ask",
                json!({"question": "Go on?"}),
                Some(NO_CHAT),
            )],
            ARCHIVE,
            Some("app_telegram_ask"),
        ),
    ];
    for (label, calls, archive_tool, names) in rows {
        let (chat, _, w) = running_turn(&mut h).await;
        for (n, (name, mut args, error)) in calls.into_iter().enumerate() {
            if args["chatId"] == "$self" {
                args["chatId"] = json!(chat);
            }
            let id = format!("tc_{n}");
            step(&w, &format!("msg_{n}"), &[(id.as_str(), name, &args)]).await;
            returned(&w, &id, name, error).await;
        }
        let archive = archives_itself(&h, &w, &chat, archive_tool).await;
        assert_eq!(
            archive["result"]["archivePending"], true,
            "{label}: {archive}"
        );
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        let archived = format!("SELECT archived FROM chats WHERE id = '{chat}'");
        let notices = stays_open(&chat);
        match names {
            None => {
                h.until(label, |h| h.col(&archived) == ["1"]).await;
                assert!(h.col(&notices).is_empty(), "{label}");
                assert_eq!(
                    h.col(&format!(
                        "SELECT r.status || ' ' || c.status || ' ' || COALESCE(c.error, '-')
                         FROM chats c JOIN runs r ON r.chat_id = c.id WHERE c.id = '{chat}'"
                    )),
                    ["complete idle -"],
                    "{label}: it ended as finished"
                );
            }
            Some(tool) => {
                h.until(label, |h| !h.col(&notices).is_empty()).await;
                let text = h.col(&notices).remove(0);
                assert!(
                    text.contains(&format!(": {tool} failed (There is no chat with that id.")),
                    "{label}: {text}"
                );
                assert_eq!(h.col(&archived), ["0"], "{label}: it stays open");
            }
        }
    }
}

/// What else can happen between a chat archiving itself and its turn's end. A roll over asked for
/// in the same turn wins, whichever came first. A message the chat reads meanwhile is answered and
/// the chat stays, and so it does when it changes its mind. An archive that fails says so. A
/// helper that still runs is wound up first.
#[tokio::test(start_paused = true)]
async fn a_chat_on_its_way_out_can_still_be_kept() {
    let mut h = harness();
    with_host_tools(&h);
    let kept = "It stays open, so you can archive it again.";
    // (what happens, when the chat archives itself, what the notice says)
    for (event, archives, notice) in [
        ("roll over", "after", None),
        ("roll over", "before", None),
        (
            "message",
            "before",
            Some("a message arrived as it was closing"),
        ),
        ("changed mind", "before", None),
        ("changed mind, as text", "never", None),
        ("helper", "before", None),
        ("no archive", "before", Some(kept)),
    ] {
        let label = format!("{event}, archives itself {archives}");
        let (chat, _, mut w) = running_turn(&mut h).await;
        if archives == "before" {
            let answer = archives_itself(&h, &w, &chat, ARCHIVE).await;
            assert_eq!(
                answer["result"]["archivePending"], true,
                "{label}: {answer}"
            );
        }
        match event {
            "roll over" => {
                let tool = "mcp__helm__app_roll_over";
                step(&w, "msg_roll", &[("tc_roll", tool, &json!({}))]).await;
                let r = worker_call(&h, &w, &chat, "tc_roll", "app_roll_over", json!({})).await;
                assert_eq!(r["ok"], true, "{label}: {r}");
                returned(&w, "tc_roll", tool, None).await;
            }
            "message" => {
                let (sid, _) = h.send(&chat, "Wait, one more thing", "default").await;
                let p = w.expect("prompt").await;
                ack(&w, &p).await;
                w.emit(json!({"type": "submission_delivered", "submissionId": sid}))
                    .await;
                h.until("the message was read", |h| h.state(&sid) == "delivered")
                    .await;
            }
            "changed mind" | "changed mind, as text" => {
                let text = event != "changed mind";
                let archived = if text { json!("false") } else { json!(false) };
                let args = json!({"chatId": chat, "archived": archived});
                let r = worker_call(&h, &w, &chat, "tc_stay", "app_set_chat_archived", args).await;
                assert_eq!(r["ok"], !text, "{label}: {r}");
            }
            "helper" => {
                w.emit(json!({"type": "subagent_start", "toolCallId": "sa_1", "agentType": "coder", "name": "The parser", "description": "The parser", "assignment": "Write it.", "startedAt": 1}))
                    .await
            }
            _ => {
                h.db.write(|tx| {
                    tx.execute_batch(
                        "CREATE TRIGGER full BEFORE UPDATE OF archived ON chats
                         BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END",
                    )
                })
                .unwrap()
            }
        }
        if archives == "after" {
            let answer = archives_itself(&h, &w, &chat, ARCHIVE).await;
            assert!(
                answer["result"]["note"]
                    .as_str()
                    .is_some_and(|n| n.contains("rolling over")),
                "{label}: {answer}"
            );
        }
        if event == "roll over" {
            let text = "Goal: finish it. Left to do: part two.";
            w.emit(json!({"type": "message_end", "message": {"id": "msg_last", "role": "assistant", "content": [{"type": "text", "text": text}], "status": "complete"}}))
                .await;
        }
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        let archived = format!("SELECT archived FROM chats WHERE id = '{chat}'");
        let notices = stays_open(&chat);
        if event == "roll over" {
            h.until(&label, |h| h.col(&archived) == ["1"]).await;
            assert_eq!(
                h.col(&format!(
                    "SELECT COUNT(*) FROM chat_succession WHERE predecessor_id = '{chat}'"
                )),
                ["1"],
                "{label}: the work went on in a new chat"
            );
            let _successor = h.worker().await;
            assert!(h.col(&notices).is_empty(), "{label}");
            continue;
        }
        if event == "helper" {
            let ask = w.expect("prompt").await;
            let text = ask["text"].as_str().unwrap();
            assert!(text.contains("still working for you"), "{label}: {text}");
            ack(&w, &ask).await;
            w.emit(json!({"type": "agent_start"})).await;
            echo(&w, ask["submissionId"].as_str().unwrap()).await;
            w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
                .await;
            h.until(&label, |h| h.status(&chat) == "idle").await;
            assert_eq!(
                h.col(&archived),
                ["0"],
                "{label}: not before the helper ends"
            );
            w.emit(json!({"type": "subagent_end", "toolCallId": "sa_1", "status": "completed", "report": "saved"}))
                .await;
            h.until(&label, |h| h.col(&archived) == ["1"]).await;
            continue;
        }
        h.until(&label, |h| h.status(&chat) == "idle").await;
        if let Some(says) = notice {
            h.until(&label, |h| !h.col(&notices).is_empty()).await;
            let text = h.col(&notices).remove(0);
            assert!(text.contains(says), "{label}: {text}");
        } else {
            let_pass(Duration::from_millis(200)).await;
            assert!(h.col(&notices).is_empty(), "{label}");
        }
        assert_eq!(h.col(&archived), ["0"], "{label}: it stays open");
    }
}

/// A quiet chat grown past the roll-over setting runs the same flow the button runs, at the end
/// of its turn: the hand-off request goes out while the chat is idle, and the turn's end inside
/// that roll over is not itself a roll-over trigger (the in-flight guard holds).
#[tokio::test(start_paused = true)]
async fn a_chat_grown_past_the_setting_rolls_itself_over_at_its_turn_end() {
    let mut h = harness();
    attach_ops_host(&h);
    // Below what the setting allows, written straight, so the tiny test usage reaches it.
    h.db.write(|tx| helm_core::prefs::set_raw(tx, "rolloverTokens", &json!(100)))
        .unwrap();
    let chat = h.create().await;
    let (sid, _) = h.send(&chat, "build the thing", "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    echo(&w, &sid).await;
    // The reply's usage puts the chat at 462 tokens of context — over the setting.
    reply(&h, &w, "msg_1", "Built part one.").await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    let p = w.expect("prompt").await;
    assert!(
        p["text"].as_str().unwrap().contains("rolled over"),
        "the trigger asked for a hand-off at the turn's end"
    );
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "message_end", "message": {"id": "msg_2", "role": "assistant", "content": [{"type": "text", "text": "Goal: finish it. Left to do: part two."}], "status": "complete"}}))
        .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    let mut w2 = h.worker().await;
    w2.ready().await;
    let first = w2.expect("prompt").await;
    let text = first["text"].as_str().unwrap();
    assert!(
        text.contains(&chat) && text.contains("Left to do: part two."),
        "{text}"
    );
    h.until("old chat archived", |h| {
        h.col(&format!("SELECT archived FROM chats WHERE id = '{chat}'")) == ["1"]
    })
    .await;
    // The notice the old chat is left with: one sentence on screen, and the numbers the reader
    // hovers for ride in the row — the context it reached, the size it rolls over at, and its
    // model's window: the full window, not the cap compaction leaves under it.
    h.until("the roll-over notice", |h| {
        h.col(&format!(
            "SELECT count(*) FROM messages WHERE chat_id = '{chat}' AND role = 'context' \
             AND json_extract(details, '$.roll.tokens') IS NOT NULL"
        )) == ["1"]
    })
    .await;
    assert_eq!(
        h.col(&format!(
            "SELECT text || ' | ' || json_extract(details, '$.contextKind') || ' ' || \
             json_extract(details, '$.roll.tokens') || ' ' || \
             json_extract(details, '$.roll.at') || ' ' || \
             json_extract(details, '$.roll.window') \
             FROM messages WHERE chat_id = '{chat}' AND role = 'context'"
        )),
        [
            "Helm is rolling this chat over to prevent long running sessions. | rollover 462 100 1000000"
        ],
        "the notice carries the context reached, the size it rolls over at and the model's window"
    );
    // It stands above the hand-off request it explains.
    assert_eq!(
        h.col(&format!(
            "SELECT role FROM messages WHERE chat_id = '{chat}' \
             AND (role = 'context' OR json_extract(details, '$.kind') = 'roll-over') \
             ORDER BY timestamp, sequence, id"
        )),
        ["context", "user"]
    );

    // A turn that runs on well past the setting without ending is asked in its middle.
    let mut h = harness();
    attach_ops_host(&h);
    h.db.write(|tx| helm_core::prefs::set_raw(tx, "rolloverTokens", &json!(100)))
        .unwrap();
    let chat = h.create().await;
    let (sid, _) = h.send(&chat, "build the thing", "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    echo(&w, &sid).await;
    // Past the line, but with no work behind it yet; then far past both.
    reply(&h, &w, "msg_1", "Built part one.").await;
    let said = |mid: &str, text: &str, tokens: u64| json!({"type": "message_end", "message": {"id": mid, "role": "assistant", "content": [{"type": "text", "text": text}], "usage": {"input_tokens": tokens}, "status": "complete"}});
    w.emit(said("msg_2", "On to part two.", 100_000)).await;
    let p = w.expect("prompt").await;
    assert_eq!(p["streamingBehavior"], "steer");
    assert!(p["text"].as_str().unwrap().contains("rolled over"));
    ack(&w, &p).await;
    let asked = p["submissionId"].as_str().unwrap();
    w.emit(json!({"type": "submission_delivered", "submissionId": asked}))
        .await;
    echo(&w, asked).await;
    // It works on and ends the turn without a hand-off: its last words are not taken for one.
    w.emit(said("msg_3", "Built part two.", 110_000)).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    let p = w.expect("prompt").await;
    assert!(p["text"].as_str().unwrap().contains("did not arrive"));
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(said(
        "msg_4",
        "Goal: finish it. Left to do: part three.",
        110_000,
    ))
    .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    let mut w2 = h.worker().await;
    w2.ready().await;
    let first = w2.expect("prompt").await;
    let text = first["text"].as_str().unwrap();
    assert!(
        text.contains("Left to do: part three.") && !text.contains("Built part two."),
        "{text}"
    );
}

/// The automatic trigger, one pass over every case that leaves a chat alone: the setting off,
/// context below it, no usage recorded, a side chat, an archived chat, a busy chat, a message
/// on its way, a successor that has not worked on its own — and the rows that fire. The asked-again case rides the in-flight guard in the firing row: the
/// roll over it starts is still running when its turn ends. The window rows: a local chat's line
/// is a share of its server's window (65,536 tokens here, so 29,282); a Claude chat's is the
/// setting alone.
#[tokio::test(start_paused = true)]
async fn the_auto_roll_over_trigger_checks_every_case_in_one_pass() {
    let h = harness();
    attach_ops_host(&h);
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
    let asked = |chat: &str| {
        h.col(&format!(
            "SELECT COUNT(*) FROM submissions WHERE chat_id = '{chat}' \
             AND text LIKE 'This chat is being rolled over%'"
        )) == ["1"]
    };
    for (label, pref, tokens, extra, expect) in [
        ("off", 0, 9_999, "", false),
        ("below", 100, 99, "", false),
        ("no usage", 100, 0, "", false),
        (
            "side chat",
            100,
            999,
            "UPDATE chats SET side_source_id = 'src' WHERE id = '{c}';",
            false,
        ),
        (
            "archived",
            100,
            999,
            "UPDATE chats SET archived = 1 WHERE id = '{c}';",
            false,
        ),
        (
            "busy",
            100,
            999,
            "UPDATE chats SET status = 'running' WHERE id = '{c}';",
            false,
        ),
        (
            "a message queued",
            100,
            999,
            "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('q-{c}', '{c}', 'next', 'saved', 1);",
            false,
        ),
        (
            "a successor that has not worked yet",
            100,
            999,
            "INSERT INTO chat_succession(chat_id, predecessor_id) VALUES ('{c}', 'older');",
            false,
        ),
        (
            "a message being handed over",
            100,
            999,
            "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('d-{c}', '{c}', 'next', 'dispatching', 1);",
            false,
        ),
        (
            "a successor with one complete turn of its own",
            100,
            999,
            "INSERT INTO chat_succession(chat_id, predecessor_id) VALUES ('{c}', 'older');
             INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('w1-{c}', '{c}', 'hand-off', 'complete', 1);",
            false,
        ),
        ("over the line", 100, 999, "", true),
        ("exactly at the line", 100, 100, "", true),
        (
            "a local chat past a share of its window",
            300_000,
            30_000,
            "UPDATE chats SET provider = 'ollama', model = 'qwen3:8b' WHERE id = '{c}';",
            true,
        ),
        (
            "a local chat under a share of its window",
            300_000,
            29_000,
            "UPDATE chats SET provider = 'ollama', model = 'qwen3:8b' WHERE id = '{c}';",
            false,
        ),
        (
            "a Claude chat under the setting, past its guessed window",
            300_000,
            230_000,
            "",
            false,
        ),
        ("a Claude chat past the setting", 300_000, 310_000, "", true),
        (
            "a successor that has worked",
            100,
            999,
            "INSERT INTO chat_succession(chat_id, predecessor_id) VALUES ('{c}', 'older');
             INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('w1-{c}', '{c}', 'hand-off', 'complete', 1), ('w2-{c}', '{c}', 'next', 'complete', 2);",
            true,
        ),
    ] {
        let chat = h.create().await;
        if tokens > 0 {
            h.db
                .write(|tx| {
                    tx.execute(
                        "INSERT INTO messages(chat_id, source_key, role, text, timestamp, details)
                         VALUES (?1, 'x1', 'assistant', 'done', ?2, ?3)",
                        rusqlite::params![
                            &chat,
                            helm_core::now_ms(),
                            format!(
                                r#"{{"usage": {{"inputTokens": {tokens}, "cacheReadTokens": 0, "cacheWriteTokens": 0}}}}"#
                            )
                        ],
                    )
                })
                .unwrap();
        }
        if !extra.is_empty() {
            h.db.write(|tx| tx.execute_batch(&extra.replace("{c}", &chat)))
                .unwrap();
        }
        h.db.write(|tx| helm_core::prefs::set_raw(tx, "rolloverTokens", &json!(pref)))
            .unwrap();
        crate::rollover::on_turn_end(&h.rt.sh, &chat);
        assert_eq!(asked(&chat), expect, "{label}");
    }
    // The chat the trigger fired for is not asked a second time at the hand-off turn's end:
    // its roll over is still in flight.
    let last = h
        .col("SELECT id FROM chats WHERE archived = 0 ORDER BY rowid DESC LIMIT 1")
        .remove(0);
    crate::rollover::on_turn_end(&h.rt.sh, &last);
    assert_eq!(
        h.col(&format!(
            "SELECT COUNT(*) FROM submissions WHERE chat_id = '{last}' \
             AND text LIKE 'This chat is being rolled over%'"
        )),
        ["1"],
        "still exactly one ask"
    );
}

/// The finished-chat sweep through its tick pass: it archives the chat that sent a completed
/// report once it has been quiet past the grace, writes a line in the chat, leaves the chat
/// that received the report alone, does nothing while the setting is off, and does not archive a
/// chat the person restored again for the same report.
#[tokio::test(start_paused = true)]
async fn the_sweep_archives_a_finished_chat_once_and_not_the_one_that_got_its_report() {
    let h = harness();
    attach_ops_host(&h);
    // Off while the chats are set up, so the maintenance tick cannot act on a half-made scene.
    h.db.write(|tx| helm_core::prefs::set_generic(tx, "archiveFinishedChats", &json!(false)))
        .unwrap();
    let boss = h.create().await;
    let kid = h.create().await;
    let sent = helm_core::now_ms() - 3 * crate::finished::IDLE_GRACE_MS;
    let quiet = |h: &H| {
        h.db.write(|tx| {
            tx.execute_batch(&format!(
                "UPDATE chats SET updated_at = {} WHERE id IN ('{boss}', '{kid}');
                 UPDATE chat_activity SET last_activity_at = 0;",
                sent - 1_000
            ))
        })
        .unwrap();
    };
    quiet(&h);
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('report', ?1, ?2, 'complete', ?3)",
            rusqlite::params![
                &boss,
                format!("[Message from another chat: \"Kid\" ({kid})]
All done."),
                sent
            ],
        )?;
        tx.execute(
            "INSERT INTO submission_meta(submission_id, origin, kind) VALUES ('report', 'other_chat', 'completed')",
            [],
        )
    })
    .unwrap();
    let archived =
        |h: &H, c: &str| h.col(&format!("SELECT archived FROM chats WHERE id = '{c}'")) == ["1"];
    crate::finished::pass(&h.rt.sh);
    assert!(!archived(&h, &kid), "switched off");
    h.db.write(|tx| helm_core::prefs::set_generic(tx, "archiveFinishedChats", &json!(true)))
        .unwrap();
    // The first run only notes the time: a hand-over from before it is not archived.
    crate::finished::pass(&h.rt.sh);
    assert!(!archived(&h, &kid), "the first run archives nothing");
    assert_eq!(
        h.col("SELECT COUNT(*) FROM chat_finished_sweep_start"),
        ["1"],
        "the first run is noted"
    );
    h.db.write(|tx| {
        tx.execute(
            "UPDATE chat_finished_sweep_start SET first_ran_at = ?1",
            [sent - 3_600_000],
        )
    })
    .unwrap();
    crate::finished::pass(&h.rt.sh);
    assert!(archived(&h, &kid), "the sender of the report is archived");
    assert!(!archived(&h, &boss), "the chat that got the report is not");
    h.until("the note is in the chat", |h| {
        h.col(&format!(
            "SELECT COUNT(*) FROM messages WHERE chat_id = '{kid}' AND role = 'context'"
        )) != ["0"]
    })
    .await;
    // Restored, quiet again, the same report: left alone.
    h.db.write(|tx| crate::archive::restore_in_tx(tx, &kid, 1))
        .unwrap()
        .unwrap();
    quiet(&h);
    crate::finished::pass(&h.rt.sh);
    assert!(
        !archived(&h, &kid),
        "a restored chat stays restored for the same report"
    );
}

/// A model change whose conversation plainly will not fit the target's window is refused with a
/// roll over offered instead of a turn that would be cut off; taking the offer rolls the chat over
/// into a successor that runs on that model, carrying the hand-off.
#[tokio::test(start_paused = true)]
async fn a_model_change_too_large_for_the_target_offers_a_roll_over() {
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
    let chat = h.create().await;
    h.call("chat_set_model", json!({"chatId": &chat, "model": "opus"}))
        .await
        .unwrap();
    // The session's running totals after the turn add every turn's reading together; what
    // counts is the newest turn's own request, set below.
    let big = json!({"inputTokens": 100, "outputTokens": 900, "cacheReadTokens": 150_000,
                     "cacheWriteTokens": 2_000, "costUsd": 0.5});
    let mut w = settled_turn(
        &mut h,
        &chat,
        "a long job",
        "m-1",
        "deep into it",
        big.clone(),
        "native-1",
    )
    .await;
    // The turn's share above is huge, but the context is the newest reply's own request (462).
    let held = |h: &H| {
        h.db.snapshot::<_, rusqlite::Error>(|t| {
            Ok(crate::turn_usage::context_reported_at(t, &chat).map(|(n, _)| n))
        })
        .unwrap()
    };
    assert_eq!(held(&h), Some(462));
    // The newest reply's own request: far more than the small local window.
    h.db.write(|tx| {
        tx.execute(
            "UPDATE messages SET details = json_set(details, '$.usage.cacheReadTokens', 150000)
             WHERE chat_id = ?1 AND role = 'assistant'",
            [&chat],
        )
    })
    .unwrap();
    assert_eq!(held(&h), Some(150_062));
    let e = h
        .call(
            "chat_set_model",
            json!({"chatId": &chat, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, "too_large");
    assert!(
        e.message.contains("65536") && e.message.contains("Roll this chat over instead"),
        "{}",
        e.message
    );
    // A local target is held to the most it can hold (its ceiling: a figure the user set, or its
    // training maximum when that is larger than its window), not to the window its server last
    // ran with: the refusal names the ceiling.
    local.limits.lock().unwrap().ceiling = Some(120_000);
    let e = h
        .call(
            "chat_set_model",
            json!({"chatId": &chat, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap_err();
    assert!(
        e.code == "too_large" && e.message.contains("at most 120000 tokens"),
        "{}",
        e.message
    );
    // A ceiling above the conversation lets the move through though the server's window (still
    // 65,536) is smaller: Claude Code compacts on the first turn there. So does a target nobody
    // can size. Each runs on a chat of its own, holding as much as this one.
    for (n, (ceiling, why)) in [
        (Some(200_000), "a ceiling above the conversation"),
        (None, "nothing known about the target"),
    ]
    .into_iter()
    .enumerate()
    {
        local.limits.lock().unwrap().ceiling = ceiling;
        let other = h.create().await;
        h.call("chat_set_model", json!({"chatId": &other, "model": "opus"}))
            .await
            .unwrap();
        let mut ow = settled_turn(
            &mut h,
            &other,
            "a long job",
            &format!("m-other-{n}"),
            "deep into it",
            big.clone(),
            &format!("native-other-{n}"),
        )
        .await;
        h.db.write(|tx| {
            tx.execute(
                "UPDATE messages SET details = json_set(details, '$.usage.cacheReadTokens', 150000)
                 WHERE chat_id = ?1 AND role = 'assistant'",
                [&other],
            )
        })
        .unwrap();
        h.call(
            "chat_set_model",
            json!({"chatId": &other, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap_or_else(|e| panic!("{why}: {}", e.message));
        ow.expect("shutdown").await;
        ow.exit().await;
    }
    local.limits.lock().unwrap().ceiling = Some(65_536);
    // A move to a model the conversation still fits goes through: the guard only speaks where
    // the numbers say it must.
    h.call(
        "chat_set_model",
        json!({"chatId": &chat, "model": "opus[1m]"}),
    )
    .await
    .unwrap();

    // Take the offer. A move between two Claude models is told to the running worker live; it
    // then goes away here, so the hand-off the roll over asks for runs on the worker the next
    // send starts.
    let sm = w.expect("set_model").await;
    w.respond(&sm, json!({})).await;
    w.exit().await;
    h.until("the worker is gone", |h| {
        !h.rt.sh.actors.lock().unwrap()[&chat]
            .live
            .lock()
            .unwrap()
            .has_worker
    })
    .await;
    let started = h
        .call(
            "chat_roll_over",
            json!({"chatId": &chat, "model": "local/ollama/qwen3:8b"}),
        )
        .await
        .unwrap();
    assert_eq!(started["started"], true);
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert!(p["text"].as_str().unwrap().contains("rolled over"));
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    let handoff = "Goal: finish it. Left to do: part two.";
    w.emit(json!({"type": "message_start", "message": {"id": "m-2", "role": "assistant", "content": []}}))
        .await;
    w.emit(json!({"type": "message_end", "message": {"id": "m-2", "role": "assistant", "content": [{"type": "text", "text": handoff}], "status": "complete"}}))
        .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-2"}))
        .await;
    w.exit().await;

    let mut w2 = h.worker().await;
    assert!(
        w2.req.local.is_some(),
        "the successor runs against the local server"
    );
    w2.ready().await;
    let first = w2.expect("prompt").await;
    let text = first["text"].as_str().unwrap();
    assert!(
        text.contains(&chat) && text.contains(handoff),
        "the successor opens with the hand-off: {text}"
    );
    h.until("old chat archived", |h| {
        h.col(&format!("SELECT archived FROM chats WHERE id = '{chat}'")) == ["1"]
    })
    .await;
    h.until("new chat opened", |h| {
        !h.events("shell_open_chat").is_empty()
    })
    .await;
    let opened = h.events("shell_open_chat").remove(0);
    let new = opened["chatId"].as_str().unwrap().to_owned();
    assert_eq!(
        opened["ifViewing"].as_str(),
        Some(chat.as_str()),
        "the window follows only while the old chat is still on screen"
    );
    assert!(
        opened["title"].as_str().is_some_and(|t| !t.is_empty()),
        "the notice names the successor: {opened:?}"
    );
    assert_eq!(
        h.col(&format!(
            "SELECT provider || '|' || model FROM chats WHERE id = '{new}'"
        )),
        ["ollama|qwen3:8b"],
        "the successor runs on the model the old chat wanted"
    );
}
