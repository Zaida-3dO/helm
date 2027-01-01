//! What the worker reports becoming rows: messages, tool pictures, shell changes, usage, and the
//! batched writes of a streaming reply.

use super::*;

impl Actor {
    /// Keep the pictures a tool returned (a screenshot, say) as the chat's own images, so the
    /// tool's row can show them like the thumbnails in a sent message. They are linked to the call,
    /// never to a send, so the composer does not list them as waiting. A picture that is not a
    /// readable still image, or is over the attachments limits, is skipped; at most
    /// [`RESULT_IMAGES_MAX`] are kept per call and [`TOOL_PICTURES_PER_CHAT`] per chat. The bytes
    /// are decoded before the write opens.
    pub(super) fn keep_result_images(
        &self,
        call_id: &str,
        list: Option<&Value>,
    ) -> Vec<MessageImage> {
        use base64::Engine as _;
        let Some(list) = list.and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut decoded: Vec<(String, Vec<u8>)> = Vec::new();
        for img in list.iter().take(RESULT_IMAGES_MAX) {
            let (Some(mime), Some(data)) = (str_of(img, "mimeType"), str_of(img, "data")) else {
                continue;
            };
            match base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) {
                Ok(bytes) => decoded.push((mime, bytes)),
                Err(e) => log::warn!(
                    "chat {}: a tool picture was not valid base64: {e}",
                    self.chat_id
                ),
            }
        }
        if decoded.is_empty() {
            return Vec::new();
        }
        let dir = self.sh.cfg.profile_dir.join("attachments");
        let owner = self.chat_id.clone();
        let link = format!("tool:{call_id}");
        let at = now();
        // The files are written before the transaction, so a large picture never holds the
        // writer lock; only their rows are written inside it.
        let staged: Vec<crate::attachments::StagedImage> = decoded
            .iter()
            .enumerate()
            .filter_map(|(n, (mime, bytes))| {
                let name = format!("Picture {}", n + 1);
                match crate::attachments::stage_image(&dir, &name, mime, bytes) {
                    Ok(s) => Some(s),
                    Err(_) => {
                        log::warn!("chat {owner}: a tool picture could not be kept");
                        None
                    }
                }
            })
            .collect();
        let written = self.write(|t| {
                let mut kept = Vec::new();
                for st in &staged {
                    let stored = crate::attachments::record_image(t, &owner, st, at)?;
                    t.execute(
                        "UPDATE chat_attachments SET submission_id = ?1 WHERE id = ?2",
                        rusqlite::params![link, stored.id],
                    )?;
                    kept.push(MessageImage {
                        id: stored.id,
                        name: st.name.clone(),
                        mime: st.mime.clone(),
                        width: st.width,
                        height: st.height,
                    });
                }
                // The oldest tool pictures past the cap go, rows and files.
                let old: Vec<String> = {
                    let mut st = t.prepare(
                        "SELECT id FROM chat_attachments WHERE chat_id = ?1 AND submission_id LIKE 'tool:%'
                         ORDER BY created_at DESC, rowid DESC LIMIT -1 OFFSET ?2",
                    )?;
                    let rows =
                        st.query_map(rusqlite::params![owner, TOOL_PICTURES_PER_CHAT], |r| r.get(0))?;
                    rows.collect::<rusqlite::Result<_>>()?
                };
                for id in &old {
                    t.execute("DELETE FROM chat_attachments WHERE id = ?1", [id])?;
                }
                Ok((kept, old))
            });
        let kept = written.unwrap_or_else(|| {
            // No rows: the staged files would be left with nothing to name them.
            for st in &staged {
                let _ = std::fs::remove_file(dir.join(&st.id));
            }
            Default::default()
        });
        for id in &kept.1 {
            let _ = std::fs::remove_file(dir.join(id));
        }
        kept.0
    }

    /// `shell_changes`: the files one shell command changed, as the worker found them. Kept as an
    /// entry of its own (no row) that the turn's change card reads; a bad line is dropped.
    pub(super) fn on_shell_changes(&mut self, v: &Value) {
        let Some(call) = str_of(v, "toolCallId").filter(|s| !s.is_empty() && s.len() <= 200) else {
            return;
        };
        let paths: Vec<String> = v
            .get("paths")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .filter(|p| !p.is_empty() && p.len() <= 1024 && !p.contains('\0'))
                    .take(session_log::MAX_SHELL_PATHS)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if paths.is_empty() {
            return;
        }
        self.record(Entry::ShellChanges(session_log::ShellChangesEntry {
            id: format!("s:{call}"),
            parent_id: None,
            timestamp: now(),
            tool_call_id: call,
            paths,
        }));
    }

    /// When the row with this key was written, if there is one.
    pub(super) fn row_time(&self, key: &str) -> Option<i64> {
        self.sh
            .db
            .snapshot(|t| store::message_by_key(t, &self.chat_id, key))
            .ok()
            .flatten()
            .map(|m| m.timestamp)
    }

    pub(super) fn msg_key(&self, message_id: &str) -> String {
        match &self.run_id {
            Some(run) => format!("m:{run}:{message_id}"),
            None => format!("m:{message_id}"),
        }
    }

    pub(super) fn mark_retry(&mut self, state: RetryState, attempt: u32) {
        let Some(key) = self.last_error_row.clone() else {
            return;
        };
        let retry = json!({"retry": {"state": state, "attempt": attempt}});
        let id = self.chat_id.clone();
        let rev = self.sh.clock.next();
        self.write(|t| {
            t.execute(
                "UPDATE messages SET details = json_patch(COALESCE(details, '{}'), ?1), revision = ?2 WHERE chat_id = ?3 AND source_key = ?4",
                rusqlite::params![retry.to_string(), rev, id, key],
            )
        });
        self.emit_rows(&[key]);
    }

    /// Claude Code's own retry of a request is over, or its turn is.
    pub(super) fn end_retry(&mut self, state: RetryState, attempt: u32) {
        self.retrying = None;
        self.mark_retry(state, attempt);
        let id = self.chat_id.clone();
        self.write(|t| t.execute("DELETE FROM chat_retry_markers WHERE chat_id = ?1", [&id]));
    }

    /// The turn's result: record what it used as a `usage` entry (see [`crate::turn_usage`]).
    pub(super) fn on_turn_usage(&mut self, v: &Value) {
        let main = crate::turn_usage::parse(v).unwrap_or_default();
        // A local turn costs nothing. What a pay-as-you-go one costs is counted where the service
        // answers, never from Claude Code's guess for a model it does not know.
        let local = self.launched_local.is_some();
        let turn = match v.get("running").and_then(crate::turn_usage::parse) {
            Some(running) => {
                // The share is worked out on the raw running totals, so a switch between Claude
                // and a local model does not read as a fresh start. Whatever cost Claude Code
                // works out for a model it does not know is not real: a local turn's cost is
                // zeroed below, once the share is known, and its tokens are counted apart from
                // the plan's.
                let turn = crate::turn_usage::share(&self.cost_base, &running, &main);
                self.cost_base = running;
                turn
            }
            // No running totals: the main conversation's tokens, and no cost.
            None => Usage {
                cost_usd: 0.0,
                ..main
            },
        };
        let turn = if local {
            Usage {
                cost_usd: 0.0,
                ..turn
            }
        } else {
            turn
        };
        if crate::turn_usage::is_empty(&turn) {
            return;
        }
        // The window Claude Code reports means something for a Claude model only: for a local
        // model it is the binary's guess, and the server's own figure is the one to go by.
        let window = v
            .get("contextWindow")
            .and_then(Value::as_u64)
            .filter(|_| !local);
        let model = window.map(|_| {
            self.chat()
                .and_then(|c| c.model)
                .unwrap_or_else(|| "default".into())
        });
        self.record(Entry::Usage(crate::session_log::UsageEntry {
            id: format!("s:{}", uuid::Uuid::new_v4()),
            parent_id: None,
            timestamp: now(),
            native_session: self.native_session.clone(),
            usage: turn,
            running: self.cost_base.clone(),
            provider: Some(
                match &self.launched_local {
                    None => "claude",
                    Some((server, _)) if crate::local::on_card(server) => "local",
                    Some(_) => crate::local::PAID_PROVIDER,
                }
                .to_owned(),
            ),
            model,
            context_window: window,
        }));
    }

    pub(super) fn on_message_end(&mut self, v: &Value) {
        let msg = v.get("message").cloned().unwrap_or_default();
        let role = str_of(&msg, "role").unwrap_or_default();
        let mid = str_of(&msg, "id").unwrap_or_default();
        let content = msg
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut text = String::new();
        let mut thinking = String::new();
        let mut tools = Vec::new();
        for b in &content {
            match b.get("type").and_then(Value::as_str) {
                Some("text") => text.push_str(b.get("text").and_then(Value::as_str).unwrap_or("")),
                Some("thinking") => {
                    thinking.push_str(b.get("thinking").and_then(Value::as_str).unwrap_or(""))
                }
                Some("toolCall") => {
                    tools.push(ToolCallSummary {
                        id: str_of(b, "id").unwrap_or_default(),
                        name: str_of(b, "name").unwrap_or_default(),
                        ..Default::default()
                    });
                }
                _ => {}
            }
        }
        let status = match str_of(&msg, "status").as_deref() {
            Some("error") => MessageStatus::Error,
            Some("interrupted") => MessageStatus::Interrupted,
            _ => MessageStatus::Complete,
        };
        // The request's own tokens, as the API reports them; the turn's cost is recorded apart
        // ([`Self::on_turn_usage`]).
        let usage = msg.get("usage").and_then(crate::turn_usage::parse);
        if role == "user" {
            // The worker's echo of one of our submissions (id = submission id).
            let sid = str_of(&msg, "submissionId").unwrap_or(mid);
            let sub = self.submission(&sid);
            let images = crate::message_images::for_submission(&self.sh.db, &sid);
            let refs = crate::attachments::for_row(&self.sh.db, &sid);
            let entry = MessageEntry {
                id: format!("u:{sid}"),
                parent_id: None,
                timestamp: self.row_time(&format!("u:{sid}")).unwrap_or_else(now),
                role: MessageRole::User,
                text: sub.as_ref().map(|s| s.text.clone()).unwrap_or(text),
                thinking: String::new(),
                status: MessageStatus::Complete,
                details: MessageDetails {
                    submission_id: Some(sid.clone()),
                    from: crate::sender::of(&self.sh.db, &sid),
                    mode: sub.as_ref().map(|s| s.mode),
                    origin: sub
                        .as_ref()
                        .map(|s| s.origin)
                        .filter(|o| *o != SubmissionOrigin::Typed),
                    page_title: sub.as_ref().and_then(|s| s.page_title.clone()),
                    page_overview: sub.as_ref().and_then(|s| s.page_overview.clone()),
                    kind: sub.as_ref().and_then(|s| s.kind),
                    wait_chat: sub.as_ref().and_then(|s| s.wait_chat.clone()),
                    english: sub.as_ref().and_then(|s| s.english.clone()),
                    images: (!images.is_empty()).then_some(images),
                    refs: (!refs.is_empty()).then_some(refs),
                    ..Default::default()
                },
            };
            self.record(Entry::message(entry));
            return;
        }
        crate::startsize::first_reply(&self.sh, &self.chat_id, &msg, || {
            crate::startsize::skills_chars(&self.live.lock().unwrap().skills)
        });
        let key = self.msg_key(&mid);
        let live = self.stream.remove(&key);
        self.dirty.remove(&key);
        self.db_behind.remove(&key);
        if text.is_empty() {
            if let Some(l) = &live {
                text = l.text.clone();
            }
        }
        if thinking.is_empty() {
            if let Some(l) = &live {
                thinking = l.thinking.clone();
            }
        }
        let error_message = str_of(&msg, "errorMessage");
        if status == MessageStatus::Error {
            // An error row never carries its error as reply text: the error stays in the
            // details, so neither the transcript nor the phone mirrors read it as Claude's
            // answer. Claude Code reports a failed request as a message whose words are the
            // error; words that differ from it (a reply the error cut short) stay.
            let same = |e: &str| e.split_whitespace().eq(text.split_whitespace());
            if error_message.as_deref().is_some_and(same) {
                text.clear();
            }
        } else if text.is_empty() {
            if let Some(e) = &error_message {
                text = e.clone();
            }
        }
        let reached = usage
            .as_ref()
            .filter(|_| status == MessageStatus::Complete)
            .map(|u| u.input_tokens + u.cache_read_tokens + u.cache_write_tokens);
        let entry = MessageEntry {
            id: key.clone(),
            parent_id: None,
            timestamp: live.as_ref().map(|l| l.timestamp).unwrap_or_else(now),
            role: MessageRole::Assistant,
            text,
            thinking,
            status,
            details: MessageDetails {
                usage,
                stop_reason: str_of(&msg, "stopReason"),
                error_message,
                tools: (!tools.is_empty()).then_some(tools),
                ..Default::default()
            },
        };
        if status == MessageStatus::Error {
            self.last_error_row = Some(key);
        }
        self.record(Entry::message(entry));
        if let Some(n) = reached.and_then(|n| u64::try_from(n).ok()) {
            crate::rollover::on_reply(&self.sh, &self.chat_id, n);
        }
    }

    pub(super) fn flush(&mut self) {
        self.flush_rows(false);
    }

    /// Send the UI every dirty streaming row (one `message` event). The database copy
    /// is written at most every [`crate::runtime::Limits::stream_db`] (not an fsync
    /// per 80 ms tick; `synchronous=FULL` stays), when the row starts, and with `force` (the run
    /// ends, quit); in between the row goes out from memory. The session log is written at
    /// `message_end` as before.
    pub(super) fn flush_rows(&mut self, force: bool) {
        let every = self.sh.cfg.limits.stream_db;
        let due: Vec<String> = self
            .db_behind
            .iter()
            .filter(|k| {
                force
                    || self
                        .stream
                        .get(*k)
                        .and_then(|m| m.written)
                        .is_none_or(|t| t.elapsed() >= every)
            })
            .cloned()
            .collect();
        self.dirty.extend(due);
        if self.dirty.is_empty() {
            return;
        }
        let keys: Vec<String> = std::mem::take(&mut self.dirty).into_iter().collect();
        let mut rows = Vec::with_capacity(keys.len());
        for k in &keys {
            let Some(m) = self.stream.get(k) else {
                continue;
            };
            // A row big enough to be cut into an artifact always takes the database path.
            let small = m.text.len() + m.thinking.len() <= session_log::ROW_TEXT_BYTES;
            let fresh = m.written.is_some_and(|t| t.elapsed() < every);
            if let Some(cached) = m.row.as_ref().filter(|_| !force && small && fresh) {
                let mut row = cached.clone();
                row.text = m.text.clone();
                row.thinking = m.thinking.clone();
                row.revision = self.sh.clock.next();
                rows.push(row);
                self.db_behind.insert(k.clone());
                continue;
            }
            {
                let row = RowWrite {
                    source_key: k.clone(),
                    role: match m.role {
                        MessageRole::User => "user",
                        _ => "assistant",
                    },
                    text: m.text.clone(),
                    thinking: m.thinking.clone(),
                    tool_name: None,
                    tool_call_id: None,
                    status: "streaming",
                    timestamp: m.timestamp,
                    details: json!({}),
                    entry_id: None,
                    parent_id: None,
                };
                self.upsert_row(&row);
            }
            let stored = self
                .sh
                .db
                .snapshot(|t| store::message_by_key(t, &self.chat_id, k))
                .ok()
                .flatten();
            if let Some(m) = self.stream.get_mut(k) {
                m.row = stored.clone();
                m.written = Some(Instant::now());
            }
            self.db_behind.remove(k);
            rows.extend(stored);
        }
        if rows.is_empty() {
            return;
        }
        let rev = self.sh.clock.next();
        self.emit(ChatEvent::Message {
            chat_id: self.chat_id.clone(),
            revision: rev,
            rows,
        });
    }
}
