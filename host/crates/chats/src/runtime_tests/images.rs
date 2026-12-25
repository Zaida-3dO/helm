//! Pictures in messages, and the chats that make them.

use super::*;

/// An attached image rides the prompt as an image block; an image-only send is allowed.
#[tokio::test(start_paused = true)]
async fn attached_images_ride_the_prompt() {
    use base64::Engine as _;
    let mut h = harness();
    let chat = h.create().await;
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(10u32.to_be_bytes());
    png.extend(10u32.to_be_bytes());
    png.extend([8, 6, 0, 0, 0]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let put = h
        .call(
            "attachment_put",
            json!({"chatId": chat, "name": "shot.png", "mime": "image/png", "bytes": b64}),
        )
        .await
        .unwrap();
    let id = put["attachmentId"].as_str().unwrap().to_owned();
    // It waits in the chat's unstaged set until a send takes it.
    let staged = h
        .call("attachment_list", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(staged["images"][0]["id"], id.as_str());
    assert_eq!(staged["images"][0]["name"], "shot.png");
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": uuid::Uuid::new_v4().to_string(), "text": "",
               "action": "default", "draftRevision": 0, "attachments": [id.clone()]}),
    )
    .await
    .unwrap();
    // A waiting bubble shows the picture from the moment the send is accepted, and the image
    // has left the unstaged set.
    let page = h
        .call("transcript_page", json!({"chatId": chat}))
        .await
        .unwrap();
    assert_eq!(page["pending"][0]["images"][0]["id"], id.as_str());
    assert!(h
        .call("attachment_list", json!({"chatId": chat}))
        .await
        .unwrap()["images"]
        .as_array()
        .unwrap()
        .is_empty());
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["images"][0]["mimeType"], "image/png");
    assert_eq!(p["images"][0]["data"], b64.as_str());
    // The user's row carries the image for the bubble, and attachment_get serves it back to its
    // own chat only.
    let row = h.col("SELECT details FROM messages WHERE role = 'user'");
    let d: serde_json::Value = serde_json::from_str(&row[0]).unwrap();
    assert_eq!(d["images"][0]["id"], id.as_str());
    assert_eq!(d["images"][0]["name"], "shot.png");
    assert_eq!(d["images"][0]["width"], 10);
    let got = h
        .call(
            "attachment_get",
            json!({"chatId": chat, "attachmentId": id}),
        )
        .await
        .unwrap();
    assert_eq!(got["mime"], "image/png");
    assert_eq!(got["bytes"], b64.as_str());
    let foreign = h
        .call(
            "attachment_get",
            json!({"chatId": "another-chat", "attachmentId": id}),
        )
        .await
        .unwrap_err();
    assert_eq!(foreign.code, "not_found");
    // The worker's echo rewrites the row as complete; the image stays on it.
    echo(&w, p["submissionId"].as_str().unwrap()).await;
    h.until("the echoed row", |h| {
        h.col("SELECT status FROM messages WHERE role = 'user'") == ["complete"]
    })
    .await;
    let row = h.col("SELECT details FROM messages WHERE role = 'user'");
    let d: serde_json::Value = serde_json::from_str(&row[0]).unwrap();
    assert_eq!(d["images"][0]["id"], id.as_str());
    // A second send with the same attachment is refused and saves nothing.
    let again = h
        .call(
            "chat_send",
            json!({"chatId": chat, "submissionId": uuid::Uuid::new_v4().to_string(), "text": "x",
                   "action": "steer", "draftRevision": 0, "attachments": [id]}),
        )
        .await
        .unwrap_err();
    assert_eq!(again.code, "bad_args");
    assert_eq!(h.col("SELECT count(*) FROM submissions"), ["1"]);
}

/// A message sent while a turn runs has no row until the worker echoes it: the echo carries the
/// image for the bubble.
#[tokio::test(start_paused = true)]
async fn a_steer_with_an_image_gets_it_from_the_echo() {
    use base64::Engine as _;
    let mut h = harness();
    let (chat, _, mut w) = running_turn(&mut h).await;
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(12u32.to_be_bytes());
    png.extend(7u32.to_be_bytes());
    png.extend([8, 6, 0, 0, 0]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let put = h
        .call(
            "attachment_put",
            json!({"chatId": chat, "name": "late.png", "mime": "image/png", "bytes": b64}),
        )
        .await
        .unwrap();
    let id = put["attachmentId"].as_str().unwrap().to_owned();
    let sid = uuid::Uuid::new_v4().to_string();
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": sid, "text": "look", "action": "default",
               "draftRevision": 0, "attachments": [id]}),
    )
    .await
    .unwrap();
    let p = w.expect("prompt").await;
    assert_eq!(p["streamingBehavior"], "steer");
    let rows = "SELECT details FROM messages WHERE role = 'user' AND text = 'look'";
    assert!(h.col(rows).is_empty(), "no row until the echo");
    ack(&w, &p).await;
    echo(&w, &sid).await;
    h.until("the echoed row", |h| !h.col(rows).is_empty()).await;
    let d: serde_json::Value = serde_json::from_str(&h.col(rows)[0]).unwrap();
    assert_eq!(d["images"][0]["id"], id.as_str());
    assert_eq!(d["images"][0]["height"], 7);
}

/// The bubble's thumbnail is a small cached copy; the full image stays available.
#[tokio::test(start_paused = true)]
async fn a_bubble_thumbnail_is_small_and_cached() {
    use base64::Engine as _;
    let h = harness();
    let chat = h.create().await;
    let big = {
        let img = image::ImageBuffer::from_fn(1600, 1200, |x, y| {
            let n = x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503).rotate_left(7);
            image::Rgb([(n >> 3) as u8, (n >> 11) as u8, (n >> 19) as u8])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    };
    let put = h
        .call(
            "attachment_put",
            json!({"chatId": chat, "name": "big.png", "mime": "image/png",
                   "bytes": base64::engine::general_purpose::STANDARD.encode(&big)}),
        )
        .await
        .unwrap();
    let id = put["attachmentId"].as_str().unwrap().to_owned();
    let ask = |thumb: bool| json!({"chatId": chat, "attachmentId": id, "thumb": thumb});
    // Staged but not sent yet: its own chat already reads it in both forms, so a composer
    // reopening over a restart can show it again. A foreign chat cannot, sent or staged.
    let staged = h.call("attachment_get", ask(false)).await.unwrap();
    assert_eq!(staged["mime"], "image/png");
    assert_eq!(
        staged["bytes"],
        base64::engine::general_purpose::STANDARD
            .encode(&big)
            .as_str()
    );
    assert_eq!(
        h.call(
            "attachment_get",
            json!({"chatId": "another-chat", "attachmentId": id})
        )
        .await
        .unwrap_err()
        .code,
        "not_found"
    );
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": uuid::Uuid::new_v4().to_string(), "text": "see",
               "action": "default", "draftRevision": 0, "attachments": [id]}),
    )
    .await
    .unwrap();
    let thumb_file = h.rt.sh.cfg.profile_dir.join("thumbs").join(&id);
    assert!(!thumb_file.exists(), "made on the first request");
    let small = h.call("attachment_get", ask(true)).await.unwrap();
    assert_eq!(small["mime"], "image/jpeg");
    let small_bytes = base64::engine::general_purpose::STANDARD
        .decode(small["bytes"].as_str().unwrap())
        .unwrap();
    assert!(small_bytes.len() < big.len() / 4);
    assert_eq!(std::fs::read(&thumb_file).unwrap(), small_bytes, "cached");
    let again = h.call("attachment_get", ask(true)).await.unwrap();
    assert_eq!(again, small);
    // The full image is still the stored file.
    let full = h.call("attachment_get", ask(false)).await.unwrap();
    assert_eq!(full["mime"], "image/png");
    assert_eq!(
        full["bytes"],
        base64::engine::general_purpose::STANDARD
            .encode(&big)
            .as_str()
    );
    // Another chat gets neither.
    let foreign = json!({"chatId": "another-chat", "attachmentId": id, "thumb": true});
    assert_eq!(
        h.call("attachment_get", foreign).await.unwrap_err().code,
        "not_found"
    );
}

