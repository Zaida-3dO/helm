//! A chat finding its name.

use super::*;

fn title_of(h: &H, chat: &str) -> (String, String) {
    let t = h
        .col(&format!("SELECT title FROM chats WHERE id = '{chat}'"))
        .pop()
        .unwrap();
    let s = h
        .col(&format!("SELECT COALESCE(state, '') || '/' || COALESCE(job, '') FROM chat_titles WHERE chat_id = '{chat}'"))
        .pop()
        .unwrap_or_default();
    (t, s)
}

fn attempts_of(h: &H, chat: &str) -> i64 {
    h.col(&format!(
        "SELECT attempts FROM chat_titles WHERE chat_id = '{chat}'"
    ))
    .pop()
    .and_then(|v| v.parse().ok())
    .unwrap_or(0)
}

/// A naming run this chat has in hand right now (`claimed` in the send's transaction,
/// `generating` once it runs). Both are written synchronously while the send is handled, so a
/// check straight after `send` cannot race a late starter.
fn job_running(h: &H, chat: &str) -> bool {
    matches!(
        h.col(&format!(
            "SELECT COALESCE(job, '') FROM chat_titles WHERE chat_id = '{chat}'"
        ))
        .pop()
        .as_deref(),
        Some("claimed") | Some("generating")
    )
}

