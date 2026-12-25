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
    h.until("long run 2 parked", |h| attempts_of(h, &long) == 2)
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

/// A background model set in preferences rides on the helper job: the `claude` name for a Claude
/// chat, and for a chat on a local model server the `local` name resolved through that chat's own
/// server (address and window on the job; the key travels too, and the process spawner moves it
/// into the helper's environment). Nothing set leaves the job as it was.
#[tokio::test(start_paused = true)]
async fn a_configured_background_model_rides_on_the_helper_job() {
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

    // Nothing configured: the job is exactly what it was before this setting existed.
    let plain = h.create().await;
    h.send(&plain, "write the report on the q3 spend", "default")
        .await;
    h.until("plain title job", |h| {
        !h.spawner.title_jobs.lock().unwrap().is_empty()
    })
    .await;
    assert!(
        h.spawner.title_jobs.lock().unwrap()[0]
            .get("model")
            .is_none(),
        "an unset preference changes nothing"
    );

    // A local chat with no local model chosen is named by Claude's small model from its first
    // message alone (the `titlesLocalViaClaude` preference is on when missing): the job asks haiku,
    // has no local route, and carries no other title and no later request.
    let made = h
        .call(
            "chat_create",
            json!({"cwd": h.work.to_string_lossy(), "model": "local/ollama/qwen3-8b"}),
        )
        .await
        .unwrap();
    let unset_local = made["id"].as_str().unwrap().to_owned();
    h.send(&unset_local, "private words for the local model", "default")
        .await;
    h.until("local title via Claude", |h| {
        h.spawner.title_jobs.lock().unwrap().len() >= 2
    })
    .await;
    let via = h.spawner.title_jobs.lock().unwrap()[1].clone();
    assert_eq!(via["firstRequest"], "private words for the local model");
    assert_eq!(via["model"], "haiku");
    assert!(via.get("localBaseUrl").is_none() && via.get("localKey").is_none());
    h.until("the first user row", |h| {
        !h.col(&format!(
            "SELECT id FROM messages WHERE chat_id = '{unset_local}' AND role = 'user'"
        ))
        .is_empty()
    })
    .await;
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO messages(chat_id, source_key, role, text, timestamp) VALUES (?1, 'u2', 'user', 'a second, later request', ?2)",
            rusqlite::params![unset_local, helm_core::now_ms() + 5],
        )
    })
    .unwrap();
    h.call(
        "chat_rename",
        json!({"chatId": unset_local, "title": "Typed by hand, private"}),
    )
    .await
    .unwrap();
    *h.spawner.title.lock().unwrap() = Ok("Private words for a local model".into());
    let s = h
        .call("title_suggest", json!({"chatId": unset_local}))
        .await
        .unwrap();
    assert_eq!(s["title"], "Private words for a local model");
    let suggest = h.spawner.title_jobs.lock().unwrap().last().unwrap().clone();
    assert_eq!(suggest["suggest"], 3);
    assert_eq!(suggest["model"], "haiku");
    for k in [
        "latest",
        "siblingTitles",
        "profileTitles",
        "recent",
        "currentTitle",
    ] {
        assert!(
            suggest.get(k).is_none(),
            "{k} stays off a local chat's job: {suggest}"
        );
    }
    assert!(!suggest.to_string().contains("a second, later request"));
    assert!(!suggest.to_string().contains("Typed by hand"));
    assert!(!suggest.to_string().contains("q3 spend"));

    *h.spawner.title.lock().unwrap() = Ok("Fix the login redirect".into());
    // With the preference off a local chat's words never go to Claude: no job runs and the
    // fallback title stays.
    h.db.write(|tx| helm_core::prefs::set_generic(tx, "titlesLocalViaClaude", &json!(false)))
        .unwrap();
    let before = h.spawner.title_jobs.lock().unwrap().len();
    let made = h
        .call(
            "chat_create",
            json!({"cwd": h.work.to_string_lossy(), "model": "local/ollama/qwen3-8b"}),
        )
        .await
        .unwrap();
    let kept_local = made["id"].as_str().unwrap().to_owned();
    h.send(&kept_local, "more private words", "default").await;
    // The refusal parks a free `waiting` job: no run starts and no attempt is spent while the
    // setting stands, but a later send asks again once a background model exists again.
    h.until("local fallback", |h| {
        title_of(h, &kept_local).1 == "fallback/waiting"
    })
    .await;
    assert_eq!(attempts_of(&h, &kept_local), 0, "the wait costs no attempt");
    assert_eq!(
        h.spawner.title_jobs.lock().unwrap().len(),
        before,
        "no title job ran for the local chat"
    );
    h.until("the user row", |h| {
        !h.col(&format!(
            "SELECT id FROM messages WHERE chat_id = '{kept_local}' AND role = 'user'"
        ))
        .is_empty()
    })
    .await;
    // The Rename dialog is answered at once, with the reason (the chat's own title is already the
    // start of its first message, so there is no other name to offer).
    let off = h
        .call("title_suggest", json!({"chatId": kept_local}))
        .await
        .unwrap_err();
    assert_eq!(off.code, "unavailable");
    assert!(
        off.message.contains("no background model is chosen"),
        "{}",
        off.message
    );
    assert_eq!(h.spawner.title_jobs.lock().unwrap().len(), before);

    // The generic writer behind the `preference` op (the op itself lives in core, outside this
    // crate's harness; the writer is the part that classifies and validates).
    h.db.write(|tx| {
        helm_core::prefs::set_generic(
            tx,
            "backgroundModel",
            &json!({"claude": "qwen-turbo", "local": "qwen3-8b-helm-4k"}),
        )
    })
    .unwrap();

    let claude_chat = h.create().await;
    h.send(&claude_chat, "rename the deploy script safely", "default")
        .await;
    let made = h
        .call(
            "chat_create",
            json!({"cwd": h.work.to_string_lossy(), "model": "local/ollama/qwen3-8b"}),
        )
        .await
        .unwrap();
    let local_chat = made["id"].as_str().unwrap().to_owned();
    h.send(&local_chat, "summarise the notes on backups", "default")
        .await;

    // A local model that is chosen wins, whatever the preference says.
    h.until("both title jobs", |h| {
        h.spawner.title_jobs.lock().unwrap().len() >= before + 2
    })
    .await;
    let jobs = h.spawner.title_jobs.lock().unwrap().clone();
    let job_for = |needle: &str| {
        jobs.iter()
            .find(|j| {
                j["firstRequest"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(needle)
            })
            .cloned()
            .unwrap_or_else(|| panic!("no job for {needle}: {jobs:?}"))
    };
    let on_claude = job_for("rename the deploy script");
    assert_eq!(on_claude["model"], "qwen-turbo");
    assert!(
        on_claude.get("localBaseUrl").is_none(),
        "a Claude chat never gets the local route"
    );
    let on_local = job_for("summarise the notes on backups");
    assert_eq!(on_local["model"], "qwen3-8b-helm-4k");
    assert_eq!(on_local["localBaseUrl"], "http://127.0.0.1:9");
    assert_eq!(on_local["localKey"], "sk-fake-local-key");
    assert_eq!(on_local["localContextTokens"], 65_536);
    assert_eq!(on_local["localMaxOutputTokens"], 16_384);

    // The chat whose naming was refused is not left unnamed for good: with a background model
    // chosen again, its next send takes up the parked `waiting` job and a real title lands.
    let more = h.spawner.title_jobs.lock().unwrap().len();
    h.send(&kept_local, "keep the notes tidy too", "steer")
        .await;
    h.until("the waiting job runs", |h| {
        title_of(h, &kept_local).1 == "generated/"
    })
    .await;
    assert!(
        h.spawner.title_jobs.lock().unwrap().len() > more,
        "the parked waiting job started on the next send"
    );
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
