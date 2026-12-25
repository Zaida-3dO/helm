//! The queue: starts that wait for a place, the plan allowance or the model server.

use super::*;

/// Beyond the active-chat cap a send is not refused: it is taken and waits at the chat's
/// start — visibly, with a record in the queue — and opens when a place frees.
#[tokio::test(start_paused = true)]
async fn sends_beyond_the_active_cap_wait_in_the_queue_and_open_when_one_frees() {
    let mut l = limits();
    l.max_active = 1;
    let mut h = harness_with(l);
    let (busy, _, w) = running_turn(&mut h).await;
    let other = h.create().await;
    let (sid, _) = h.send(&other, "wait for me", "default").await;
    h.until(
        "the second start waits at its start, with its reason recorded",
        |h| {
            h.status(&other) == "starting"
                && h.state(&sid) == "saved"
                && h.col(&format!(
                "SELECT COALESCE(queue_reason, 'x') FROM chat_activity WHERE chat_id = '{other}'"
            )) == ["at_limit"]
                && h.col(&format!(
                    "SELECT reason FROM chat_dispatch_holds WHERE chat_id = '{other}'"
                )) == ["at_limit"]
        },
    )
    .await;
    // A second waiting chat must not count against the first: chats held at their start are
    // waiting, not working, so the freed place still goes to the oldest.
    let third = h.create().await;
    let (sid3, _) = h.send(&third, "me too", "default").await;
    h.until("the third start waits as well", |h| {
        h.status(&third) == "starting" && h.state(&sid3) == "saved"
    })
    .await;
    // The freed place takes it: no new send, the same submission opens the turn.
    w.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-q1"}))
        .await;
    let mut w2 = h.worker().await;
    w2.ready().await;
    let p = w2.expect("prompt").await;
    assert_eq!(p["submissionId"], sid.as_str());
    h.until("the hold is gone once it opens", |h| {
        h.col(&format!(
            "SELECT count(*) FROM chat_dispatch_holds WHERE chat_id = '{other}'"
        )) == ["0"]
            && h.col(&format!(
                "SELECT COALESCE(queue_reason, 'x') FROM chat_activity WHERE chat_id = '{other}'"
            )) == ["x"]
    })
    .await;
    // The chat that waited is working now and counts against the cap: the third stays waiting
    // behind it instead of opening beside it.
    h.until("the third is held at the limit again", |h| {
        h.col(&format!(
            "SELECT reason FROM chat_dispatch_holds WHERE chat_id = '{third}'"
        )) == ["at_limit"]
    })
    .await;
    assert_eq!(h.status(&third), "starting");
    let _ = busy;
}