/// The image ids on a chat's user rows, read through the transcript op a reopened chat uses.
async fn user_image_ids(h: &H, chat: &str) -> Vec<String> {
    let page = h
        .call("transcript_page", json!({"chatId": chat}))
        .await
        .unwrap();
    page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .flat_map(|m| {
            m["details"]["images"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|i| i["id"].as_str().unwrap().to_owned())
        })
        .collect()
}

async fn image_bytes(h: &H, chat: &str, id: &str) -> Result<String, String> {
    h.call(
        "attachment_get",
        json!({"chatId": chat, "attachmentId": id}),
    )
    .await
    .map(|v| v["bytes"].as_str().unwrap().to_owned())
    .map_err(|e| e.code.to_string())
}

/// A chat reopened from its history still shows the images: the rows come back from the session log
/// with the images in them.
#[tokio::test(start_paused = true)]
async fn a_chat_rebuilt_from_its_log_still_has_its_images() {
    use base64::Engine as _;
    let mut h = harness();
    let chat = h.create().await;
    let (_w, id, png) = first_turn_with_image(&mut h, &chat).await;
    assert_eq!(user_image_ids(&h, &chat).await, std::slice::from_ref(&id));
    // Drop the projection and rebuild it from the log, as startup repair does.
    h.db.write(|tx| {
        tx.execute("DELETE FROM messages WHERE chat_id = ?1", [&chat])?;
        tx.execute("DELETE FROM entries WHERE chat_id = ?1", [&chat])
    })
    .unwrap();
    assert!(user_image_ids(&h, &chat).await.is_empty());
    crate::session_log::reconcile(
        &h.db,
        &h.profile.path("sessions"),
        &h.profile.path("artifacts"),
        &chat,
        99,
    )
    .unwrap();
    assert_eq!(user_image_ids(&h, &chat).await, std::slice::from_ref(&id));
    assert_eq!(
        image_bytes(&h, &chat, &id).await.unwrap(),
        base64::engine::general_purpose::STANDARD.encode(&png)
    );
}

/// A fork, whole or cut at a reply, shows the images sent in its copied history, and keeps them
/// when the source chat is deleted.
#[tokio::test(start_paused = true)]
async fn forked_chats_have_their_own_copies_of_the_images() {
    use base64::Engine as _;
    let mut h = harness();
    let chat = h.create().await;
    let (w, id, png) = first_turn_with_image(&mut h, &chat).await;
    let want = base64::engine::general_purpose::STANDARD.encode(&png);
    // A picture a tool returned is a copy-carried image too.
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "tool_execution_start", "toolCallId": "tcp", "toolName": "Shot", "args": {}, "stoppable": false}))
        .await;
    w.emit(json!({"type": "tool_execution_end", "toolCallId": "tcp", "toolName": "Shot",
                  "result": {"text": "", "images": [{"mimeType": "image/png", "data": want}]}, "isError": false}))
        .await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("tool picture", |h| {
        h.col(&format!(
            "SELECT json_array_length(details, '$.images') FROM messages WHERE chat_id = '{chat}' AND source_key = 't:tcp'"
        )) == ["1"]
    })
    .await;
    h.until("idle again", |h| h.status(&chat) == "idle").await;
    let tool_picture = h.col(&format!(
        "SELECT json_extract(details, '$.images[0].id') FROM messages WHERE chat_id = '{chat}' AND source_key = 't:tcp'"
    ))[0]
        .clone();
    let reply: i64 = h.col(&format!(
        "SELECT id FROM messages WHERE chat_id = '{chat}' AND role = 'assistant'"
    ))[0]
        .parse()
        .unwrap();
    let whole = h
        .call(
            "chat_fork",
            json!({"chatId": chat, "forkId": uuid::Uuid::new_v4().to_string()}),
        )
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cut = h
        .call(
            "chat_fork",
            json!({"chatId": chat, "forkId": uuid::Uuid::new_v4().to_string(), "messageId": reply}),
        )
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let kept = h.col(&format!(
        "SELECT json_extract(details, '$.images[0].id') FROM messages WHERE chat_id = '{whole}' AND source_key = 't:tcp'"
    ));
    assert_eq!(kept.len(), 1, "the whole fork shows the tool's picture");
    assert_ne!(kept[0], tool_picture, "it is the fork's own copy");
    assert_eq!(image_bytes(&h, &whole, &kept[0]).await.unwrap(), want);
    let mut copies = Vec::new();
    for fork in [&whole, &cut] {
        let ids = user_image_ids(&h, fork).await;
        assert_eq!(ids.len(), 1, "{fork} shows the image");
        assert_ne!(ids[0], id, "it is the fork's own copy");
        assert_eq!(image_bytes(&h, fork, &ids[0]).await.unwrap(), want);
        // The thumbnail path serves it too.
        let t = h
            .call(
                "attachment_get",
                json!({"chatId": fork, "attachmentId": ids[0], "thumb": true}),
            )
            .await
            .unwrap();
        assert_eq!(t["bytes"], want.as_str());
        // A copy is the fork's alone.
        assert_eq!(
            image_bytes(&h, &chat, &ids[0]).await,
            Err("not_found".into())
        );
        assert_eq!(image_bytes(&h, fork, &id).await, Err("not_found".into()));
        copies.push(ids[0].clone());
    }
    assert_eq!(image_bytes(&h, &chat, &id).await.unwrap(), want);
    // The fork's log names the copy, so it survives a rebuild from the log.
    let log = std::fs::read_to_string(crate::session_log::log_path(
        &h.profile.path("sessions"),
        &whole,
    ))
    .unwrap();
    assert!(log.contains(&copies[0]) && !log.contains(&id));
    // Deleting the source leaves the forks' images.
    h.call("chat_archive", json!({"chatId": chat}))
        .await
        .unwrap();
    h.call("chat_delete", json!({"chatId": chat}))
        .await
        .unwrap();
    crate::delete::run_cleanup(&h.db, &h.profile.path(""));
    assert!(!h.profile.path("attachments").join(&id).exists());
    for (fork, copy) in [(&whole, &copies[0]), (&cut, &copies[1])] {
        assert_eq!(image_bytes(&h, fork, copy).await.unwrap(), want);
    }
    // A fork of a fork carries them on.
    let again = h
        .call(
            "chat_fork",
            json!({"chatId": whole, "forkId": uuid::Uuid::new_v4().to_string()}),
        )
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ids = user_image_ids(&h, &again).await;
    assert_eq!(image_bytes(&h, &again, &ids[0]).await.unwrap(), want);
}