/// One state: a chat either has a real title or needs one, and it needs one until a real one
/// lands. A label answer, a helper failure and a timeout all mean "not yet": the first-line
/// stand-in is the shown title but is never marked done, each next send runs the naming again
/// on the conversation so far, the cap stops the runs, and neither a good title nor a rename by
/// hand lets a run start once more.
#[tokio::test(start_paused = true)]
async fn the_naming_keeps_trying_until_a_real_title_lands() {
    let h = harness();
    // Once the script runs out the helper fails, for every chat after the first.
    *h.spawner.title.lock().unwrap() = Err("no title from this helper".into());
    let standin = "the nightly backup failed again last night";
    // Walk one chat through its turns: the table is (this send, then what the job row reads
    // like), over these scripted answers — a label, a failure, then a real title.
    *h.spawner.title_script.lock().unwrap() = std::collections::VecDeque::from([
        Ok("Title".to_owned()),
        Err("the helper died".to_owned()),
        Ok("Fixing the nightly backup".to_owned()),
    ]);
    let steps: [(&str, &str); 3] = [
        (standin, "fallback/failed"),
        ("dig into why it failed", "fallback/failed"),
        ("and tell me what you find", "generated/"),
    ];
    let chat = h.create().await;
    for (n, (text, want_state)) in steps.iter().enumerate() {
        h.send(&chat, text, if n == 0 { "default" } else { "steer" })
            .await;
        h.until(&format!("run {} settles", n + 1), |h| {
            title_of(h, &chat).1 == *want_state && attempts_of(h, &chat) == (n + 1) as i64
        })
        .await;
        // A note Helm writes into the chat names nothing.
        h.db.write(|tx| {
            let id = format!("note-{n}");
            tx.execute(
                "INSERT INTO submissions(id, chat_id, text, mode, state, created_at)
                 VALUES (?1, ?2, 'Helm restarted, so carry on', 'prompt', 'complete', ?3)",
                rusqlite::params![id, chat, helm_core::now_ms()],
            )?;
            tx.execute(
                "INSERT INTO submission_meta(submission_id, origin) VALUES (?1, 'app')",
                [&id],
            )
        })
        .unwrap();
    }
    let (title, state) = title_of(&h, &chat);
    assert_eq!(state, "generated/");
    assert_eq!(title, "Fixing the nightly backup");
    // The state flipped on the real answer and only on it: the label and the failure each
    // parked a failed job with the stand-in still the shown title and never marked done.
    let jobs = h.spawner.title_jobs.lock().unwrap().clone();
    assert_eq!(jobs.len(), 3, "one run per turn");
    assert_eq!(
        jobs[0].get("latest"),
        None,
        "the first run only has the first message: {jobs:?}"
    );
    assert_eq!(
        jobs[1]["firstRequest"], standin,
        "a retry names after the first real request, not the short send that triggered it"
    );
    assert_eq!(jobs[1]["latest"], "dig into why it failed");
    assert_eq!(jobs[2]["firstRequest"], standin);
    assert_eq!(jobs[2]["latest"], "and tell me what you find");
    assert_eq!(
        jobs[2]["recent"],
        json!(["dig into why it failed"]),
        "the retry reads the conversation so far"
    );
    // A good title ends it: a later send starts no run. The claim and the attempt counter are
    // written synchronously while the send is handled, so this checks cannot race: a send that
    // started a run would already have spent a fourth attempt.
    h.send(&chat, "one more thing", "steer").await;
    assert_eq!(attempts_of(&h, &chat), 3, "a titled chat spends no attempt");
    assert!(!job_running(&h, &chat), "a titled chat claims no job");

    // The cap: with the helper never answering, five sends at five points of one conversation
    // get five runs; a sixth send asks no more, and the stand-in was never marked done.
    let dull = h.create().await;
    for n in 0..6 {
        let text = format!("weather report line {}", n + 1);
        h.send(&dull, &text, if n == 0 { "default" } else { "steer" })
            .await;
        if n < 5 {
            h.until(&format!("dull run {}", n + 1), |h| {
                attempts_of(h, &dull) == (n + 1) as i64
            })
            .await;
        }
    }
    // The sixth send is checked straight away: it could only have started a run by spending a
    // sixth attempt or claiming a job, both of which the send itself would have written.
    assert_eq!(attempts_of(&h, &dull), 5, "the cap stops the runs");
    assert!(!job_running(&h, &dull), "a capped chat claims no job");
    assert_eq!(title_of(&h, &dull).1, "fallback/failed");
    assert_eq!(
        title_of(&h, &dull).0,
        "weather report line 1",
        "the stand-in stays the shown title when the tries run out"
    );

    // A chat longer than the retry window: 45 backlogged submissions must not push `latest`
    // back to the 40th message — the retry reads the newest turns from the back of the queue.
    let long = h.create().await;
    h.send(&long, "the oldest real request", "default").await;
    h.until("long run 1 parked", |h| attempts_of(h, &long) == 1)
        .await;
    let base = helm_core::now_ms() + 10_000_000;
    h.db.write(|tx| {
        for n in 1..=45 {
            tx.execute(
                "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES (?1, ?2, ?3, 'delivered', ?4)",
                rusqlite::params![format!("bg-{n}"), long, format!("backlog line {n}"), base + n],
            )?;
        }
        Ok::<_, rusqlite::Error>(())
    })
    .unwrap();
    h.send(&long, "and a final message", "steer").await;
    // The attempt is written before the helper is asked, so wait for the job itself.
    h.until("long run 2 asked", |h| {
        let jobs = h.spawner.title_jobs.lock().unwrap();
        jobs.last().is_some_and(|j| {
            j["firstRequest"] == "the oldest real request" && j["latest"].is_string()
        })
    })
    .await;
    let long_job = h
        .spawner
        .title_jobs
        .lock()
        .unwrap()
        .last()
        .cloned()
        .unwrap();
    assert_eq!(long_job["firstRequest"], "the oldest real request");
    assert_eq!(
        long_job["latest"], "backlog line 45",
        "the latest turn names the chat, not the fortieth message: {long_job}"
    );
    assert_eq!(
        long_job["recent"],
        json!([
            "backlog line 41",
            "backlog line 42",
            "backlog line 43",
            "backlog line 44"
        ]),
        "the recent excerpts come from the back of the chat too"
    );

    // A rename by hand is has-a-title from then on: no run starts again, whatever the helper
    // would answer.
    let typed = h.create().await;
    h.send(
        &typed,
        "rename me later, this is only a stand-in",
        "default",
    )
    .await;
    h.until("typed chat's first run", |h| {
        attempts_of(h, &typed) == 1 && title_of(h, &typed).1 == "fallback/failed"
    })
    .await;
    h.call(
        "chat_rename",
        json!({"chatId": typed, "title": "Named by hand, kept"}),
    )
    .await
    .unwrap();
    // Checked straight after the send, where no race is possible: a run it started would
    // already have spent an attempt or taken a claim.
    h.send(&typed, "and another message", "steer").await;
    assert_eq!(
        attempts_of(&h, &typed),
        1,
        "a hand-named chat spends no attempt"
    );
    assert!(
        !job_running(&h, &typed),
        "a manual rename ends the automatic naming"
    );
    assert_eq!(
        title_of(&h, &typed),
        ("Named by hand, kept".into(), "manual/".into())
    );
}