/// While the plan allowance reads used up, a new start waits at its start with that reason
/// recorded, and the window's own reset releases it — no new send. An interactive send instead
/// gets an answer in words and is never left waiting.
#[tokio::test(start_paused = true)]
async fn a_used_up_plan_allowance_holds_a_start_and_the_reset_releases_it() {
    use crate::submit::{host_send, HostSend};
    // The state mirror is written on the maintenance tick, and the queued hold must be seen
    // before the window's four-second reset lifts it: run the tick fast.
    let mut h = harness_with(Limits {
        tick: Duration::from_millis(50),
        ..limits()
    });
    // A window that resets in four seconds: the wait is real but short.
    let seed_at = seed_window(&h, 99.0, 4_000);
    let chat = h.create().await;
    let (sid, _) = h.send(&chat, "hold me", "default").await;
    h.until("the start waits with the allowance as its reason", |h| {
        h.status(&chat) == "starting"
            && h.state(&sid) == "saved"
            && h.col(&format!(
                "SELECT reason FROM chat_dispatch_holds WHERE chat_id = '{chat}'"
            )) == ["claude_capacity"]
    })
    .await;
    // The queued state the UI reads carries the hold's words with it: why, how full, and when
    // the gating window reopens.
    h.until(
        "the queued state names the hold and its opening time",
        |h| {
            let s = serde_json::from_str::<Value>(
                &h.col(&format!(
                    "SELECT COALESCE(state, 'null') FROM chat_activity WHERE chat_id = '{chat}'"
                ))[0],
            )
            .unwrap();
            s["kind"] == "queued"
                && s["reason"] == "claude_capacity"
                && s["why"] == "full"
                && s["pct"] == 99.0
                && s["until"] == json!(seed_at + 4_000)
        },
    )
    .await;
    h.until("the reset clears the hold", |h| {
        h.col(&format!(
            "SELECT count(*) FROM chat_dispatch_holds WHERE chat_id = '{chat}'"
        )) == ["0"]
    })
    .await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(
        p["submissionId"],
        sid.as_str(),
        "the same send opens the turn once the window reopens"
    );
    // A window that will not reopen for an hour: an interactive send is answered, not held.
    seed_window(&h, 99.0, 3_600_000);
    let remote = h.create().await;
    host_send(
        &h.rt,
        HostSend {
            chat_id: &remote,
            submission_id: "tg-1",
            text: "get the shopping list",
            origin: crate::types::SubmissionOrigin::Telegram,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    h.until("the interactive send is answered, not left waiting", |h| {
        h.state("tg-1") == "rejected" && h.status(&remote) == "idle"
    })
    .await;
    assert_eq!(
        h.col(&format!(
            "SELECT count(*) FROM chat_dispatch_holds WHERE chat_id = '{remote}'"
        )),
        ["0"],
        "an interactive start is never parked"
    );
}

/// Start anyway forces exactly one held send through a full Claude window: the same saved send
/// opens its turn while the windows still read full, the next send after it waits again, and a
/// chat that does not wait on the windows is refused in words.
#[tokio::test(start_paused = true)]
async fn start_anyway_opens_one_held_send_and_the_next_start_waits_again() {
    let mut h = harness();
    // A window that will not reopen for an hour: nothing releases on its own in this test.
    let now = seed_window(&h, 99.0, 3_600_000);
    let chat = h.create().await;
    // A chat that waits on nothing cannot be forced through it.
    let idle = h.create().await;
    let refused = h
        .call(
            "queue_action",
            json!({"chatId": idle, "action": "start_anyway"}),
        )
        .await
        .unwrap_err();
    assert!(
        refused.message.contains("not waiting"),
        "refusal names the reason: {}",
        refused.message
    );
    // A hand park is the user's to end, not to force through.
    crate::queue::manual_hold(&h.db, &idle, "normal", now);
    let refused = h
        .call(
            "queue_action",
            json!({"chatId": idle, "action": "start_anyway"}),
        )
        .await
        .unwrap_err();
    assert!(
        refused.message.contains("hand-held"),
        "refusal names the reason: {}",
        refused.message
    );
    crate::queue::clear_hold(&h.db, &idle);

    let (sid, _) = h.send(&chat, "force me", "default").await;
    h.until("the send waits on the windows", |h| {
        h.status(&chat) == "starting"
            && h.state(&sid) == "saved"
            && h.col(&format!(
                "SELECT reason FROM chat_dispatch_holds WHERE chat_id = '{chat}'"
            )) == ["claude_capacity"]
    })
    .await;
    // Start anyway: the held send goes through the gate at once, windows and all.
    h.call(
        "queue_action",
        json!({"chatId": chat, "action": "start_anyway"}),
    )
    .await
    .unwrap();
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(
        p["submissionId"],
        sid.as_str(),
        "the same send opens the turn"
    );
    h.until("the hold and its reason go once it opens", |h| {
        h.col(&format!(
            "SELECT count(*) FROM chat_dispatch_holds WHERE chat_id = '{chat}'"
        )) == ["0"]
            && h.col(&format!(
                "SELECT COALESCE(queue_reason, 'x') FROM chat_activity WHERE chat_id = '{chat}'"
            )) == ["x"]
    })
    .await;
    // The one-shot is spent: with the windows still full, the next start waits like anyone's.
    w.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-force"}))
        .await;
    h.until("the forced turn ends", |h| h.status(&chat) == "idle")
        .await;
    let (sid2, _) = h.send(&chat, "again", "default").await;
    h.until("the next start waits again", |h| {
        h.status(&chat) == "starting"
            && h.state(&sid2) == "saved"
            && h.col(&format!(
                "SELECT reason FROM chat_dispatch_holds WHERE chat_id = '{chat}'"
            )) == ["claude_capacity"]
    })
    .await;
}

/// Work a person started stops at its share of the week, and their yes lets it go on; work that
/// started by itself waits until the time gone by has caught up with what is used.
#[tokio::test(start_paused = true)]
async fn work_waits_at_its_share_of_the_week_and_a_yes_opens_it() {
    const HOUR: i64 = 3_600_000;
    let mut h = harness();
    let state = |h: &H, chat: &str| {
        serde_json::from_str::<Value>(
            &h.col(&format!(
                "SELECT COALESCE((SELECT state FROM chat_activity WHERE chat_id = '{chat}'), 'null')"
            ))[0],
        )
        .unwrap()
    };
    let (theirs, own) = (h.create().await, h.create().await);
    h.db.write(|tx| crate::starter::mark_person(tx, &theirs))
        .unwrap();
    // The week began four days ago: 91% is over a person's share, and far ahead of the clock.
    seed_plan(
        &h,
        json!({ "weekly": { "pct": 91.0, "resetsAt": helm_core::now_ms() + 72 * HOUR } }),
    );
    for (chat, sid) in [(&theirs, "work-1"), (&own, "own-1")] {
        crate::submit::host_send(
            &h.rt,
            crate::submit::HostSend {
                chat_id: chat,
                submission_id: sid,
                text: "the next step",
                origin: crate::types::SubmissionOrigin::App,
                page: None,
                kind: None,
                wait: None,
            },
        )
        .unwrap();
    }
    h.until("both wait, and the person's work says why", |h| {
        state(h, &theirs)["why"] == "weekShare" && state(h, &own)["kind"] == "queued"
    })
    .await;
    let refused = h
        .call(
            "queue_action",
            json!({"chatId": theirs, "action": "more_week", "weekPct": 20}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, "bad_args");
    h.call(
        "queue_action",
        json!({"chatId": theirs, "action": "more_week"}),
    )
    .await
    .unwrap();
    let mut w = h.worker().await;
    w.ready().await;
    assert_eq!(w.expect("prompt").await["submissionId"], "work-1");
    assert_eq!(
        state(&h, &own)["kind"],
        "queued",
        "the yes was for the other work"
    );

    // Three days in, 45% is still ahead of the clock; at 40% the same work goes.
    seed_plan(
        &h,
        json!({ "weekly": { "pct": 45.0, "resetsAt": helm_core::now_ms() + 96 * HOUR } }),
    );
    h.until("it waits for the clock", |h| {
        state(h, &own)["why"] == "pace"
    })
    .await;
    seed_plan(
        &h,
        json!({ "weekly": { "pct": 40.0, "resetsAt": helm_core::now_ms() + 96 * HOUR } }),
    );
    let mut w = h.worker().await;
    w.ready().await;
    assert_eq!(w.expect("prompt").await["submissionId"], "own-1");
}

/// A held start is not lost when Claude Code runs a turn of its own meanwhile and that turn ends
/// at the session limit (a background command finished and the CLI carried on by itself). The
/// chat goes back to showing the wait, and the same send opens the turn once the window opens.
/// Without it the send sat parked inside the chat with no hold shown, the tick never visited the
/// chat again (it was no longer busy) and every later send queued behind it for good.
#[tokio::test(start_paused = true)]
async fn a_held_start_survives_a_turn_the_cli_ran_by_itself_ending_at_the_limit() {
    // The default tick (5 s) is left alone: a tick that lands as the failed turn ends would
    // reopen the wait by luck and hide the very gap this test is for.
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("the first turn is over", |h| h.status(&chat) == "idle")
        .await;
    // A window that stays used up for the whole test, however loaded the machine is.
    seed_window(&h, 99.0, 3_600_000);
    let (sid, _) = h
        .send(&chat, "while the allowance is used up", "default")
        .await;
    let held = |h: &H| {
        h.status(&chat) == "starting"
            && h.state(&sid) == "saved"
            && h.col(&format!(
                "SELECT reason FROM chat_dispatch_holds WHERE chat_id = '{chat}'"
            )) == ["claude_capacity"]
    };
    h.until("the send is held on the allowance", held).await;
    // Claude Code's own turn, ended by the limit error.
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({
        "type": "agent_settled",
        "outcome": "error",
        "error": "You've hit your session limit · resets 8:40pm (Europe/London)"
    }))
    .await;
    h.until("the failed turn was recorded", |h| {
        h.col(&format!(
            "SELECT count(*) FROM runs WHERE chat_id = '{chat}' AND status = 'error'"
        )) == ["1"]
    })
    .await;
    // The run is written first and the chat settles right after it.
    h.until("the held send still waits, shown as waiting", held)
        .await;
    // The allowance comes back and the same send goes through (the next tick reopens it).
    seed_window(&h, 10.0, 3_600_000);
    let p = w.expect_within("prompt", Duration::from_secs(15)).await;
    assert_eq!(
        p["submissionId"],
        sid.as_str(),
        "the held send opens the turn"
    );
}

/// The way out for a message that is saved but that nothing is handing to Claude: Send again
/// (`resend`) hands it over at once, and the tick does the same by itself for one that has sat
/// for two ticks on a chat doing nothing. A chat that is working is left alone.
#[tokio::test(start_paused = true)]
async fn a_saved_send_nothing_is_moving_goes_over_by_resend_or_by_the_tick() {
    use crate::submit::{insert_submission, NewSubmission};
    use crate::types::{SubmissionMode, SubmissionOrigin, SubmissionState};
    // (tick, age of the saved send in ms, whether the user asks for Send again)
    for (tick, age, by_hand) in [
        (Duration::from_secs(60), 0_i64, true),
        (Duration::from_millis(50), 60_000, false),
    ] {
        let mut h = harness_with(Limits { tick, ..limits() });
        let (chat, _, mut w) = running_turn(&mut h).await;
        if by_hand {
            // Send again on a chat that is working has nothing to hand over and starts nothing.
            h.call("queue_action", json!({"chatId": chat, "action": "resend"}))
                .await
                .unwrap();
            assert!(
                w.no_command_for(Duration::from_millis(300)).await.is_none(),
                "a working chat is left alone"
            );
        }
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        h.until("idle", |h| h.status(&chat) == "idle").await;
        // A send that was saved and never handed over (the bug this guards against).
        let lost = "lost-send";
        let created = helm_core::now_ms() - age;
        h.db.write(|tx| {
            insert_submission(
                tx,
                &NewSubmission {
                    id: lost,
                    chat_id: &chat,
                    text: "never delivered",
                    mode: SubmissionMode::Prompt,
                    state: SubmissionState::Saved,
                    origin: SubmissionOrigin::Typed,
                    priority: None,
                    kind: None,
                    now: created,
                },
            )
        })
        .unwrap();
        if by_hand {
            assert!(
                w.no_command_for(Duration::from_millis(300)).await.is_none(),
                "nothing hands it over by itself yet"
            );
            h.call("queue_action", json!({"chatId": chat, "action": "resend"}))
                .await
                .unwrap();
        }
        let p = w.expect_within("prompt", Duration::from_secs(10)).await;
        assert_eq!(p["submissionId"], lost, "the lost send is handed over");
    }

    // A local chat's saved send while a picture is being made is kept back on purpose: neither
    // the tick nor Send again hands it over (that would load the text model mid-picture). Once
    // the picture is done, the tick hands it over.
    let mut h = harness_with(Limits {
        tick: Duration::from_millis(50),
        ..limits()
    });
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
    let made = h
        .call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap();
    let chat = made["id"].as_str().unwrap().to_owned();
    h.send(&chat, "first", "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    *local.picture.lock().unwrap() = true;
    let kept = "kept-send";
    h.db.write(|tx| {
        insert_submission(
            tx,
            &NewSubmission {
                id: kept,
                chat_id: &chat,
                text: "from the phone",
                mode: SubmissionMode::Prompt,
                state: SubmissionState::Saved,
                origin: SubmissionOrigin::Telegram,
                priority: None,
                kind: None,
                now: helm_core::now_ms() - 60_000,
            },
        )
    })
    .unwrap();
    let e = h
        .call("queue_action", json!({"chatId": chat, "action": "resend"}))
        .await
        .unwrap_err();
    assert!(e.message.contains("picture"), "{}", e.message);
    assert!(
        w.no_command_for(Duration::from_millis(500)).await.is_none(),
        "neither Send again nor the tick hands it over mid-picture"
    );
    assert_eq!(h.state(kept), "saved");
    *local.picture.lock().unwrap() = false;
    let p = w.expect_within("prompt", Duration::from_secs(10)).await;
    assert_eq!(p["submissionId"], kept, "the picture is done: it goes over");
}

/// The queue line, moved by hand: to the front, parked until released, and sent back. Against a
/// local server's cap of one, where every opening is a real turn.
#[tokio::test(start_paused = true)]
async fn the_queue_line_can_be_reordered_parked_and_sent_back() {
    let mut h = harness_with(Limits {
        tick: Duration::from_millis(50),
        ..limits()
    });
    h.db.write(|tx| helm_core::prefs::set_generic(tx, "localChatCap", &json!(1)))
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
    let asked = |id: &str| -> bool { local.turns.lock().unwrap().iter().any(|t| t.chat_id == id) };
    let new_id = |r: Value| r["id"].as_str().unwrap().to_owned();
    let a = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    h.send(&a, "job a", "default").await;
    let mut wa = h.worker().await;
    wa.ready().await;
    let pa = wa.expect("prompt").await;
    ack(&wa, &pa).await;
    wa.emit(json!({"type": "agent_start"})).await;
    let b = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    let (sidb, _) = h.send(&b, "job b", "default").await;
    let c = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    let (sidc, _) = h.send(&c, "job c", "default").await;
    h.until("both waits are recorded", |h| {
        h.status(&b) == "starting"
            && h.state(&sidb) == "saved"
            && h.status(&c) == "starting"
            && h.state(&sidc) == "saved"
            && h.col("SELECT count(*) FROM chat_dispatch_holds") == ["2"]
    })
    .await;
    // C goes to the front of the line.
    crate::queue::action(&h.rt, &c, "top", None).unwrap();
    assert_eq!(
        h.col(&format!(
            "SELECT top FROM chat_dispatch_holds WHERE chat_id = '{c}'"
        )),
        ["1"]
    );
    // The freed place takes C, not the older B.
    wa.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-q-a"}))
        .await;
    h.until("the front of the line goes first", |_h| asked(&c))
        .await;
    assert!(
        !asked(&b),
        "the older send waits its turn behind the one at the front"
    );
    let mut wc = h.worker().await;
    wc.ready().await;
    let pc = wc.expect("prompt").await;
    assert_eq!(pc["submissionId"], sidc.as_str());
    ack(&wc, &pc).await;
    wc.emit(json!({"type": "agent_start"})).await;
    // Park B by hand: a freed place does not take it until it is released.
    crate::queue::action(&h.rt, &b, "hold", None).unwrap();
    wc.emit(json!({"type": "agent_settled", "outcome": "complete", "sessionId": "native-q-c"}))
        .await;
    h.until("C's turn ends", |h| h.status(&c) == "idle").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!asked(&b), "a hand-held chat waits past a free place");
    assert_eq!(
        h.col(&format!(
            "SELECT reason FROM chat_dispatch_holds WHERE chat_id = '{b}'"
        )),
        ["manual"]
    );
    crate::queue::action(&h.rt, &b, "release", None).unwrap();
    h.until("the released chat takes the free place", |_h| asked(&b))
        .await;
    let mut wb = h.worker().await;
    wb.ready().await;
    let pb = wb.expect("prompt").await;
    assert_eq!(pb["submissionId"], sidb.as_str());
    ack(&wb, &pb).await;
    wb.emit(json!({"type": "agent_start"})).await;
    // A running chat parked by hand has no wait to cancel: the cancel is refused and its turn
    // goes on; releasing the park is the way out.
    crate::queue::action(&h.rt, &b, "hold", None).unwrap();
    assert!(crate::queue::action(&h.rt, &b, "cancel", None).is_err());
    assert_ne!(
        h.status(&b),
        "idle",
        "a live turn is not ended by the queue"
    );
    assert_eq!(
        h.col(&format!(
            "SELECT count(*) FROM chat_dispatch_holds WHERE chat_id = '{b}'"
        )),
        ["1"]
    );
    crate::queue::action(&h.rt, &b, "release", None).unwrap();
    // Cancel: a waiting send goes back to its sender.
    let d = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    let (sidd, _) = h.send(&d, "job d", "default").await;
    h.until("D waits in the line", |h| {
        h.status(&d) == "starting"
            && h.state(&sidd) == "saved"
            && h.col(&format!(
                "SELECT count(*) FROM chat_dispatch_holds WHERE chat_id = '{d}'"
            )) == ["1"]
    })
    .await;
    crate::queue::action(&h.rt, &d, "cancel", None).unwrap();
    h.until("the cancelled send is given back", |h| {
        h.state(&sidd) == "rejected"
            && h.status(&d) == "idle"
            && h.col(&format!(
                "SELECT count(*) FROM chat_dispatch_holds WHERE chat_id = '{d}'"
            )) == ["0"]
    })
    .await;
}

/// What counts as working on a local server is what the server itself answers: a chat holds at
/// its start while the server is busy for anyone — another profile, another instance, or a
/// request that never came from Helm — even when this app's own count sits under the cap. The
/// panel read shows the line and the working chats beside it, and a pause from the panel parks
/// a waiting chat by hand.
#[tokio::test(start_paused = true)]
async fn local_turns_wait_on_what_the_server_says_it_carries() {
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
        // The server's own word: it is answering something right now and holds one more behind
        // it. Two of two, whatever Helm's local count says.
        limits: Mutex::default(),
        queue: Mutex::new(Some(crate::local::QueueInfo {
            busy: true,
            queued: Some(1),
        })),
    });
    h.rt.set_local_models(local.clone());
    let cwd = h.work.to_string_lossy().into_owned();
    let asked = |id: &str| -> bool { local.turns.lock().unwrap().iter().any(|t| t.chat_id == id) };
    let new_id = |r: Value| r["id"].as_str().unwrap().to_owned();
    let a = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    h.send(&a, "job a", "default").await;
    let mut wa = h.worker().await;
    wa.ready().await;
    let pa = wa.expect("prompt").await;
    ack(&wa, &pa).await;
    wa.emit(json!({"type": "agent_start"})).await;
    // A's first gate read asked the server and the answer is in the cache by now. B would start
    // on the old per-instance count (1 of 2 used here); the server's answer is what holds it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let b = new_id(
        h.call(
            "chat_create",
            json!({"cwd": &cwd, "model": "local/strata/x"}),
        )
        .await
        .unwrap(),
    );
    let (sidb, _) = h.send(&b, "job b", "default").await;
    h.until("B waits on the server's busy word", |h| {
        h.status(&b) == "starting"
            && h.state(&sidb) == "saved"
            && h.col(&format!(
                "SELECT reason FROM chat_dispatch_holds WHERE chat_id = '{b}'"
            )) == ["local_cap"]
    })
    .await;
    assert!(
        !asked(&b),
        "the server is busy for someone else: no new turn starts"
    );
    // The panel read: B waits on Strata's line, and A stands above the line as working on it.
    let s = crate::queue::summary(&h.db, &h.rt);
    let entry = s
        .entries
        .iter()
        .find(|e| e.chat_id == b)
        .expect("B in the line");
    assert_eq!(entry.reason, "local_cap");
    assert_eq!(entry.server_id.as_deref(), Some("strata"));
    assert!(
        s.active
            .iter()
            .any(|x| x.chat_id == a && x.server_id.as_deref() == Some("strata")),
        "the working chat is listed where the panel can show and halt it"
    );
    // Pausing a waiting chat from the panel parks it by hand and says so in its transcript.
    crate::queue::action(&h.rt, &b, "pause", None).unwrap();
    assert_eq!(
        h.col(&format!(
            "SELECT reason FROM chat_dispatch_holds WHERE chat_id = '{b}'"
        )),
        ["manual"]
    );
    assert_eq!(
        h.col(&format!(
            "SELECT count(*) FROM messages WHERE chat_id = '{b}' AND role = 'context' \
             AND json_extract(details, '$.contextKind') = 'queuePause'"
        )),
        ["1"]
    );
}