/// An edited message sent again keeps its images: the new bubble shows them and they ride the
/// prompt; the old message keeps its own.
#[tokio::test(start_paused = true)]
async fn an_edited_message_keeps_its_images() {
    use base64::Engine as _;
    let mut h = harness();
    let chat = h.create().await;
    let (mut w, id, png) = first_turn_with_image(&mut h, &chat).await;
    let want = base64::engine::general_purpose::STANDARD.encode(&png);
    let first = user_row(&h, &chat, "first");
    let o = h
        .call(
            "message_edit_open",
            json!({"chatId": chat, "messageId": first}),
        )
        .await
        .unwrap();
    let sid = uuid::Uuid::new_v4().to_string();
    h.call(
        "message_resend",
        json!({"chatId": chat, "messageId": first, "revision": o["revision"],
               "submissionId": sid, "text": "first, edited"}),
    )
    .await
    .unwrap();
    w.expect("shutdown").await;
    w.exit().await;
    let mut w2 = h.worker().await;
    w2.ready().await;
    let p = w2.expect("prompt").await;
    assert_eq!(p["text"], "first, edited");
    assert_eq!(p["images"][0]["mimeType"], "image/png");
    assert_eq!(p["images"][0]["data"], want.as_str());
    ack(&w2, &p).await;
    echo(&w2, &sid).await;
    h.until("the edited row", |h| {
        h.col(&format!(
            "SELECT status FROM messages WHERE chat_id = '{chat}' AND text = 'first, edited'"
        )) == ["complete"]
    })
    .await;
    let ids = user_image_ids(&h, &chat).await;
    assert_eq!(ids.len(), 1, "one active user message with one image");
    assert_ne!(ids[0], id, "the new message has its own copy");
    assert_eq!(image_bytes(&h, &chat, &ids[0]).await.unwrap(), want);
    // The first version still has its image (inactive, so out of the transcript).
    assert_eq!(image_bytes(&h, &chat, &id).await.unwrap(), want);
}

/// Stage a reply in `chat` to a message another chat holds: the reference's id and its target.
async fn reply_ref(h: &H, chat: &str) -> (String, String) {
    let other = h.create().await;
    let row: i64 =
        h.db.write(|tx| {
            tx.execute(
                "INSERT INTO messages(chat_id, source_key, role, text, timestamp)
                 VALUES (?1, 'a:said', 'assistant', 'Use the blue one.', 1)",
                [&other],
            )?;
            Ok::<_, rusqlite::Error>(tx.last_insert_rowid())
        })
        .unwrap();
    let link = crate::tools::chat_link(&other, Some(row));
    let r = h
        .call(
            "attachment_ref",
            json!({"chatId": chat, "kind": "message", "target": link}),
        )
        .await
        .unwrap();
    assert_eq!(r["kind"], "message");
    (r["attachmentId"].as_str().unwrap().to_owned(), link)
}

/// An edited message sent again keeps its files, folders and chat references too: the agent
/// hears about them again, and the new bubble shows the chips.
#[tokio::test(start_paused = true)]
async fn an_edited_message_keeps_its_references_too() {
    let mut h = harness();
    let chat = h.create().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.md");
    std::fs::write(&file, "x").unwrap();
    let r = h
        .call(
            "attachment_ref",
            json!({"chatId": chat, "kind": "path", "target": file.to_string_lossy()}),
        )
        .await
        .unwrap();
    let ref_id = r["attachmentId"].as_str().unwrap().to_owned();
    let (reply_id, reply_link) = reply_ref(&h, &chat).await;
    let sid1 = uuid::Uuid::new_v4().to_string();
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": sid1, "text": "first", "action": "default",
               "draftRevision": 0, "attachments": [ref_id, reply_id]}),
    )
    .await
    .unwrap();
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert!(
        p["context"]
            .as_str()
            .unwrap()
            .contains(&format!("- file `notes.md`: {}", file.to_string_lossy())),
        "the reference rides the first prompt"
    );
    ack(&w, &p).await;
    echo(&w, &sid1).await;
    h.until("the first row", |h| {
        h.col(&format!(
            "SELECT status FROM messages WHERE chat_id = '{chat}' AND role = 'user'"
        )) == ["complete"]
    })
    .await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    let first = user_row(&h, &chat, "first");
    let o = h
        .call(
            "message_edit_open",
            json!({"chatId": chat, "messageId": first}),
        )
        .await
        .unwrap();
    let sid2 = uuid::Uuid::new_v4().to_string();
    h.call(
        "message_resend",
        json!({"chatId": chat, "messageId": first, "revision": o["revision"],
               "submissionId": sid2, "text": "first, edited"}),
    )
    .await
    .unwrap();
    w.expect("shutdown").await;
    w.exit().await;
    let mut w2 = h.worker().await;
    w2.ready().await;
    let p2 = w2.expect("prompt").await;
    assert_eq!(p2["text"], "first, edited");
    assert!(
        p2["context"]
            .as_str()
            .unwrap_or_default()
            .contains(&format!("- file `notes.md`: {}", file.to_string_lossy())),
        "the carried reference rides the new prompt"
    );
    assert!(
        p2["context"]
            .as_str()
            .unwrap()
            .contains("> Use the blue one."),
        "and so does the quote of the message it replied to"
    );
    ack(&w2, &p2).await;
    echo(&w2, &sid2).await;
    h.until("the edited row", |h| {
        h.col(&format!(
            "SELECT status FROM messages WHERE chat_id = '{chat}' AND text = 'first, edited'"
        )) == ["complete"]
    })
    .await;
    assert_eq!(
        user_refs(&h, &chat).await,
        json!([{"kind": "file", "name": "notes.md", "target": file.to_string_lossy()},
               {"kind": "message", "name": "Use the blue one.", "target": reply_link}]),
        "the new bubble shows the carried references"
    );
    assert_eq!(
        h.col("SELECT count(*) FROM chat_attachment_refs WHERE submission_id IS NOT NULL"),
        ["4"],
        "the old message keeps its own references and the new one has its own"
    );
}