/// The first send writes the fallback at once, then the automatic title replaces it.
#[tokio::test(start_paused = true)]
async fn a_fresh_chat_gets_its_fallback_then_an_automatic_title() {
    let h = harness();
    *h.spawner.title.lock().unwrap() = Ok("Fix the login redirect".into());
    *h.spawner.title_delay.lock().unwrap() = Duration::from_millis(600);
    let chat = h.create().await;
    h.send(
        &chat,
        "
  the login page redirects twice after sign-in, please look
more detail",
        "default",
    )
    .await;
    assert_eq!(
        title_of(&h, &chat).0,
        "the login page redirects twice after sign-in, please look",
        "fallback: the first non-blank line"
    );
    h.until("generated", |h| {
        title_of(h, &chat) == ("Fix the login redirect".into(), "generated/".into())
    })
    .await;
    let jobs = h.spawner.title_jobs.lock().unwrap().clone();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["forked"], false);
    // Later sends start no new job.
    h.send(&chat, "and another", "steer").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.spawner.title_jobs.lock().unwrap().len(), 1);
}

/// Titles and drafts ask Claude's small model, and a local one when Claude cannot: its limit is
/// reached, or it made no title. A chat on a local server gives Claude the one message its title
/// is made from and nothing else, and its draft never. With no model to ask, the title waits for
/// the chat's next send, at no cost.
#[tokio::test(start_paused = true)]
async fn small_jobs_ask_claude_and_fall_back_to_a_local_model() {
    let h = harness();
    *h.spawner.title.lock().unwrap() = Ok("Fix the login redirect".into());
    let local = Arc::new(FakeLocal {
        turns: Mutex::new(Vec::new()),
        outcome: Mutex::new(Ok("qwen3-8b-helm-4k".into())),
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
    h.db.write(|tx| helm_core::prefs::set_generic(tx, "autocomplete", &json!({"enabled": true})))
        .unwrap();
    let on_local_server =
        json!({"cwd": h.work.to_string_lossy(), "model": "local/ollama/qwen3-8b"});
    let jobs = |h: &H| h.spawner.title_jobs.lock().unwrap().clone();
    let is_local = |job: &Value| {
        job["model"] == "small-one"
            && job["localBaseUrl"] == "http://127.0.0.1:9"
            && job["localKey"] == "sk-fake-local-key"
            && job["localContextTokens"] == 65_536
            && job["localMaxOutputTokens"] == 16_384
    };
    let is_claude = |job: &Value| job.get("model").is_none() && job.get("localBaseUrl").is_none();
    let draft = |chat: &str| json!({"chatId": chat, "requestId": uuid::Uuid::new_v4().to_string(), "draft": "please fix the"});

    // Claude answers: its own small default, for both.
    let plain = h.create().await;
    h.send(&plain, "write the report on the q3 spend", "default")
        .await;
    h.until("a title from Claude", |h| {
        title_of(h, &plain).1 == "generated/"
    })
    .await;
    assert!(is_claude(&jobs(&h)[0]));
    h.call("autocomplete_suggest", draft(&plain)).await.unwrap();
    assert!(is_claude(&h.spawner.drafts.lock().unwrap()[0]));

    // A local chat: its title from the first message alone, its draft not at all while no local
    // model is ready.
    let made = h
        .call("chat_create", on_local_server.clone())
        .await
        .unwrap();
    let chat = made["id"].as_str().unwrap().to_owned();
    h.send(&chat, "private words for the local model", "default")
        .await;
    h.until("a local chat's title", |h| {
        title_of(h, &chat).1 == "generated/"
    })
    .await;
    let job = jobs(&h)[1].clone();
    assert!(is_claude(&job));
    assert_eq!(job["firstRequest"], "private words for the local model");
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO messages(chat_id, source_key, role, text, timestamp) VALUES (?1, 'u2', 'user', 'a second, later request', ?2)",
            rusqlite::params![chat, helm_core::now_ms() + 5],
        )
    })
    .unwrap();
    h.call(
        "chat_rename",
        json!({"chatId": chat, "title": "Typed by hand, private"}),
    )
    .await
    .unwrap();
    *h.spawner.title.lock().unwrap() = Ok("Private words for a local model".into());
    let s = h
        .call("title_suggest", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(s["title"], "Private words for a local model");
    let job = jobs(&h).last().unwrap().clone();
    assert_eq!(job["suggest"], 3);
    for private in ["a second, later request", "Typed by hand", "q3 spend"] {
        assert!(!job.to_string().contains(private), "{private}: {job}");
    }
    h.call("autocomplete_suggest", draft(&chat)).await.unwrap();
    assert_eq!(h.spawner.drafts.lock().unwrap().len(), 1, "never to Claude");

    // Claude's limit is reached and no local model is ready: nothing runs, the title waits.
    seed_window(&h, 100.0, 3_600_000);
    use crate::runtime::Judge;
    let judged = json!({"kind": "stop", "model": "sonnet"});
    assert!(h.rt.judge(&judged).is_err(), "no judgement without a model");
    let before = jobs(&h).len();
    let waits = h.create().await;
    h.send(&waits, "rename the deploy script safely", "default")
        .await;
    h.until("the title waits", |h| {
        title_of(h, &waits).1 == "fallback/waiting"
    })
    .await;
    assert_eq!((attempts_of(&h, &waits), jobs(&h).len()), (0, before));

    // One is ready: it takes the waiting title at the next send, and the drafts of both chats.
    local.limits.lock().unwrap().small_job = Some(("ollama".into(), "small-one".into()));
    h.send(&waits, "and keep the old name working", "steer")
        .await;
    h.until("the waiting title is made", |h| {
        title_of(h, &waits).1 == "generated/"
    })
    .await;
    assert!(is_local(jobs(&h).last().unwrap()));
    tokio::time::advance(Duration::from_secs(10)).await;
    for c in [&plain, &chat] {
        h.call("autocomplete_suggest", draft(c)).await.unwrap();
    }
    let drafts = h.spawner.drafts.lock().unwrap().clone();
    assert_eq!(drafts.len(), 3);
    assert!(is_local(&drafts[1]) && is_local(&drafts[2]));
    let (job, by) = h.rt.judge(&judged).unwrap();
    assert!(is_local(&job) && by == Judge::Local);

    // Claude answers again but makes no title: the local model is asked next.
    seed_window(&h, 2.0, 3_600_000);
    let (job, by) = h.rt.judge(&judged).unwrap();
    assert!(job == judged && by == Judge::Claude);
    h.spawner
        .title_script
        .lock()
        .unwrap()
        .push_back(Err("signed out".into()));
    let before = jobs(&h).len();
    let second = h.create().await;
    h.send(&second, "tidy the notes on backups", "default")
        .await;
    h.until("the local model names it", |h| {
        title_of(h, &second).1 == "generated/"
    })
    .await;
    let tried = jobs(&h)[before..].to_vec();
    assert_eq!(tried.len(), 2);
    assert!(is_claude(&tried[0]) && is_local(&tried[1]));
}

