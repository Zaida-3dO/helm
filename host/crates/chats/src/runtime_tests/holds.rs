//! Cards and turn ends held for the user, the away policy or a judge.

use super::*;

/// Interactions are held per chat, answered through the op, and dismissed on settle.
#[tokio::test(start_paused = true)]
async fn interactions_pass_through() {
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    w.emit(json!({"type": "extension_ui_request", "id": "ui-1", "method": "select", "attention": "approval",
                  "title": "Run ls?", "options": ["Allow once", "Deny", "Stop turn"]}))
        .await;
    h.until("interaction shown", |h| {
        h.rt.live_thread(&chat)
            .is_some_and(|t| t.interactions.len() == 1)
    })
    .await;
    let got = h.call("chat_get", json!({"chatId": chat})).await.unwrap();
    assert_eq!(got["thread"]["interactions"][0]["attention"], "approval");
    assert_eq!(got["thread"]["interactions"][0]["chatId"], chat.as_str());
    h.call(
        "interaction_answer",
        json!({"chatId": chat, "requestId": "ui-1", "value": "Allow once"}),
    )
    .await
    .unwrap();
    let ans = w.expect("extension_ui_response").await;
    assert_eq!(ans["id"], "ui-1");
    assert_eq!(ans["value"], "Allow once");
    // The answer itself goes straight to the worker and leaves no message or consent row, so the
    // chat keeps one durable mark that the person answered a card in it.
    h.until("the answer left its mark", |h| {
        h.col(&format!(
            "SELECT COUNT(*) FROM chat_card_answers WHERE chat_id = '{chat}' AND answered_at > 0"
        )) == ["1"]
    })
    .await;
    w.emit(json!({"type": "extension_ui_request", "id": "ui-2", "method": "confirm", "attention": "plan"}))
        .await;
    h.until("second", |h| {
        h.rt.live_thread(&chat)
            .is_some_and(|t| t.interactions.len() == 1)
    })
    .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("dismissed", |h| {
        h.rt.live_thread(&chat)
            .is_some_and(|t| t.interactions.is_empty())
    })
    .await;
}