/// A recovered draft can carry its message's pictures and files again: the sent message keeps
/// its own, and new copies wait in the unstaged set for the next send.
#[tokio::test(start_paused = true)]
async fn a_recovered_draft_gets_fresh_copies_of_its_attachments() {
    use base64::Engine as _;
    let mut h = harness();
    let chat = h.create().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.md");
    std::fs::write(&file, "x").unwrap();
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(10u32.to_be_bytes());
    png.extend(10u32.to_be_bytes());
    png.extend([8, 6, 0, 0, 0]);
    let want = base64::engine::general_purpose::STANDARD.encode(&png);
    let put = h
        .call(
            "attachment_put",
            json!({"chatId": chat, "name": "shot.png", "mime": "image/png", "bytes": want.clone()}),
        )
        .await
        .unwrap();
    let img = put["attachmentId"].as_str().unwrap().to_owned();
    let rf = h
        .call(
            "attachment_ref",
            json!({"chatId": chat, "kind": "path", "target": file.to_string_lossy()}),
        )
        .await
        .unwrap();
    let path_ref = rf["attachmentId"].as_str().unwrap().to_owned();
    let (reply_id, reply_link) = reply_ref(&h, &chat).await;
    let sid1 = uuid::Uuid::new_v4().to_string();
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": sid1, "text": "first", "action": "default",
               "draftRevision": 0, "attachments": [img.clone(), path_ref, reply_id]}),
    )
    .await
    .unwrap();
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    ack(&w, &p).await;
    echo(&w, &sid1).await;
    h.until("the first row", |h| {
        h.col(&format!(
            "SELECT status FROM messages WHERE chat_id = '{chat}' AND role = 'user'"
        )) == ["complete"]
    })
    .await;
    w.emit(json!({"type": "agent_start"})).await;
    w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
        .await;
    h.until("idle", |h| h.status(&chat) == "idle").await;
    let first = user_row(&h, &chat, "first");
    let r = h
        .call(
            "attachment_recover",
            json!({"chatId": chat, "messageId": first}),
        )
        .await
        .unwrap();
    assert_eq!(
        (r["images"].as_i64(), r["refs"].as_i64()),
        (Some(1), Some(2))
    );
    // Asking again copies the picture once more but not the file: an unstaged reference to
    // the same target already waits.
    let r = h
        .call(
            "attachment_recover",
            json!({"chatId": chat, "messageId": first}),
        )
        .await
        .unwrap();
    assert_eq!(
        (r["images"].as_i64(), r["refs"].as_i64()),
        (Some(1), Some(0))
    );
    let list = h
        .call("attachment_list", json!({"chatId": chat}))
        .await
        .unwrap();
    let copies: Vec<String> = list["images"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        copies.len(),
        2,
        "two fresh copies, the sent one is not in the pool"
    );
    assert!(!copies.contains(&img));
    assert_eq!(
        list["refs"].as_array().unwrap().len(),
        2,
        "one unstaged reference to each target"
    );
    assert_eq!(list["refs"][1]["target"], reply_link);
    assert_eq!(
        list["refs"][0]["target"],
        file.to_string_lossy().to_string()
    );
    // The copies ride a new send: the prompt carries the picture bytes and names the file.
    let sid2 = uuid::Uuid::new_v4().to_string();
    let copy_ref = list["refs"][0]["id"].as_str().unwrap().to_owned();
    let copy_reply = list["refs"][1]["id"].as_str().unwrap().to_owned();
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": sid2, "text": "again", "action": "default",
               "draftRevision": 0, "attachments": [copies[0].clone(), copies[1].clone(), copy_ref, copy_reply]}),
    )
    .await
    .unwrap();
    // The chat's worker is still up: the prompt goes straight to it.
    let p2 = w.expect("prompt").await;
    assert_eq!(p2["images"].as_array().unwrap().len(), 2);
    assert_eq!(p2["images"][0]["data"], want.as_str());
    assert!(
        p2["context"]
            .as_str()
            .unwrap()
            .contains(&format!("- file `notes.md`: {}", file.to_string_lossy())),
        "the copied reference rides the prompt"
    );
    assert!(
        p2["context"]
            .as_str()
            .unwrap()
            .contains("> Use the blue one."),
        "and so does the quote of the message it replied to"
    );
    ack(&w, &p2).await;
    echo(&w, &sid2).await;
    h.until("the second row", |h| {
        h.col(&format!(
            "SELECT status FROM messages WHERE chat_id = '{chat}' AND text = 'again'"
        )) == ["complete"]
    })
    .await;
    let d: serde_json::Value = serde_json::from_str(
        &h.col(&format!(
            "SELECT details FROM messages WHERE chat_id = '{chat}' AND text = 'again'"
        ))[0],
    )
    .unwrap();
    assert_eq!(
        d["images"].as_array().unwrap().len(),
        2,
        "the new bubble shows the copies"
    );
    assert_eq!(d["refs"][0]["name"], "notes.md");
    let list = h
        .call("attachment_list", json!({"chatId": chat}))
        .await
        .unwrap();
    assert!(
        list["images"].as_array().unwrap().is_empty()
            && list["refs"].as_array().unwrap().is_empty()
    );
    // The sent message keeps reading its own image, and a message that is not there is refused.
    assert_eq!(image_bytes(&h, &chat, &img).await.unwrap(), want);
    assert_eq!(
        h.call(
            "attachment_recover",
            json!({"chatId": chat, "messageId": 999999})
        )
        .await
        .unwrap_err()
        .code,
        "not_found"
    );
}

fn attachment_files(h: &H) -> usize {
    std::fs::read_dir(h.profile.path("attachments"))
        .map(|d| d.count())
        .unwrap_or(0)
}

/// A fork whose source image vanishes after it was checked fails cleanly: no fork chat, no log, no
/// copied file, and no log naming a copy that has no row.
#[tokio::test(start_paused = true)]
async fn a_fork_fails_cleanly_when_a_source_image_vanishes() {
    let mut h = harness();
    let chat = h.create().await;
    let (_w, _id, _png) = first_turn_with_image(&mut h, &chat).await;
    let files = attachment_files(&h);
    let chats = h.col("SELECT id FROM chats");
    let fork_id = uuid::Uuid::new_v4().to_string();
    let refused = crate::fork::fork(
        &h.db,
        &h.profile.path(""),
        &crate::fork::ForkRequest {
            source: &chat,
            fork_id: &fork_id,
            message_id: None,
            side: false,
            excerpt: None,
        },
        // Runs at the start of the fork's transaction: the image row goes away just before it is
        // copied.
        &|tx, _| {
            tx.execute("DELETE FROM chat_attachments", [])?;
            Ok(false)
        },
    )
    .map(|f| f.chat_id)
    .unwrap_err();
    assert!(
        refused.message.contains("no longer available"),
        "{refused:?}"
    );
    assert_eq!(h.col("SELECT id FROM chats"), chats, "no fork chat");
    assert!(h.col("SELECT fork_id FROM chat_forks").is_empty());
    assert_eq!(attachment_files(&h), files, "the copied file was removed");
    let logs = std::fs::read_dir(h.profile.path("sessions"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".jsonl")
        })
        .count();
    assert_eq!(logs, 1, "only the source's log remains");
}

/// An edit that fails after its images were linked leaves no stray file behind.
#[tokio::test(start_paused = true)]
async fn a_failed_edit_leaves_no_stray_image_file() {
    let mut h = harness();
    let chat = h.create().await;
    let (_w, _id, _png) = first_turn_with_image(&mut h, &chat).await;
    let first = user_row(&h, &chat, "first");
    let o = crate::edit::open(&h.db, &chat, first).unwrap();
    let files = attachment_files(&h);
    // Make the staging's last insert fail, after the images were copied.
    h.db.write(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER no_pending_edits BEFORE INSERT ON pending_edits
             BEGIN SELECT RAISE(ABORT, 'refused for the test'); END;",
        )
    })
    .unwrap();
    let sid = uuid::Uuid::new_v4().to_string();
    let err = crate::edit::stage(
        &h.db,
        &h.profile.path("sessions"),
        &h.profile.path("attachments"),
        &crate::types::MessageResendArgs {
            chat_id: chat.clone(),
            message_id: first,
            revision: o.revision,
            submission_id: sid.clone(),
            text: "first, edited".into(),
        },
    )
    .unwrap_err();
    assert!(err.message.contains("refused for the test"), "{err:?}");
    assert_eq!(attachment_files(&h), files, "the linked copy was removed");
    assert!(h
        .col(&format!("SELECT id FROM submissions WHERE id = '{sid}'"))
        .is_empty());
    assert_eq!(
        h.col("SELECT count(*) FROM chat_attachments"),
        ["1"],
        "and no row was kept"
    );
}