/// A title job the burst cap stops before its helper ever ran costs the chat nothing: the
/// attempt the run had charged goes back, and the next send takes the chat's first real look.
#[tokio::test(start_paused = true)]
async fn a_title_job_the_burst_cap_stops_costs_the_chat_nothing() {
    use std::sync::atomic::Ordering;
    let h = harness();
    *h.spawner.title.lock().unwrap() = Ok("A real name at last".into());
    let chat = h.create().await;
    // Every place in the burst queue is taken by the time this chat's job reaches it.
    h.rt.sh
        .titles
        .jobs
        .store(crate::titles::MAX_JOBS, Ordering::SeqCst);
    h.send(&chat, "name a chat during a busy burst", "default")
        .await;
    h.until("capped job parked", |h| {
        title_of(h, &chat).1 == "fallback/failed"
    })
    .await;
    assert_eq!(
        attempts_of(&h, &chat),
        0,
        "a run that never reached a model spends no attempt"
    );
    // Room in the queue again: the next send takes the chat's first real look and names it.
    h.rt.sh.titles.jobs.store(0, Ordering::SeqCst);
    h.send(&chat, "and a second message", "steer").await;
    h.until("the retry names the chat", |h| {
        title_of(h, &chat).1 == "generated/"
    })
    .await;
    assert_eq!(title_of(&h, &chat).0, "A real name at last");
    assert_eq!(attempts_of(&h, &chat), 1);
}