/// While an AFK policy is installed it answers questions at once, leaves permission cards
/// waiting (with a transcript line), and puts its text on each new turn.
#[tokio::test(start_paused = true)]
async fn afk_policy_answers_questions_and_defers_cards() {
    use crate::seams::{AfkAction, AfkPolicy};
    use crate::types::{Interaction, InteractionAttention};
    struct Policy;
    impl AfkPolicy for Policy {
        fn turn_text(&self, _: &str) -> Option<String> {
            Some("[AFK] away".into())
        }
        fn decide(&self, _: &str, i: &Interaction, _: bool) -> AfkAction {
            match i.attention {
                Some(InteractionAttention::Question) => AfkAction::Answer {
                    fields: serde_json::from_value(json!({"value": "go with the default"}))
                        .unwrap(),
                    marker: "AFK answered a question".into(),
                },
                Some(InteractionAttention::Approval) => AfkAction::Defer {
                    marker: "AFK left this for you".into(),
                },
                _ => AfkAction::Leave,
            }
        }
    }
    let mut h = harness();
    h.rt.set_afk_policy(Arc::new(Policy));
    let (chat, _, mut w) = running_turn(&mut h).await;
    w.emit(json!({"type": "extension_ui_request", "id": "q1", "method": "select", "attention": "question",
                  "title": "Which?", "options": ["a", "b"]}))
        .await;
    let ans = w.expect("extension_ui_response").await;
    assert_eq!(
        (ans["id"].as_str(), ans["value"].as_str()),
        (Some("q1"), Some("go with the default"))
    );
    w.emit(json!({"type": "extension_ui_request", "id": "a1", "method": "select", "attention": "approval",
                  "title": "Run ls?", "options": ["Allow once", "Deny"]}))
        .await;
    h.until("card waits", |h| {
        h.rt.live_thread(&chat)
            .is_some_and(|t| t.interactions.len() == 1)
    })
    .await;
    assert_eq!(h.rt.live_thread(&chat).unwrap().interactions[0].id, "a1");
    h.until("markers", |h| {
        h.col("SELECT text FROM messages WHERE role = 'context'")
            == ["AFK answered a question", "AFK left this for you"]
    })
    .await;
    // A finished set of popup questions stays in the transcript: a sentence as the row's text,
    // the whole set in its details.
    w.emit(
        json!({"type": "question_record", "dismissed": false, "questions": [
        {"question": "Which?", "multiSelect": false, "options": [{"label": "a"}], "answer": "a"}]}),
    )
    .await;
    h.until("question row", |h| {
        h.col("SELECT text FROM messages WHERE role = 'context' AND details LIKE '%\"asked\"%'")
            == ["Answered 'Which?' with 'a'"]
    })
    .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    // The turn has ended before the next message, so that one opens a turn of its own.
    h.until("the turn ends", |h| h.status(&chat) == "idle")
        .await;
    let (_, _) = h.send(&chat, "next", "default").await;
    let p = w.expect("prompt").await;
    assert_eq!(p["context"], "[AFK] away");
    // A note that itself says AFK is on does not carry the turn text a second time.
    ack(&w, &p).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    crate::submit::host_send_afk_note(
        &h.rt,
        crate::submit::HostSend {
            chat_id: &chat,
            submission_id: &uuid::Uuid::new_v4().to_string(),
            text: "AFK just turned on.",
            origin: crate::types::SubmissionOrigin::App,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    let p = w.expect("prompt").await;
    assert!(p.get("context").is_none(), "the note says it itself");
}

/// The question gate's hold, one table beside the AFK test. A fake gate only decides whether to
/// hold a card; the test plays the gate's late verdict by hand (`gate_verdict`), the user's
/// answer during the hold, and the hold deadline (shortened). Every row ends with the card in
/// the user's hands, the gate's hands, or answered — nothing is ever dropped.
#[tokio::test(start_paused = true)]
async fn the_question_gate_holds_cards_until_it_judges_them() {
    use crate::seams::{GateOffer, GateOutcome, QuestionGate};
    use crate::types::{
        ContextKind, GateBrief, GateBriefOption, GateStatus, Interaction, InteractionAttention,
    };

    struct FakeGate {
        mode: GateOffer,
        offered: Mutex<Vec<String>>,
    }
    impl QuestionGate for FakeGate {
        fn offer(&self, _: &str, i: &Interaction) -> GateOffer {
            self.offered.lock().unwrap().push(i.id.clone());
            self.mode
        }
    }

    struct Policy;
    impl crate::seams::AfkPolicy for Policy {
        fn turn_text(&self, _: &str) -> Option<String> {
            None
        }
        fn decide(&self, _: &str, i: &Interaction, _: bool) -> crate::seams::AfkAction {
            match i.attention {
                Some(InteractionAttention::Question) => crate::seams::AfkAction::Answer {
                    fields: serde_json::from_value(json!({"value": "AFK default"})).unwrap(),
                    marker: "AFK answered a question".into(),
                },
                _ => crate::seams::AfkAction::Leave,
            }
        }
    }

    fn question(id: &str) -> Value {
        json!({"type": "extension_ui_request", "id": id, "method": "select",
               "attention": "question", "title": "Which?", "options": ["ship it", "hold"]})
    }
    fn brief() -> GateBrief {
        GateBrief {
            problem: "It asks which route to take.".into(),
            options: vec![GateBriefOption {
                label: "ship it".into(),
                means: "carry on now".into(),
                pros: "fastest".into(),
                cons: "less checking".into(),
                cost: "none".into(),
            }],
            recommendation: "ship it".into(),
            why: "the cheap choice, easy to undo".into(),
        }
    }
    fn gate_state(h: &H, chat: &str, id: &str) -> Option<(GateStatus, Interaction)> {
        h.rt.live_thread(chat)
            .and_then(|t| t.interactions.into_iter().find(|i| i.id == id))
            .and_then(|i| {
                let s = i.gate.as_ref()?.state;
                Some((s, i))
            })
    }
    async fn needs_you_has(h: &H, chat: &str) -> bool {
        let a = h.call("attention_get", json!({})).await.unwrap();
        a["needsYou"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["chatId"] == chat)
    }

    enum Then {
        /// The gate passed it: a normal card, no gate mark.
        ShownPlain,
        /// The gate decided: answered, card gone, a transcript line, and a second verdict is false.
        Decided,
        /// The gate escalated: the card stays with the brief, the recommendation pre-filled,
        /// and it counts in the inbox.
        Escalated,
        /// The gate failed it: a normal card with the quiet line.
        FailedVerdict,
        /// The user answered during the hold; the late verdict comes back false.
        UserAnswered,
        /// The hold deadline passed with no verdict: the card becomes a normal failed card.
        TimedOut,
        /// The gate passed it and AFK answers, exactly as before the gate existed.
        AfkAnswered,
        /// The gate escalated it, then AFK turned on: the sweep leaves it for the user.
        EscalatedThenAfk,
    }
    struct Case {
        then: Then,
        mode: GateOffer,
        card: Value,
        afk: bool,
        deadline_ms: Option<u64>,
    }
    let cases = [
        Case {
            then: Then::ShownPlain,
            mode: GateOffer::Pass,
            card: question("q1"),
            afk: false,
            deadline_ms: None,
        },
        Case {
            then: Then::Decided,
            mode: GateOffer::Hold,
            card: question("q1"),
            afk: false,
            deadline_ms: None,
        },
        Case {
            then: Then::Escalated,
            mode: GateOffer::Hold,
            card: question("q1"),
            afk: false,
            deadline_ms: None,
        },
        Case {
            then: Then::FailedVerdict,
            mode: GateOffer::Hold,
            card: question("q1"),
            afk: false,
            deadline_ms: None,
        },
        Case {
            then: Then::UserAnswered,
            mode: GateOffer::Hold,
            card: question("q1"),
            afk: false,
            deadline_ms: None,
        },
        Case {
            then: Then::TimedOut,
            mode: GateOffer::Hold,
            card: question("q1"),
            afk: false,
            deadline_ms: Some(150),
        },
        Case {
            then: Then::ShownPlain,
            mode: GateOffer::Hold,
            // The safety line: an approval card is never offered, whatever the gate would say.
            card: json!({"type": "extension_ui_request", "id": "a1", "method": "select",
                         "attention": "approval", "title": "Run ls?", "options": ["Allow once", "Deny"]}),
            afk: false,
            deadline_ms: None,
        },
        Case {
            then: Then::ShownPlain,
            mode: GateOffer::Hold,
            // Nor a secret input.
            card: json!({"type": "extension_ui_request", "id": "s1", "method": "input",
                         "attention": "question", "title": "Token?", "secret": true}),
            afk: false,
            deadline_ms: None,
        },
        Case {
            then: Then::AfkAnswered,
            mode: GateOffer::Pass,
            card: question("q1"),
            afk: true,
            deadline_ms: None,
        },
        Case {
            then: Then::ShownPlain,
            mode: GateOffer::Hold,
            // A step the user went back to (the card's Back button) comes with their earlier
            // answer filled in: they are revising it themselves, so it is never offered.
            card: json!({"type": "extension_ui_request", "id": "q2", "method": "select",
                         "attention": "question", "title": "Which?", "options": ["ship it", "hold"],
                         "prefill": "hold"}),
            afk: false,
            deadline_ms: None,
        },
        Case {
            then: Then::EscalatedThenAfk,
            mode: GateOffer::Hold,
            card: question("q1"),
            afk: false,
            deadline_ms: None,
        },
    ];

    for c in cases {
        let mut limits = limits();
        if let Some(ms) = c.deadline_ms {
            limits.gate_deadline = Duration::from_millis(ms);
        }
        let mut h = harness_with(limits);
        let gate = Arc::new(FakeGate {
            mode: c.mode,
            offered: Mutex::new(Vec::new()),
        });
        h.rt.set_question_gate(gate.clone());
        if c.afk {
            h.rt.set_afk_policy(Arc::new(Policy));
        }
        let (chat, _, mut w) = running_turn(&mut h).await;
        w.emit(c.card.clone()).await;
        let id = c.card["id"].as_str().unwrap().to_owned();

        match c.then {
            Then::ShownPlain | Then::AfkAnswered => {
                if matches!(c.then, Then::AfkAnswered) {
                    let ans = w.expect("extension_ui_response").await;
                    assert_eq!(
                        ans["value"], "AFK default",
                        "AFK still answers a passed card"
                    );
                } else {
                    h.until("the card waits for the user", |h| {
                        h.rt.live_thread(&chat)
                            .is_some_and(|t| t.interactions.len() == 1)
                    })
                    .await;
                    assert_eq!(
                        h.rt.live_thread(&chat).unwrap().interactions[0].gate,
                        None,
                        "a passed card carries no gate mark"
                    );
                }
                let seen = gate.offered.lock().unwrap().clone();
                if c.card["attention"] == "question"
                    && c.card.get("secret").is_none()
                    && c.card.get("prefill").is_none()
                {
                    assert_eq!(
                        seen,
                        [id.as_str()],
                        "a question card is offered to the gate"
                    );
                } else {
                    assert!(
                        seen.is_empty(),
                        "an approval, a secret or a revisited step never reaches the gate"
                    );
                }
            }
            Then::Decided
            | Then::Escalated
            | Then::EscalatedThenAfk
            | Then::FailedVerdict
            | Then::UserAnswered
            | Then::TimedOut => {
                let applied = if matches!(c.then, Then::TimedOut) {
                    // No verdict ever comes: the shortened hold ends by itself and the card
                    // is the user's again, counted like any other.
                    h.until("the hold ends by itself", |h| {
                        h.rt.live_thread(&chat).is_some_and(|t| {
                            t.interactions.iter().any(|i| {
                                i.id == id
                                    && i.gate
                                        .as_ref()
                                        .is_some_and(|g| g.state == GateStatus::Failed)
                            })
                        })
                    })
                    .await;
                    assert!(
                        needs_you_has(&h, &chat).await,
                        "a timed-out card counts as normal"
                    );
                    assert!(
                        w.no_command_for(Duration::from_millis(120)).await.is_none(),
                        "nothing was answered for the user"
                    );
                    true
                } else {
                    h.until("the card is held", |h| {
                        gate_state(h, &chat, &id).is_some_and(|(s, _)| s == GateStatus::Checking)
                    })
                    .await;
                    // During the hold the badge stays quiet.
                    assert!(
                        !needs_you_has(&h, &chat).await,
                        "a held card is not counted"
                    );
                    match c.then {
                    Then::Decided => h.gate_verdict(
                        &chat,
                        &id,
                        GateOutcome::Decide {
                            fields: serde_json::from_value(
                                json!({"value": "ship it (Helm chose this default for the user)"}),
                            )
                            .unwrap(),
                            marker: "Helm answered for you: ship it".into(),
                            ask_id: "ask-1".into(),
                        },
                    ).await,
                    Then::Escalated | Then::EscalatedThenAfk => h.gate_verdict(&chat, &id, GateOutcome::Escalate { brief: brief() }).await,
                    Then::FailedVerdict => h.gate_verdict(
                        &chat,
                        &id,
                        GateOutcome::Failed {
                            note: "Helm couldn't check this one.".into(),
                        },
                    ).await,
                    Then::UserAnswered => {
                        h.call(
                            "interaction_answer",
                            json!({"chatId": chat, "requestId": id, "value": "hold"}),
                        )
                        .await
                        .unwrap();
                        let ans = w.expect("extension_ui_response").await;
                        assert_eq!((ans["id"].as_str(), ans["value"].as_str()), (Some(id.as_str()), Some("hold")));
                        // The verdict arrives after the user answered: it finds no card.
                        h.gate_verdict(
                            &chat,
                            &id,
                            GateOutcome::Escalate { brief: brief() },
                        ).await
                    }
                        _ => unreachable!(),
                    }
                };
                let expect_applied = !matches!(c.then, Then::UserAnswered);
                assert_eq!(
                    applied, expect_applied,
                    "the verdict finds the card it is for"
                );
                match c.then {
                    Then::Decided => {
                        let ans = w.expect("extension_ui_response").await;
                        assert_eq!(
                            (ans["id"].as_str(), ans["value"].as_str()),
                            (
                                Some(id.as_str()),
                                Some("ship it (Helm chose this default for the user)")
                            )
                        );
                        h.until("the card is gone", |h| {
                            h.rt.live_thread(&chat)
                                .is_some_and(|t| t.interactions.iter().all(|i| i.id != id))
                        })
                        .await;
                        h.until("the transcript line", |h| {
                            h.col("SELECT text FROM messages WHERE role = 'context'")
                                == ["Helm answered for you: ship it"]
                                && h.col("SELECT json_extract(details, '$.contextKind') FROM messages WHERE role = 'context'")
                                    == [serde_json::to_value(ContextKind::Gatekeeper).unwrap().as_str().unwrap()]
                                && h.col("SELECT source_key FROM messages WHERE role = 'context'")
                                    == ["c:ask-1"]
                        })
                        .await;
                        assert!(
                            !h.gate_verdict(
                                &chat,
                                &id,
                                GateOutcome::Failed {
                                    note: "late".into()
                                }
                            )
                            .await,
                            "a second verdict on a gone card is false"
                        );
                    }
                    Then::Escalated | Then::EscalatedThenAfk => {
                        h.until("the brief sits on the card", |h| {
                            gate_state(h, &chat, &id).is_some_and(|(s, i)| {
                                s == GateStatus::Escalated
                                    && i.prefill.as_deref() == Some("ship it")
                                    && i.gate.as_ref().is_some_and(|g| {
                                        g.brief
                                            .as_ref()
                                            .is_some_and(|b| b.problem.starts_with("It asks"))
                                    })
                            })
                        })
                        .await;
                        assert!(
                            needs_you_has(&h, &chat).await,
                            "an escalated card counts from then on"
                        );
                        if matches!(c.then, Then::EscalatedThenAfk) {
                            // AFK turns on later: its sweep answers every plain question, but
                            // this one was judged to need the user, so it stays theirs.
                            h.rt.set_afk_policy(Arc::new(Policy));
                            h.rt.afk_sweep();
                            assert!(
                                w.no_command_for(Duration::from_millis(500)).await.is_none(),
                                "AFK never answers a card the gate handed to the user"
                            );
                            assert!(
                                gate_state(&h, &chat, &id)
                                    .is_some_and(|(s, _)| s == GateStatus::Escalated),
                                "the card is still there"
                            );
                        }
                    }
                    Then::FailedVerdict => {
                        h.until("the quiet line", |h| {
                            h.rt.live_thread(&chat).is_some_and(|t| {
                                t.interactions.iter().any(|i| {
                                    i.id == id
                                        && i.gate.as_ref().is_some_and(|g| {
                                            g.state == GateStatus::Failed
                                                && g.note.as_deref()
                                                    == Some("Helm couldn't check this one.")
                                        })
                                })
                            })
                        })
                        .await;
                        assert!(
                            needs_you_has(&h, &chat).await,
                            "a failed card counts as normal"
                        );
                    }
                    Then::UserAnswered => {
                        assert!(h
                            .rt
                            .live_thread(&chat)
                            .is_some_and(|t| t.interactions.iter().all(|i| i.id != id)));
                    }
                    _ => {}
                }
                let seen = gate.offered.lock().unwrap().clone();
                assert_eq!(
                    seen,
                    [id.as_str()],
                    "the gate was asked about the card once"
                );
            }
        }
    }
}

/// The stop judge's hold, one table beside the question gate's. A fake judge only says whether to
/// hold a turn end and records what it was offered; the test plays the judge's verdict by hand
/// (`stop_verdict`), a message during the hold, the worker leaving, an archive, a Stop and the
/// deadline (shortened). Every wait is on a state the actor has already settled, never on a
/// sleep; every row ends with the turn finished exactly once, or dropped on purpose.
#[tokio::test(start_paused = true)]
async fn the_stop_judge_holds_a_turn_end_until_it_answers() {
    use crate::seams::{StopJudge, StopKind, StopOffer, StopOutcome, TurnEnd};
    use crate::types::ContextKind;

    struct FakeJudge {
        offer: StopOffer,
        ends: Mutex<Vec<TurnEnd>>,
        line: Option<String>,
    }
    impl StopJudge for FakeJudge {
        fn offer(&self, _: &str, end: &TurnEnd) -> StopOffer {
            self.ends.lock().unwrap().push(end.clone());
            self.offer
        }
        fn turn_line(&self, _: &str) -> Option<String> {
            self.line.clone()
        }
    }
    struct AfkText;
    impl crate::seams::AfkPolicy for AfkText {
        fn turn_text(&self, _: &str) -> Option<String> {
            Some("[AFK] away".into())
        }
        fn decide(
            &self,
            _: &str,
            _: &crate::types::Interaction,
            _: bool,
        ) -> crate::seams::AfkAction {
            crate::seams::AfkAction::Leave
        }
    }

    #[derive(Clone, Copy)]
    enum Then {
        /// No judge installed: the turn finishes at once.
        NoJudge,
        /// The judge passes: the same.
        Pass,
        Continue,
        Stop(StopKind, ContextKind),
        Done(Option<&'static str>),
        Failed,
        /// The hold ends by itself (shortened).
        Deadline,
        /// A message during the hold: the finish is announced first, the late verdict is false,
        /// and the next turn's end is a hold of its own.
        Send,
        WorkerExit,
        Archive,
        /// The user's Stop on the checked chat finishes it.
        StopWhileHeld,
        /// Never offered: an interrupted turn.
        Interrupted,
        /// Never offered: a Stop the user asked for while the turn ran.
        UserStopped,
        /// Never offered: a message waiting to go out when the turn ends.
        MessageWaiting,
        /// Never offered, and the chat keeps running: Claude has an unread steer.
        UnreadSteer,
        /// Never offered: a background agent is still running.
        AgentRunning,
    }
    use Then::*;
    let cases = [
        NoJudge,
        Pass,
        Continue,
        Stop(StopKind::Blocker, ContextKind::StopBlocker),
        Stop(StopKind::Limit, ContextKind::StopLimit),
        Stop(StopKind::Failure, ContextKind::StopFailure),
        Stop(StopKind::Asked, ContextKind::StopAsked),
        Done(Some("Run finished: 2 choices were made for you.")),
        Done(None),
        Failed,
        Deadline,
        Send,
        WorkerExit,
        Archive,
        StopWhileHeld,
        Interrupted,
        UserStopped,
        MessageWaiting,
        UnreadSteer,
        AgentRunning,
    ];

    fn completions(h: &H) -> usize {
        h.events("completion").len()
    }
    fn holds(h: &H) -> Vec<String> {
        h.col("SELECT chat_id FROM chat_stop_holds")
    }
    fn checking(h: &H, chat: &str) -> bool {
        h.rt.live_thread(chat)
            .is_some_and(|t| t.stop_check.is_some())
    }
    fn context_rows(h: &H) -> Vec<String> {
        h.col("SELECT json_extract(details, '$.contextKind') || ': ' || text FROM messages WHERE role = 'context'")
    }
    fn kind_name(k: ContextKind) -> String {
        serde_json::to_value(k)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    }

    for then in cases {
        let mut lim = limits();
        if matches!(then, Deadline) {
            lim.stop_deadline = Duration::from_millis(150);
        }
        let mut h = harness_with(lim);
        let judge = Arc::new(FakeJudge {
            offer: if matches!(then, Pass) {
                StopOffer::Pass
            } else {
                StopOffer::Hold
            },
            ends: Mutex::new(Vec::new()),
            line: None,
        });
        if !matches!(then, NoJudge) {
            h.rt.set_stop_judge(judge.clone());
        }
        let (chat, _, mut w) = running_turn(&mut h).await;
        let ended = |j: &FakeJudge| j.ends.lock().unwrap().clone();

        // How the turn ends: most rows end it cleanly with a question in its last message.
        match then {
            Interrupted => {
                w.emit(json!({"type": "agent_settled", "outcome": "error", "error": "API error"}))
                    .await;
                h.until("the turn failed", |h| h.status(&chat) == "interrupted")
                    .await;
                assert!(
                    ended(&judge).is_empty(),
                    "an interrupted turn is never offered"
                );
                continue;
            }
            UserStopped => {
                let (api, c2) = (h.api.clone(), chat.clone());
                let stop = tokio::spawn(async move {
                    api.call(&main(), "chat_stop", json!({"chatId": c2})).await
                });
                w.expect("abort").await;
                w.emit(json!({"type": "agent_settled", "outcome": "stopped"}))
                    .await;
                h.until("stopped", |h| h.status(&chat) == "stopped").await;
                stop.await.unwrap().ok();
                assert!(
                    ended(&judge).is_empty(),
                    "a Stop by the user is never offered"
                );
                assert!(holds(&h).is_empty());
                continue;
            }
            UnreadSteer => {
                let (steer, _) = h.send(&chat, "also this", "default").await;
                let p = w.expect("prompt").await;
                ack(&w, &p).await;
                h.until("the steer is accepted", |h| h.state(&steer) == "accepted")
                    .await;
                reply(&h, &w, "m1", "Shall I go ahead?").await;
                w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
                    .await;
                // The CLI opens its next turn on the steer by itself: the chat stays running.
                h.until("the settle was handled", |h| {
                    h.col("SELECT status FROM chats") == ["running"]
                })
                .await;
                assert!(
                    ended(&judge).is_empty(),
                    "a chat with an unread steer is not over"
                );
                assert_eq!(completions(&h), 0);
                continue;
            }
            MessageWaiting => {
                let (waiting, _) = h.send(&chat, "also this", "default").await;
                let _p = w.expect("prompt").await; // handed over, not yet read by Claude
                assert_ne!(h.state(&waiting), "accepted");
            }
            AgentRunning => {
                w.emit(json!({"type": "subagent_start", "toolCallId": "sa_1", "name": "background job"}))
                    .await;
                h.until("the agent is running", |h| {
                    h.rt.live_thread(&chat)
                        .is_some_and(|t| t.subagents_running == 1)
                })
                .await;
            }
            _ => {}
        }
        reply(&h, &w, "m1", "Shall I go ahead?").await;
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;

        match then {
            NoJudge | Pass | MessageWaiting | AgentRunning => {
                h.until("the turn finished", |h| completions(h) == 1).await;
                assert!(holds(&h).is_empty() && !checking(&h, &chat));
                let seen = ended(&judge);
                if matches!(then, Pass) {
                    assert_eq!(seen.len(), 1, "the judge was asked about the turn end once");
                } else {
                    assert!(seen.is_empty(), "this turn end is never offered");
                }
                continue;
            }
            _ => {}
        }

        // Everything else is held: the finish waits, the chat reads as being checked, and the
        // hold is on record for anything watching the chat.
        h.until("the turn end is held", |h| {
            ended(&judge).len() == 1 && checking(h, &chat)
        })
        .await;
        let end = ended(&judge).remove(0);
        assert_eq!(holds(&h), [chat.as_str()], "the hold is recorded");
        assert_eq!(h.status(&chat), "idle");
        assert_eq!(completions(&h), 0, "no finish while the judge checks");
        assert!(h.col("SELECT 1 FROM chat_completions").is_empty());

        match then {
            Continue => {
                assert!(
                    h.stop_verdict(&chat, &end.run_id, StopOutcome::Continue)
                        .await
                );
                assert!(holds(&h).is_empty() && !checking(&h, &chat));
                assert_eq!(completions(&h), 0, "carrying on drops the finish");
                assert!(h.col("SELECT 1 FROM chat_completions").is_empty());
            }
            Stop(kind, ck) => {
                let ok = h
                    .stop_verdict(
                        &chat,
                        &end.run_id,
                        StopOutcome::Stop {
                            kind,
                            line: "Blocker: needs a sign-in.".into(),
                        },
                    )
                    .await;
                assert!(ok);
                h.until("the class row, then the finish", |h| completions(h) == 1)
                    .await;
                assert_eq!(
                    context_rows(&h),
                    [format!("{}: Blocker: needs a sign-in.", kind_name(ck))]
                );
                assert!(holds(&h).is_empty() && !checking(&h, &chat));
            }
            Done(line) => {
                let ok = h
                    .stop_verdict(
                        &chat,
                        &end.run_id,
                        StopOutcome::Done {
                            line: line.map(str::to_owned),
                        },
                    )
                    .await;
                assert!(ok);
                h.until("the finish", |h| completions(h) == 1).await;
                let want: Vec<String> = line
                    .map(|l| format!("{}: {l}", kind_name(ContextKind::Gatekeeper)))
                    .into_iter()
                    .collect();
                assert_eq!(context_rows(&h), want);
            }
            Failed => {
                assert!(
                    h.stop_verdict(&chat, &end.run_id, StopOutcome::Failed)
                        .await
                );
                h.until("the finish", |h| completions(h) == 1).await;
                assert!(context_rows(&h).is_empty());
            }
            Deadline => {
                h.until("the hold ends by itself", |h| completions(h) == 1)
                    .await;
                assert!(holds(&h).is_empty() && !checking(&h, &chat));
            }
            Send => {
                let (nudge, _) = h.send(&chat, "go on", "default").await;
                let p = w.expect("prompt").await;
                assert_eq!(p["submissionId"], nudge.as_str());
                // The prompt left only after the earlier finish was written and announced.
                assert_eq!(completions(&h), 1);
                assert!(holds(&h).is_empty() && !checking(&h, &chat));
                assert!(
                    !h.stop_verdict(&chat, &end.run_id, StopOutcome::Continue)
                        .await,
                    "the late verdict finds the hold gone"
                );
                // The next turn's end is held on its own, under its own run: the old verdict
                // still lands nowhere, the new one does.
                ack(&w, &p).await;
                w.emit(json!({"type": "agent_start"})).await;
                w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
                    .await;
                h.until("the next end is held", |h| {
                    ended(&judge).len() == 2 && checking(h, &chat)
                })
                .await;
                let second = ended(&judge).remove(1);
                assert_ne!(second.run_id, end.run_id);
                assert!(
                    !h.stop_verdict(&chat, &end.run_id, StopOutcome::Failed)
                        .await
                );
                assert!(
                    checking(&h, &chat),
                    "an earlier turn's verdict ends no later hold"
                );
                assert!(
                    h.stop_verdict(&chat, &second.run_id, StopOutcome::Continue)
                        .await
                );
                assert_eq!(
                    completions(&h),
                    1,
                    "one finish in all: the dropped one is silent"
                );
            }
            WorkerExit => {
                w.exit().await;
                h.until("the finish", |h| completions(h) == 1).await;
                assert!(holds(&h).is_empty() && !checking(&h, &chat));
                assert!(
                    !h.stop_verdict(&chat, &end.run_id, StopOutcome::Continue)
                        .await
                );
            }
            Archive => {
                h.call("chat_archive", json!({"chatId": chat}))
                    .await
                    .unwrap();
                h.until("the hold is gone", |h| {
                    holds(h).is_empty() && !checking(h, &chat)
                })
                .await;
                assert_eq!(completions(&h), 0, "an archived chat announces nothing");
                assert!(
                    !h.stop_verdict(&chat, &end.run_id, StopOutcome::Continue)
                        .await
                );
            }
            StopWhileHeld => {
                h.call("chat_stop", json!({"chatId": chat})).await.unwrap();
                h.until("the finish", |h| completions(h) == 1).await;
                assert!(holds(&h).is_empty() && !checking(&h, &chat));
                assert!(
                    !h.stop_verdict(&chat, &end.run_id, StopOutcome::Continue)
                        .await
                );
            }
            _ => unreachable!(),
        }
        if !matches!(then, Continue | Archive | Send) {
            // A verdict twice finishes nothing twice.
            assert!(
                !h.stop_verdict(&chat, &end.run_id, StopOutcome::Failed)
                    .await
            );
            assert_eq!(completions(&h), 1);
        }
    }

    // The judge's own line rides each turn's context beside AFK's text.
    for (afk, line, want) in [
        (
            false,
            Some("[Helm] Mode changed."),
            Some("[Helm] Mode changed."),
        ),
        (
            true,
            Some("[Helm] Mode changed."),
            Some("[AFK] away\n\n[Helm] Mode changed."),
        ),
        (true, None, Some("[AFK] away")),
        (false, None, None),
    ] {
        let mut h = harness();
        if afk {
            h.rt.set_afk_policy(Arc::new(AfkText));
        }
        h.rt.set_stop_judge(Arc::new(FakeJudge {
            offer: StopOffer::Pass,
            ends: Mutex::new(Vec::new()),
            line: line.map(str::to_owned),
        }));
        let chat = h.create().await;
        h.send(&chat, "start", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        assert_eq!(p.get("context").and_then(Value::as_str), want);
    }
}