/// Pause and stop from the queue panel reach any chat of this host, whoever's it is: the pause
/// arrives as a steer the chat reads at its next boundary, the stop takes the worker down with
/// the existing stop semantics, and both leave a transcript row naming who asked.
#[tokio::test(start_paused = true)]
async fn the_queue_panel_can_pause_and_stop_a_working_chat() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    crate::queue::action(&h.rt, &chat, "pause", None).unwrap();
    let p = w.expect("prompt").await;
    assert_eq!(
        p["streamingBehavior"], "steer",
        "the halt lands at a boundary"
    );
    let pause_sid = p["submissionId"].as_str().unwrap().to_owned();
    let text = p["text"].as_str().unwrap();
    assert!(text.contains("paused this chat from the queue"), "{text}");
    assert!(
        text.contains("do not start new work"),
        "it says to stop, not just wait"
    );
    ack(&w, &p).await;
    w.emit(json!({"type": "submission_delivered", "submissionId": &pause_sid}))
        .await;
    h.until("the halt is delivered", |h| {
        h.state(&pause_sid) == "delivered"
    })
    .await;
    assert_eq!(
        h.col(&format!(
            "SELECT count(*) FROM messages WHERE chat_id = '{chat}' AND role = 'context' \
             AND json_extract(details, '$.contextKind') = 'queuePause'"
        )),
        ["1"],
        "the transcript says a queue pause happened"
    );
    // Stop: the worker is taken down at once, with the existing semantics.
    crate::queue::action(&h.rt, &chat, "stop", None).unwrap();
    let abort = w.expect("abort").await;
    w.respond(
        &abort,
        json!({"state": "stopping", "cancelledSubmissionIds": []}),
    )
    .await;
    w.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
        .await;
    h.until("the chat is stopped", |h| h.status(&chat) == "stopped")
        .await;
    assert_eq!(
        h.col(&format!(
            "SELECT count(*) FROM messages WHERE chat_id = '{chat}' AND role = 'context' \
             AND json_extract(details, '$.contextKind') = 'queueStop'"
        )),
        ["1"]
    );
    assert!(
        w.no_command_for(Duration::from_millis(100)).await.is_none(),
        "the queue stop resends nothing on its own"
    );
}