/// A manual rename wins over a title that arrives later; a failed job keeps the fallback.
#[tokio::test(start_paused = true)]
async fn a_manual_rename_wins_and_a_failure_keeps_the_fallback() {
    let h = harness();
    *h.spawner.title.lock().unwrap() = Ok("Generated title".into());
    *h.spawner.title_delay.lock().unwrap() = Duration::from_millis(200);
    let chat = h.create().await;
    h.send(&chat, "do the thing", "default").await;
    let bad = h
        .call("chat_rename", json!({"chatId": chat, "title": "  "}))
        .await
        .unwrap_err();
    assert_eq!(bad.code, "bad_args");
    // A direction override and a zero-width space in the title are taken out.
    let r = h
        .call(
            "chat_rename",
            json!({"chatId": chat, "title": "My \u{202E}na\u{200B}me"}),
        )
        .await
        .unwrap();
    assert_eq!(r["titleState"], "manual");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        title_of(&h, &chat),
        ("My name".into(), "manual/".into()),
        "the rename wins"
    );
    // A failing helper leaves the fallback and marks the job failed.
    *h.spawner.title.lock().unwrap() = Err("no".into());
    *h.spawner.title_delay.lock().unwrap() = Duration::ZERO;
    let other = h.create().await;
    h.send(&other, "second chat", "default").await;
    h.until("failed", |h| {
        title_of(h, &other) == ("second chat".into(), "fallback/failed".into())
    })
    .await;
    // A suggestion is answered, not written.
    *h.spawner.title.lock().unwrap() = Ok("Suggested".into());
    h.until("the user row", |h| {
        !h.col(&format!(
            "SELECT id FROM messages WHERE chat_id = '{other}' AND role = 'user'"
        ))
        .is_empty()
    })
    .await;
    let s = h
        .call("title_suggest", json!({"chatId": other}))
        .await
        .unwrap();
    assert_eq!(s["title"], "Suggested");
    assert_eq!(s["titles"], json!(["Suggested"]));
    assert_eq!(title_of(&h, &other).0, "second chat");
    // Several options come back cleaned: no repeat (ignoring case), nothing equal to the current
    // title, at most three. The job carries the titles (only) of the siblings, archived ones
    // included, and none of their messages.
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO messages(chat_id, source_key, role, text, timestamp, details)
             VALUES (?1, 'u0', 'user', 'Helm restarted, so carry on', 1, '{\"origin\":\"app\"}')",
            [&other],
        )?;
        tx.execute(
            "UPDATE chats SET title = 'Helm 2.0 · crew X: fix', archived = 1 WHERE id = ?1",
            [&chat],
        )
    })
    .unwrap();
    *h.spawner.title.lock().unwrap() = Ok(
        "second chat\nHelm 2.0 · crew Y: add\nhelm 2.0 · crew y: add\n \nThird\nFourth\nFifth"
            .into(),
    );
    let s = h
        .call("title_suggest", json!({"chatId": other}))
        .await
        .unwrap();
    assert_eq!(
        s["titles"],
        json!(["Helm 2.0 · crew Y: add", "Third", "Fourth"])
    );
    assert_eq!(s["title"], "Helm 2.0 · crew Y: add");
    let jobs = h.spawner.title_jobs.lock().unwrap().clone();
    let job = jobs.last().unwrap();
    assert_eq!(job["suggest"], 3);
    assert_eq!(job["firstRequest"], "second chat", "not Helm's own note");
    assert_eq!(job["currentTitle"], "second chat");
    assert_eq!(job["siblingTitles"], json!(["Helm 2.0 · crew X: fix"]));
    assert_eq!(job["profileTitles"], json!([]));
    assert!(!job.to_string().contains("do the thing"));
    // A helper that cannot answer never leaves the dialog waiting on nothing: the answer is a name
    // from the first message (cut at a word, one line) with the reason in plain words.
    *h.spawner.title.lock().unwrap() = Err("timed out".into());
    let long =
        "Plan the 2.5 release: a very long first request that goes on and on about the board";
    let third = h.create().await;
    h.send(&third, long, "default").await;
    h.until("the user row", |h| {
        !h.col(&format!(
            "SELECT id FROM messages WHERE chat_id = '{third}' AND role = 'user'"
        ))
        .is_empty()
    })
    .await;
    h.call(
        "chat_rename",
        json!({"chatId": third, "title": "Renamed by hand"}),
    )
    .await
    .unwrap();
    let s = h
        .call("title_suggest", json!({"chatId": third}))
        .await
        .unwrap();
    assert_eq!(
        s["titles"],
        json!(["Plan the 2.5 release: a very long first request"])
    );
    assert!(s["message"].as_str().unwrap().contains("timed out"), "{s}");
    // A name that is the title the chat already has is no suggestion: that is an error the dialog
    // shows, not an empty wait.
    let same = h
        .call("title_suggest", json!({"chatId": other}))
        .await
        .unwrap_err();
    assert_eq!(same.code, "unavailable");
    assert!(same.message.contains("timed out"), "{}", same.message);
    // A failed title job is parked, not dead: the chat's next send starts a fresh job, but the
    // retry names the chat from its first real request, not from this send's words — the next
    // send after a failure is usually a short reply like "ok", which must not become the name.
    *h.spawner.title.lock().unwrap() = Ok("Named after the retry".into());
    h.send(&other, "ok", "steer").await;
    h.until("the retry names the chat", |h| {
        title_of(h, &other) == ("Named after the retry".into(), "generated/".into())
    })
    .await;
    let retried = h
        .spawner
        .title_jobs
        .lock()
        .unwrap()
        .last()
        .cloned()
        .unwrap();
    assert_eq!(
        retried["firstRequest"], "second chat",
        "the retry names the chat after its first request, not after \"ok\""
    );
}