/// The image generation service for the picture-chat test: it records each prompt and count,
/// reports the round's plan, saves a real one-pixel PNG for every picture and reports each as it
/// lands (with a preview frame of the first), and fails with a set sentence when told to, after
/// `part` pictures when that is set.
struct FakePictures {
    dir: std::path::PathBuf,
    prompts: Mutex<Vec<String>>,
    counts: Mutex<Vec<u32>>,
    fail: Mutex<Option<String>>,
    part: Mutex<Option<usize>>,
    /// Holds the next picture until released (or five seconds pass).
    gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// How many times Helm's ComfyUI was asked to stop.
    evicts: std::sync::atomic::AtomicUsize,
    /// Each round's starting picture: its file, kept seed, denoise and whether it was attached.
    starts: Mutex<Vec<Option<PictureStartSeen>>>,
}

type PictureStartSeen = (std::path::PathBuf, Option<u64>, f64, bool);

impl crate::pictures::Pictures for FakePictures {
    fn catalogue(&self) -> Vec<crate::types::ImageModelInfo> {
        vec![crate::types::ImageModelInfo {
            id: "image/ming".into(),
            name: "Ming-Image 0.2".into(),
            status: crate::types::ImageStatus::Running,
            best_for: "Makes pictures from a description".into(),
        }]
    }

    fn check(&self, model: &str) -> Result<(), String> {
        if model == "ming" {
            Ok(())
        } else {
            Err(format!("There is no image model called {model}."))
        }
    }

    fn make(
        &self,
        ask: crate::pictures::PictureAsk<'_>,
        _stop: &AtomicBool,
        events: &dyn crate::pictures::PictureEvents,
    ) -> Result<crate::pictures::PictureMade, String> {
        events.note("Starting ComfyUI…");
        let n = {
            let mut p = self.prompts.lock().unwrap();
            p.push(ask.prompt.to_owned());
            p.len()
        };
        self.counts.lock().unwrap().push(ask.count);
        self.starts.lock().unwrap().push(
            ask.start
                .map(|s| (s.file.to_path_buf(), s.seed, s.denoise, s.attached)),
        );
        let gate = self.gate.lock().unwrap().take();
        if let Some(g) = gate {
            let _ = g.recv_timeout(Duration::from_secs(5));
        }
        let fail = self.fail.lock().unwrap().clone();
        let part = *self.part.lock().unwrap();
        if let (Some(why), None) = (&fail, part) {
            return Err(why.clone());
        }
        const PNG: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let title = format!("Ming-Image 0.2: {}", ask.prompt.trim());
        events.planned(&crate::pictures::PicturePlan {
            title: title.clone(),
            prompt: ask.prompt.trim().to_owned(),
            seeds: (1..=u64::from(ask.count)).collect(),
            width: 1024,
            height: 1024,
            started: ask.start.is_some(),
        });
        let mut pictures = Vec::new();
        for i in 0..ask.count as usize {
            if part == Some(i) {
                return Err(fail.unwrap_or_default());
            }
            let path = self.dir.join(match i {
                0 => format!("picture-{n}.png"),
                _ => format!("picture-{n}-{i}.png"),
            });
            std::fs::write(&path, PNG).map_err(|e| e.to_string())?;
            if i == 0 {
                events.preview(0, "image/png", PNG);
            }
            events.landed(i, &path);
            pictures.push(path);
        }
        Ok(crate::pictures::PictureMade {
            title,
            pictures,
            note: None,
        })
    }

    fn evict(&self) {
        self.evicts.fetch_add(1, Ordering::SeqCst);
    }
}

