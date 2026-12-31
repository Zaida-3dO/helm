//! A password share link sent in by any path is found nowhere afterwards. Each path runs twice:
//! once with a link let through uncaught, to show the search finds what that path stores, and once
//! with a link that is caught.

use super::*;
use helm_core::share_link::{uncaught, LinkKeeper, CHAT_LINE, PLACEHOLDER};

/// The links handed over to be kept.
#[derive(Default)]
struct Keeper(Mutex<Vec<String>>);

impl LinkKeeper for Keeper {
    fn keep(&self, _chat: &str, link: &str) -> Option<String> {
        self.0.lock().unwrap().push(link.to_owned());
        Some("kept".into())
    }
    fn assign(&self, _: &str, _: &str) {}
}

static LOGGED: Mutex<String> = Mutex::new(String::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, r: &log::Record<'_>) {
        LOGGED.lock().unwrap().push_str(&r.args().to_string());
    }
    fn flush(&self) {}
}

fn files_hold(dir: &std::path::Path, needle: &[u8]) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            let path = e.path();
            if path.is_dir() {
                return files_hold(&path, needle);
            }
            std::fs::read(&path).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle))
        })
}

/// Whether the key turns up anywhere: a file of the profile (database, session logs, saved
/// files), an event, a helper's job, a line to a worker or a log line.
fn found(h: &H, sent: &[Value], key: &str) -> bool {
    let key = &key[..48];
    let held = format!(
        "{:?}{:?}{:?}{sent:?}{}",
        h.sink.events.lock().unwrap(),
        h.spawner.title_jobs.lock().unwrap(),
        h.spawner.drafts.lock().unwrap(),
        LOGGED.lock().unwrap(),
    );
    held.contains(key) || files_hold(&h.profile.path(""), key.as_bytes())
}

/// Send `link` in by one path; answers what the workers were told.
async fn send_in(h: &mut H, path: &str, link: &str) -> Vec<Value> {
    let chat = h.create().await;
    let said = format!("here: {link} thanks");
    let mut sent = Vec::new();
    match path {
        "draft" => {
            h.call(
                "draft_save",
                json!({"chatId": chat, "text": said, "revision": helm_core::now_ms()}),
            )
            .await
            .unwrap();
        }
        "typing suggestion" => {
            h.db.write(|tx| {
                helm_core::prefs::set_generic(tx, "autocomplete", &json!({"enabled": true}))
            })
            .unwrap();
            h.call(
                "autocomplete_suggest",
                json!({"chatId": chat, "requestId": uuid::Uuid::new_v4().to_string(), "draft": said}),
            )
            .await
            .unwrap();
        }
        "a first message, its name and the worker" => {
            *h.spawner.title.lock().unwrap() = Ok("A name".into());
            h.send(&chat, &said, "default").await;
            let mut w = h.worker().await;
            w.ready().await;
            sent.push(w.expect("prompt").await);
            h.until("the naming job", |h| {
                !h.spawner.title_jobs.lock().unwrap().is_empty()
            })
            .await;
        }
        "another chat's message and file" => {
            let sid = uuid::Uuid::new_v4().to_string();
            crate::submit::host_send_with_attachments(
                &h.rt,
                crate::submit::HostSend {
                    chat_id: &chat,
                    submission_id: &sid,
                    text: &said,
                    origin: crate::types::SubmissionOrigin::OtherChat,
                    page: None,
                    kind: None,
                    wait: None,
                },
                &[],
                &[crate::submit::HostFile {
                    name: "notes.txt",
                    bytes: said.as_bytes(),
                }],
            )
            .unwrap();
            let mut w = h.worker().await;
            w.ready().await;
            sent.push(w.expect("prompt").await);
        }
        "a recorded exchange" => {
            crate::submit::append_exchange(
                &h.rt,
                crate::submit::Exchange {
                    chat_id: &chat,
                    submission_id: &uuid::Uuid::new_v4().to_string(),
                    text: &said,
                    origin: crate::types::SubmissionOrigin::Speaker,
                    notice: Some(&said),
                    reply: &said,
                    at: helm_core::now_ms(),
                },
            )
            .unwrap();
        }
        "a long paste saved as a file" => {
            h.call(
                "attachment_text_put",
                json!({"chatId": chat, "name": "pasted.txt", "text": said}),
            )
            .await
            .unwrap();
        }
        "an answer to a question" => {
            let mut w = first_turn(h, &chat).await;
            h.send(&chat, "go on", "default").await;
            let p = w.expect("prompt").await;
            ack(&w, &p).await;
            w.emit(json!({"type": "agent_start"})).await;
            w.emit(json!({"type": "extension_ui_request", "id": "ui-1", "method": "input", "title": "What?"}))
                .await;
            h.until("the question", |h| h.status(&chat) != "idle").await;
            h.call(
                "interaction_answer",
                json!({"chatId": chat, "requestId": "ui-1", "value": said}),
            )
            .await
            .unwrap();
            sent.push(w.expect("extension_ui_response").await);
        }
        "an edited message" => {
            let mut w = first_turn(h, &chat).await;
            finished_turn(h, &mut w, &chat, "second", "m2", "answer two").await;
            let row = user_row(h, &chat, "second");
            let open = h
                .call(
                    "message_edit_open",
                    json!({"chatId": chat, "messageId": row}),
                )
                .await
                .unwrap();
            h.call(
                "message_resend",
                json!({"chatId": chat, "messageId": row, "revision": open["revision"],
                       "submissionId": uuid::Uuid::new_v4().to_string(), "text": said}),
            )
            .await
            .unwrap();
            w.expect("shutdown").await;
            w.exit().await;
            let mut w = h.worker().await;
            w.ready().await;
            sent.push(w.expect("prompt").await);
        }
        other => panic!("no such path: {other}"),
    }
    sent
}

#[tokio::test(start_paused = true)]
async fn a_share_link_sent_in_by_any_path_is_kept_and_found_nowhere_else() {
    let _ = log::set_logger(&Capture);
    log::set_max_level(log::LevelFilter::Trace);
    let paths = [
        "draft",
        "typing suggestion",
        "a first message, its name and the worker",
        "another chat's message and file",
        "a recorded exchange",
        "a long paste saved as a file",
        "an answer to a question",
        "an edited message",
    ];
    for (n, path) in paths.iter().enumerate() {
        for caught in [false, true] {
            // A made-up link, its key this row's alone.
            let key = format!("{:02x}{:02x}", n + 1, u8::from(caught) + 0xa0).repeat(32);
            let link =
                format!("https://share.dashlane.com/00000000-1111-2222-3333-444444444444#{key}");
            if !caught {
                uncaught::let_through(&link);
            }
            let mut h = harness();
            let keeper = Arc::new(Keeper::default());
            h.rt.set_link_keeper(keeper.clone());
            let sent = send_in(&mut h, path, &link).await;
            assert_eq!(found(&h, &sent, &key), !caught, "{path}, caught: {caught}");
            let kept = keeper.0.lock().unwrap();
            assert_eq!(kept.contains(&link), caught, "{path}: kept");
            // What stands in the link's place, and the line the chat reads about it.
            if caught && !sent.is_empty() && path != &"an answer to a question" {
                let told = sent.last().unwrap().to_string();
                assert!(told.contains(PLACEHOLDER), "{path}: {told}");
                if path != &"an edited message" {
                    assert!(told.contains(CHAT_LINE), "{path}: {told}");
                }
            }
        }
    }
}