/// A message the host sends into a fresh chat (another chat's, a schedule's) names the chat as a
/// typed one does: the fallback title at once, from the body and not from the header, and a title
/// job; a chat that already has a message is left alone.
#[tokio::test(start_paused = true)]
async fn a_host_sent_first_message_names_the_chat() {
    use crate::submit::{host_send, HostSend};
    use crate::types::SubmissionOrigin;
    let h = harness();
    *h.spawner.title.lock().unwrap() = Ok("Generated by the helper".into());
    *h.spawner.title_delay.lock().unwrap() = Duration::from_millis(400);
    let chat = h.create().await;
    let framed = crate::tools::frame(
        "Orchestrator",
        "chat-1",
        "Check the nightly backup job\nand report",
    );
    host_send(
        &h.rt,
        HostSend {
            chat_id: &chat,
            submission_id: "first",
            text: &framed,
            origin: SubmissionOrigin::OtherChat,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    assert_eq!(title_of(&h, &chat).0, "Check the nightly backup job");
    h.until("generated", |h| {
        title_of(h, &chat) == ("Generated by the helper".into(), "generated/".into())
    })
    .await;
    let jobs = h.spawner.title_jobs.lock().unwrap().clone();
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        jobs[0]["firstRequest"], "Check the nightly backup job\nand report",
        "the sender's header is not what the chat is about"
    );
    host_send(
        &h.rt,
        HostSend {
            chat_id: &chat,
            submission_id: "second",
            text: "Another note",
            origin: SubmissionOrigin::OtherChat,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    assert_eq!(title_of(&h, &chat).0, "Generated by the helper");
    assert_eq!(h.spawner.title_jobs.lock().unwrap().len(), 1);
    // A message typed on another PC names the chat from the person's own words, never the PC
    // line, and the job asks about the same words. A short first message starts a job too.
    let typed = h.create().await;
    host_send(
        &h.rt,
        HostSend {
            chat_id: &typed,
            submission_id: "typed",
            text: "[Typed on Laptop]\nwhat is the dog page called",
            origin: SubmissionOrigin::Remote,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    assert_eq!(title_of(&h, &typed).0, "what is the dog page called");
    h.until("the typed-chat job", |h| {
        h.spawner.title_jobs.lock().unwrap().len() == 2
    })
    .await;
    let typed_job = h.spawner.title_jobs.lock().unwrap()[1].clone();
    assert_eq!(
        typed_job["firstRequest"], "what is the dog page called",
        "the PC line never names the chat"
    );
    // The phone's voice lines go the same way: mode note, unheard-reply note and the age line
    // of a message queued while Helm was down are not the chat's subject.
    let phone = h.create().await;
    host_send(
        &h.rt,
        HostSend {
            chat_id: &phone,
            submission_id: "phone",
            text: "[Voice · conversation: speak it, short, no markup]\n[Not heard by the user: your reply \"Sure.\" was never played]\n(sent 5 min ago, queued while Helm was offline)\nsummarise the notes on backups",
            origin: SubmissionOrigin::Voice,
            page: None,
            kind: None,
            wait: None,
        },
    )
    .unwrap();
    assert_eq!(title_of(&h, &phone).0, "summarise the notes on backups");
    h.until("the phone-chat job", |h| {
        h.spawner.title_jobs.lock().unwrap().len() == 3
    })
    .await;
    let phone_job = h.spawner.title_jobs.lock().unwrap()[2].clone();
    assert_eq!(phone_job["firstRequest"], "summarise the notes on backups");
}