/// A picture chat end to end: the picker lists the image model, a chat is made on it, each
/// message goes to the image model word for word with no worker ever starting, the reply is a
/// gallery row (or a plain sentence when the picture fails), and a switch to a text model hands
/// the earlier rounds to the text model's first prompt. A text chat that has started can never
/// become a picture chat; one that has not, can.
#[tokio::test(start_paused = true)]
async fn a_picture_chat_makes_pictures_on_the_host_and_hands_over_to_text() {
    let pics = tempfile::tempdir().unwrap();
    let fake = Arc::new(FakePictures {
        dir: pics.path().to_path_buf(),
        prompts: Mutex::new(Vec::new()),
        counts: Mutex::new(Vec::new()),
        fail: Mutex::new(None),
        part: Mutex::new(None),
        gate: Mutex::new(None),
        evicts: std::sync::atomic::AtomicUsize::new(0),
        starts: Mutex::new(Vec::new()),
    });
    let seam = crate::pictures::PictureSeam(fake.clone());
    let mut h = harness_with_services(limits(), |s| s.insert(Arc::new(seam)));
    h.rt.attach_host(crate::hostcalls::HostSeam {
        ctx: h.api.ctx().clone(),
        tools: Arc::new(helm_hosttools::HostTools::new(Arc::new(
            helm_hosttools::HostToolRegistry::new(),
        ))),
        lines: Arc::new(helm_hosttools::WorkerLines::new()),
    });
    let cwd = h.work.to_string_lossy().into_owned();

    let cat = h
        .call("model_catalogue", json!({"harness": "claude"}))
        .await
        .unwrap();
    assert_eq!(
        cat["images"],
        json!([{"id": "image/ming", "name": "Ming-Image 0.2", "status": "running",
                "bestFor": "Makes pictures from a description"}])
    );
    let e = h
        .call("chat_create", json!({"cwd": cwd, "model": "image/flux"}))
        .await
        .unwrap_err();
    assert!(
        e.message.contains("no image model called flux"),
        "{}",
        e.message
    );
    let made = h
        .call("chat_create", json!({"cwd": cwd, "model": "image/ming"}))
        .await
        .unwrap();
    let chat = made["id"].as_str().unwrap().to_owned();
    assert_eq!(made["model"], "image/ming");

    // How many pictures a message makes: 4 to begin with, 1 to 6, kept per chat.
    async fn count(h: &H, chat: &str) -> Value {
        h.call("picture_count_get", json!({"chatId": chat}))
            .await
            .unwrap()
    }
    assert_eq!(
        count(&h, &chat).await,
        json!({"count": 4, "min": 1, "max": 6, "reference": null})
    );
    for bad in [json!(0), json!(7), json!("2")] {
        let e = h
            .call("picture_count_set", json!({"chatId": chat, "count": bad}))
            .await
            .unwrap_err();
        assert_eq!(e.code, "bad_args", "{bad}");
    }
    let e = h
        .call(
            "picture_count_set",
            json!({"chatId": "no-such-chat", "count": 2}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, "not_found");
    assert_eq!(
        h.call("picture_count_set", json!({"chatId": chat, "count": 2}))
            .await
            .unwrap()["count"],
        2
    );

    // Typing in a picture chat starts no worker (checked below, once the turn has ended).
    h.rt.prewarm(&chat);
    // A message becomes a round of pictures: the words as sent, one gallery row that fills
    // picture by picture, the turn finished.
    let words = "  A red fox, in snow!  ";
    let (sid, _) = h.send(&chat, words, "default").await;
    let gallery_rows = |h: &H| {
        h.col(&format!(
            "SELECT text FROM messages WHERE chat_id = '{chat}' AND role = 'toolResult' ORDER BY id"
        ))
    };
    h.until("the gallery row", |h| !gallery_rows(h).is_empty())
        .await;
    h.until("the turn ends", |h| h.status(&chat) == "idle")
        .await;
    assert_eq!(*fake.prompts.lock().unwrap(), [words]);
    assert_eq!(*fake.counts.lock().unwrap(), [2]);
    assert_eq!(h.state(&sid), "complete");
    let g: Value = serde_json::from_str(&gallery_rows(&h)[0]).unwrap();
    assert_eq!(g["count"], 2);
    let picture_of = |h: &H| -> Vec<Value> {
        h.col(&format!(
            "SELECT json_extract(details, '$.picture') FROM messages
             WHERE chat_id = '{chat}' AND role = 'toolResult' ORDER BY id"
        ))
        .iter()
        .map(|p| serde_json::from_str(p).unwrap())
        .collect()
    };
    let p = picture_of(&h).remove(0);
    let first = pics
        .path()
        .join("picture-1.png")
        .to_string_lossy()
        .into_owned();
    let second = pics
        .path()
        .join("picture-1-1.png")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        p,
        json!({
            "prompt": "A red fox, in snow!", "count": 2, "size": {"width": 1024, "height": 1024},
            "seeds": [1, 2], "files": [first, second], "state": "done",
            "slots": [
                {"index": 0, "seed": 1, "state": "ready", "file": first},
                {"index": 1, "seed": 2, "state": "ready", "file": second},
            ],
        })
    );
    // The row was sent to the window as it filled: no picture yet, one, both, then done.
    let sent: Vec<(usize, String)> = h
        .events("message")
        .iter()
        .flat_map(|e| e["rows"].as_array().cloned().unwrap_or_default())
        .filter(|r| r["role"] == "toolResult")
        .map(|r| {
            let d = &r["details"];
            (
                d["picture"]["files"].as_array().map_or(0, Vec::len),
                d["picture"]["state"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    assert_eq!(
        sent,
        [
            (0, "making".to_owned()),
            (1, "making".to_owned()),
            (2, "making".to_owned()),
            (2, "done".to_owned())
        ]
    );
    // The first picture's preview frame went out as a passing event, never a row.
    let previews = h.events("picturePreview");
    assert_eq!(previews.len(), 1);
    assert_eq!(
        (
            previews[0]["galleryId"].clone(),
            previews[0]["index"].clone(),
            previews[0]["mime"].clone()
        ),
        (g["galleryId"].clone(), json!(0), json!("image/png"))
    );
    // Each picture's caption is the prompt; seed and size stay in the row's details.
    assert_eq!(
        h.col(&format!(
            "SELECT caption FROM shown_images WHERE chat_id = '{chat}' ORDER BY idx"
        )),
        ["A red fox, in snow!", "A red fox, in snow!"]
    );
    let shown = h
        .call(
            "shown_gallery_get",
            json!({"chatId": chat, "galleryId": g["galleryId"]}),
        )
        .await
        .unwrap();
    assert_eq!(
        (
            shown["count"].clone(),
            shown["images"].as_array().unwrap().len()
        ),
        (json!(2), 2)
    );
    // The chat keeps its count, and a new picture chat starts with the last count used.
    assert_eq!(count(&h, &chat).await["count"], 2);
    let other = h
        .call("chat_create", json!({"cwd": cwd, "model": "image/ming"}))
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(count(&h, &other).await["count"], 2);
    h.call("picture_count_set", json!({"chatId": other, "count": 3}))
        .await
        .unwrap();
    assert_eq!(count(&h, &chat).await["count"], 2, "its own count stays");
    // Before a chat exists the count is the last one used, read and set without a chat.
    async fn last(h: &H) -> Value {
        h.call("picture_count_get", json!({})).await.unwrap()
    }
    assert_eq!(last(&h).await["count"], 3);
    assert_eq!(
        h.call("picture_count_set", json!({"count": 5}))
            .await
            .unwrap(),
        json!({"count": 5, "min": 1, "max": 6, "reference": null})
    );
    assert_eq!(last(&h).await["count"], 5);
    assert_eq!(count(&h, &other).await["count"], 3, "a chat keeps its own");
    let fresh = h
        .call("chat_create", json!({"cwd": cwd, "model": "image/ming"}))
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        count(&h, &fresh).await["count"],
        5,
        "a new chat starts with it"
    );
    let e = h
        .call("picture_count_set", json!({"count": 9}))
        .await
        .unwrap_err();
    assert_eq!(e.code, "bad_args");
    assert_eq!(
        h.col(&format!(
            "SELECT tool_name || '|' || title FROM messages m JOIN shown_galleries s
             ON s.chat_id = m.chat_id AND m.role = 'toolResult' AND json_valid(m.text)
             AND s.id = json_extract(m.text, '$.galleryId')
             WHERE m.chat_id = '{chat}'"
        )),
        ["mcp__helm__app_show_images|Ming-Image 0.2: A red fox, in snow!"]
    );
    assert_eq!(
        h.col(&format!(
            "SELECT text FROM messages WHERE chat_id = '{chat}' AND role = 'user'"
        )),
        [words]
    );
    assert!(
        h.workers.try_recv().is_err(),
        "no worker starts for a picture chat, not even from typing"
    );
    // Its title is the prompt's first line, and no naming helper is started for it.
    assert_eq!(
        h.col(&format!(
            "SELECT c.title || '|' || COALESCE(t.job, '') FROM chats c
             LEFT JOIN chat_titles t ON t.chat_id = c.id WHERE c.id = '{chat}'"
        )),
        ["A red fox, in snow!|"]
    );

    // A follow-up builds on the last round. The prompt helper reads the last prompt and the new
    // words: "edit" makes the full new prompt and starts from the last round's first picture
    // (its seed kept for a model that cannot start from one), recorded in the row's details.
    let gallery = g["galleryId"].as_str().unwrap().to_owned();
    let start_of = |n: usize| fake.starts.lock().unwrap()[n].clone();
    let last_prompt = || fake.prompts.lock().unwrap().last().cloned().unwrap();
    async fn round(h: &H, chat: &str, text: &str) {
        let (sid, _) = h.send(chat, text, "default").await;
        h.until("the round", |h| h.state(&sid) == "complete").await;
        h.until("the turn ends", |h| h.status(chat) == "idle").await;
    }
    *h.spawner.picture_prompt.lock().unwrap() =
        Ok(json!({"prompt": "A red fox in snow, at night", "mode": "edit"}));
    round(&h, &chat, "now at night").await;
    assert_eq!(last_prompt(), "A red fox in snow, at night");
    let edit = crate::pictures::EDIT_DENOISE;
    assert_eq!(
        start_of(1),
        Some((first.clone().into(), Some(1), edit, false))
    );
    assert_eq!(
        h.spawner
            .picture_prompt_jobs
            .lock()
            .unwrap()
            .last()
            .unwrap()["picture"],
        json!({"previous": "A red fox, in snow!", "message": "now at night", "picked": false})
    );
    assert_eq!(
        picture_of(&h).last().unwrap()["start"],
        json!({"file": first, "galleryId": gallery, "index": 0})
    );
    // "new": a different picture, from the words alone.
    *h.spawner.picture_prompt.lock().unwrap() =
        Ok(json!({"prompt": "a cat on the moon", "mode": "new"}));
    round(&h, &chat, "a cat on the moon instead").await;
    assert_eq!(
        (last_prompt(), start_of(2)),
        ("a cat on the moon".to_owned(), None)
    );
    assert_eq!(picture_of(&h).last().unwrap().get("start"), None);
    // No helper (or one too slow): the last prompt and the new words joined, building on the last
    // picture.
    *h.spawner.picture_prompt.lock().unwrap() = Err("timed out".into());
    round(&h, &chat, "with a hat").await;
    assert_eq!(last_prompt(), "a cat on the moon, with a hat");
    let cat = pics.path().join("picture-3.png");
    assert_eq!(start_of(3), Some((cat, Some(1), edit, false)));

    // "Edit this": the next round starts from the picked picture and builds on its round's prompt;
    // the composer can read the pick, and one round uses it up.
    let pick = h
        .call(
            "picture_pick_reference",
            json!({"chatId": chat, "galleryId": gallery, "index": 1}),
        )
        .await
        .unwrap();
    assert_eq!(
        pick,
        json!({"chatId": chat, "galleryId": gallery, "index": 1})
    );
    assert_eq!(
        count(&h, &chat).await["reference"],
        json!({"galleryId": gallery, "index": 1})
    );
    for (args, code) in [
        (
            json!({"chatId": chat, "galleryId": gallery, "index": 5}),
            "not_found",
        ),
        (
            json!({"chatId": chat, "galleryId": "nope", "index": 0}),
            "not_found",
        ),
        (json!({"chatId": chat, "index": 0}), "bad_args"),
        (
            json!({"chatId": "no-such-chat", "galleryId": gallery, "index": 0}),
            "not_found",
        ),
    ] {
        let e = h
            .call("picture_pick_reference", args.clone())
            .await
            .unwrap_err();
        assert_eq!(e.code, code, "{args}");
    }
    round(&h, &chat, "make it smaller").await;
    assert_eq!(last_prompt(), "A red fox, in snow! make it smaller");
    assert_eq!(
        start_of(4),
        Some((second.clone().into(), Some(2), edit, false))
    );
    assert_eq!(
        h.spawner
            .picture_prompt_jobs
            .lock()
            .unwrap()
            .last()
            .unwrap()["picture"]["picked"],
        true
    );
    assert_eq!(count(&h, &chat).await["reference"], Value::Null);
    // A pick can be cleared.
    h.call(
        "picture_pick_reference",
        json!({"chatId": chat, "galleryId": gallery, "index": 0}),
    )
    .await
    .unwrap();
    assert_eq!(
        h.call(
            "picture_pick_reference",
            json!({"chatId": chat, "galleryId": gallery, "index": null}),
        )
        .await
        .unwrap(),
        json!({"chatId": chat, "galleryId": null, "index": null})
    );
    assert_eq!(count(&h, &chat).await["reference"], Value::Null);

    // "More like this": a round starts at once, shown as the person's "More like this", with that
    // picture's prompt, new seeds and a light start from the picture; no helper is asked.
    let jobs = h.spawner.picture_prompt_jobs.lock().unwrap().len();
    let v = h
        .call(
            "picture_variations",
            json!({"chatId": chat, "galleryId": gallery, "index": 0}),
        )
        .await
        .unwrap();
    let vsid = v["submissionId"].as_str().unwrap().to_owned();
    h.until("the variation round", |h| h.state(&vsid) == "complete")
        .await;
    h.until("the turn ends", |h| h.status(&chat) == "idle")
        .await;
    assert_eq!(last_prompt(), "A red fox, in snow!");
    assert_eq!(
        start_of(5),
        Some((
            first.clone().into(),
            None,
            crate::pictures::VARIATION_DENOISE,
            false
        ))
    );
    assert_eq!(h.spawner.picture_prompt_jobs.lock().unwrap().len(), jobs);
    assert_eq!(
        h.col(&format!(
            "SELECT text FROM messages WHERE chat_id = '{chat}' AND source_key = 'u:{vsid}'"
        )),
        [crate::pictures::VARIATION_TEXT]
    );

    // A picture sent with the message is the round's starting picture, the words its prompt, and
    // it shows in the person's bubble.
    let png = {
        use base64::Engine as _;
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend(10u32.to_be_bytes());
        b.extend(10u32.to_be_bytes());
        b.extend([8, 6, 0, 0, 0]);
        base64::engine::general_purpose::STANDARD.encode(&b)
    };
    let img = h
        .call(
            "attachment_put",
            json!({"chatId": chat, "name": "mine.png", "mime": "image/png", "bytes": png}),
        )
        .await
        .unwrap()["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let asid = uuid::Uuid::new_v4().to_string();
    h.call(
        "chat_send",
        json!({"chatId": chat, "submissionId": asid, "text": "as a watercolour", "action": "default",
               "draftRevision": 0, "attachments": [img]}),
    )
    .await
    .unwrap();
    h.until("the attached round", |h| h.state(&asid) == "complete")
        .await;
    h.until("the turn ends", |h| h.status(&chat) == "idle")
        .await;
    assert_eq!(last_prompt(), "as a watercolour");
    let (file, seed, denoise, attached) = start_of(6).unwrap();
    assert!(file.ends_with(&img) && file.is_file(), "{}", file.display());
    assert_eq!((seed, denoise, attached), (None, edit, true));
    assert_eq!(
        picture_of(&h).last().unwrap()["start"],
        json!({"file": file.to_string_lossy()})
    );
    assert_eq!(
        h.col(&format!(
            "SELECT json_array_length(details, '$.images') FROM messages
             WHERE chat_id = '{chat}' AND source_key = 'u:{asid}'"
        )),
        ["1"]
    );

    // A picture that fails ends as a plain reply, never a failed turn.
    *fake.fail.lock().unwrap() = Some("ComfyUI does not answer at http://127.0.0.1:8188.".into());
    h.send(&chat, "now a blue one", "default").await;
    h.until("the plain reply", |h| {
        h.col(&format!(
            "SELECT text FROM messages WHERE chat_id = '{chat}' AND role = 'assistant'"
        )) == ["ComfyUI does not answer at http://127.0.0.1:8188."]
    })
    .await;
    h.until("the turn ends", |h| h.status(&chat) == "idle")
        .await;
    assert!(h.workers.try_recv().is_err());

    // A round that fails part-way keeps the pictures it made: the row ends failed with the rest
    // missing, and the reason is the reply.
    *fake.fail.lock().unwrap() = Some("ComfyUI stopped answering while making the picture.".into());
    *fake.part.lock().unwrap() = Some(1);
    let (part_sid, _) = h.send(&chat, "a fox at noon", "default").await;
    h.until("the part round ends", |h| h.state(&part_sid) == "complete")
        .await;
    h.until("the turn ends", |h| h.status(&chat) == "idle")
        .await;
    let p = picture_of(&h).pop().unwrap();
    assert_eq!(
        (
            p["state"].clone(),
            p["slots"][0]["state"].clone(),
            p["slots"][1]["state"].clone()
        ),
        (json!("failed"), json!("ready"), json!("missing"))
    );
    assert!(h
        .col(&format!(
            "SELECT text FROM messages WHERE chat_id = '{chat}' AND role = 'assistant'"
        ))
        .contains(&"ComfyUI stopped answering while making the picture.".to_owned()));
    *fake.part.lock().unwrap() = None;
    *fake.fail.lock().unwrap() = None;

    // A picture chat's message cannot be edited and sent again: the answer says what to do.
    let fox_row = h
        .col(&format!(
            "SELECT id FROM messages WHERE chat_id = '{chat}' AND role = 'user' ORDER BY id"
        ))
        .remove(0);
    let e = h
        .call(
            "message_resend",
            json!({"chatId": chat, "messageId": fox_row.parse::<i64>().unwrap(), "revision": 1,
                   "submissionId": uuid::Uuid::new_v4().to_string(), "text": "a grey fox"}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.message, crate::edit::PICTURE_EDIT_REFUSAL);

    // Helm closed while a picture was being made, with another message still waiting: at start
    // the chat gets no continuation, says plainly that the picture was not finished, and its
    // waiting message goes to the lane.
    *fake.fail.lock().unwrap() = None;
    let at = helm_core::now_ms();
    h.db.write(|tx| {
        tx.execute("UPDATE chats SET status = 'running' WHERE id = ?1", [&chat])?;
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES
               ('pic-cut', ?1, 'a fox at night', 'delivered', ?2),
               ('pic-left', ?1, 'a fox at dawn', 'saved', ?3)",
            rusqlite::params![chat, at, at + 1],
        )?;
        // Its round had one picture of two when Helm closed.
        let open = crate::session_log::RowWrite {
            source_key: "p:pic-cut".into(),
            role: "toolResult",
            text: "{\"galleryId\":\"g-cut\",\"count\":2}".into(),
            thinking: String::new(),
            tool_name: None,
            tool_call_id: None,
            status: "complete",
            timestamp: at,
            details: json!({"picture": {"prompt": "a fox at night", "count": 2, "seeds": [5, 6],
                "files": ["C:/pics/night.png"], "state": "making", "slots": [
                    {"index": 0, "seed": 5, "state": "ready", "file": "C:/pics/night.png"},
                    {"index": 1, "seed": 6, "state": "waiting"}]}}),
            entry_id: None,
            parent_id: None,
        };
        crate::session_log::upsert_row(tx, &h.work, &chat, &open, 1)?;
        Ok::<_, rusqlite::Error>(())
    })
    .unwrap();
    h.rt.start_continuations();
    // (It follows the last round, so with no prompt helper it is that round's prompt and the
    // new words joined.)
    h.until("the waiting message is drawn", |_| {
        fake.prompts
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.ends_with("a fox at dawn"))
    })
    .await;
    h.until("the turn ends", |h| h.status(&chat) == "idle")
        .await;
    assert!(h
        .col(&format!(
            "SELECT text FROM messages WHERE chat_id = '{chat}' AND role = 'assistant'"
        ))
        .contains(&crate::pictures::CLOSED_LINE.to_owned()));
    assert_eq!(h.state("pic-cut"), "complete");
    assert_eq!(h.state("pic-left"), "complete");
    assert_eq!(
        h.col(&format!(
            "SELECT json_extract(details, '$.picture.state') || '|' ||
                    json_extract(details, '$.picture.slots[1].state')
             FROM messages WHERE chat_id = '{chat}' AND source_key = 'p:pic-cut'"
        )),
        ["stopped|missing"],
        "the round Helm closed in stops waiting"
    );
    assert_eq!(
        h.col(&format!(
            "SELECT count(*) FROM restart_continuations WHERE chat_id = '{chat}'"
        )),
        ["0"]
    );
    assert!(
        !fake
            .prompts
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains("restarted")),
        "no continuation prompt is drawn"
    );
    assert!(h.workers.try_recv().is_err());

    // A text chat from an automatic source needs the card while this chat has two pictures to
    // make: Helm's ComfyUI is stopped once, after the second, never between them (that would
    // leave the second a cold start).
    let (open, gate) = std::sync::mpsc::channel();
    *fake.gate.lock().unwrap() = Some(gate);
    let at = helm_core::now_ms();
    h.db.write(|tx| {
        tx.execute(
            "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES
               ('pic-rain', ?1, 'a fox in rain', 'saved', ?2),
               ('pic-fog', ?1, 'a fox in fog', 'saved', ?3)",
            rusqlite::params![chat, at, at + 1],
        )
    })
    .unwrap();
    crate::pictures::dispatch(&h.rt, &chat);
    h.until("the first picture is being made", |_| {
        fake.prompts
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.ends_with("a fox in rain"))
    })
    .await;
    crate::pictures::evict(&h.rt);
    assert_eq!(fake.evicts.load(Ordering::SeqCst), 0, "not mid-picture");
    open.send(()).unwrap();
    h.until("both pictures", |h| h.state("pic-fog") == "complete")
        .await;
    h.until("the stop once the lane ends", |_| {
        fake.evicts.load(Ordering::SeqCst) == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(fake.evicts.load(Ordering::SeqCst), 1, "stopped once");
    h.until("the turn ends", |h| h.status(&chat) == "idle")
        .await;

    // To a text model: the earlier rounds ride the first prompt, and from then on it is an
    // ordinary chat with a worker.
    h.call("chat_set_model", json!({"chatId": chat, "model": "opus"}))
        .await
        .unwrap();
    h.send(&chat, "describe the fox", "default").await;
    let mut w = h.worker().await;
    w.ready().await;
    let p = w.expect("prompt").await;
    assert_eq!(p["text"], "describe the fox");
    let carried = p["context"].as_str().unwrap_or_default();
    for part in [
        "User:   A red fox, in snow!",
        "made a picture from the prompt \"A red fox, in snow!\"",
        "picture-1.png",
        "User: now a blue one",
        "no picture (ComfyUI does not answer",
    ] {
        assert!(carried.contains(part), "{part}: {carried}");
    }
    ack(&w, &p).await;
    // Started now: it can never become a picture chat again.
    let e = h
        .call(
            "chat_set_model",
            json!({"chatId": chat, "model": "image/ming"}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.message, crate::pictures::TEXT_CHAT_REFUSAL);
    // A chat that has not started can.
    let fresh = h.create().await;
    h.call(
        "chat_set_model",
        json!({"chatId": fresh, "model": "image/ming"}),
    )
    .await
    .unwrap();
    assert_eq!(
        h.col(&format!(
            "SELECT provider || '|' || model FROM chats WHERE id = '{fresh}'"
        )),
        ["image|ming"]
    );
}