/// A pause click that lands just as the turn ends must not type a fresh turn onto a quiet
/// chat: the halt finds the chat no longer working and lets the note — and its transcript
/// row — go. The halt is called directly: through the queue action an idle row takes the park
/// branch instead, which never reaches the busy check inside the halt.
#[tokio::test(start_paused = true)]
async fn a_pause_note_is_dropped_when_the_turn_ends_before_it_lands() {
    let mut h = harness();
    let (chat, _, _w) = running_turn(&mut h).await;
    // The race: the panel read the chat as working, and the turn ended before the write —
    // the host still holds a live worker, while the chats row already says idle.
    h.db.write(|tx| tx.execute("UPDATE chats SET status = 'idle' WHERE id = ?1", [&chat]))
        .unwrap();
    crate::queue::halt_working(&h.rt, &chat, "Test", helm_core::now_ms());
    assert_eq!(
        h.col(&format!(
            "SELECT count(*) FROM submissions WHERE chat_id = '{chat}' \
             AND text LIKE '%paused this chat from the queue%'"
        )),
        ["0"],
        "no note went, so no fresh turn starts on a chat that is done"
    );
    assert_eq!(
        h.col(&format!(
            "SELECT count(*) FROM messages WHERE chat_id = '{chat}' AND role = 'context' \
             AND json_extract(details, '$.contextKind') = 'queuePause'"
        )),
        ["0"],
        "and the transcript says nothing was halted"
    );
    assert_eq!(
        h.col(&format!(
            "SELECT count(*) FROM chat_dispatch_holds WHERE chat_id = '{chat}'"
        )),
        ["0"],
        "the dropped note parked nothing either"
    );
}
