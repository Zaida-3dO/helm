//! Every line the worker writes, in order: records of a turn, and the answers to Helm's commands.

use super::*;

impl Actor {
    pub(super) fn on_output(&mut self, out: Option<WorkerOutput>) {
        match out {
            None => self.on_exit("The worker stopped unexpectedly.".into()),
            Some(WorkerOutput::Exited {
                code,
                stderr,
                by_host,
                job_active,
                signal,
            }) => {
                let facts = self.exit_facts(code, signal, by_host, job_active, stderr);
                let shown = crate::exits::exit_reason(&facts);
                let rec = self.sh.exits.record(&facts, &shown);
                // What the worker said is in `shown` now, with the incident it belongs to.
                self.worker_error = None;
                let reason = match crate::exits::incident_note(&rec) {
                    Some(note) => format!("{shown} {note}"),
                    None => shown,
                };
                self.on_exit(reason)
            }
            Some(WorkerOutput::SpawnFailed(e)) => self.on_spawn_failed(e),
            Some(WorkerOutput::Fault(f)) => {
                self.worker_error = Some(format!(
                    "The worker sent a broken record ({f}), so Helm stopped it."
                ));
            }
            Some(WorkerOutput::Record(r)) => {
                self.note_output();
                self.on_record(r)
            }
        }
    }

    pub(super) fn on_record(&mut self, r: Map<String, Value>) {
        let v = Value::Object(r.clone());
        let kind = r.get("type").and_then(Value::as_str).unwrap_or_default();
        if matches!(kind, "message_update" | "tool_execution_start") {
            self.clear_loading();
            crate::timeline::finish(
                &mut self.timeline,
                &self.sh.cfg.profile_dir,
                &self.chat_id,
                Some(now()),
            );
        }
        match kind {
            "response" => self.on_response(r),
            "agent_start" => {
                self.clear_timer(|t| *t == Timer::StartReady);
                if self.status() != ChatStatus::Stopping {
                    self.open_run();
                    if self.status() != ChatStatus::Running {
                        self.set_status(ChatStatus::Running, None);
                    }
                }
            }
            "message_start" => {
                let msg = v.get("message").cloned().unwrap_or_default();
                let role = str_of(&msg, "role").unwrap_or_default();
                if role == "assistant" {
                    self.turn_acted = true;
                    self.turn_outputs += 1;
                    let key = self.msg_key(&str_of(&msg, "id").unwrap_or_default());
                    self.stream.insert(
                        key.clone(),
                        LiveMsg {
                            role: MessageRole::Assistant,
                            text: String::new(),
                            thinking: String::new(),
                            timestamp: now(),
                            row: None,
                            written: None,
                        },
                    );
                    self.dirty.insert(key);
                    self.flush();
                }
            }
            "message_update" => {
                let key = self.msg_key(&str_of(&v, "messageId").unwrap_or_default());
                let delta = v.get("delta").cloned().unwrap_or_default();
                let text = str_of(&delta, "text").unwrap_or_default();
                if let Some(m) = self.stream.get_mut(&key) {
                    let was_empty = m.text.is_empty() && m.thinking.is_empty();
                    match str_of(&delta, "type").as_deref() {
                        Some("text_delta") => m.text.push_str(&text),
                        Some("thinking_delta") => m.thinking.push_str(&text),
                        _ => {}
                    }
                    // Only the delta that gives the row its first words (not tool-input chunks).
                    let first = was_empty && !(m.text.is_empty() && m.thinking.is_empty());
                    self.dirty.insert(key);
                    if first {
                        // The message's first words go out now, not on the next tick.
                        self.flush();
                    }
                }
            }
            "message_end" => self.on_message_end(&v),
            "usage" => self.on_turn_usage(&v),
            "tool_execution_start" => {
                self.turn_acted = true;
                self.turn_outputs += 1;
                let id = str_of(&v, "toolCallId").unwrap_or_default();
                let name = str_of(&v, "toolName").unwrap_or_default();
                let args = v.get("args").map(Value::to_string).unwrap_or_default();
                // A few plain words on what the call is doing, read off its own arguments.
                let summary =
                    crate::toolsummary::tool_summary(&name, v.get("args").unwrap_or(&Value::Null));
                let stoppable = v.get("stoppable").and_then(Value::as_bool).unwrap_or(false);
                let started = now();
                let row = RowWrite {
                    source_key: format!("t:{id}"),
                    role: "toolResult",
                    text: String::new(),
                    thinking: String::new(),
                    tool_name: Some(name.clone()),
                    tool_call_id: Some(id.clone()),
                    status: "streaming",
                    timestamp: started,
                    details: {
                        let mut d = json!({"toolArgs": session_log::cut(&args, 4096), "stoppable": stoppable});
                        // Which server the tool came from.
                        if let Some(src) = v.get("toolSource").filter(|s| s.is_object()) {
                            d["toolSource"] = src.clone();
                        }
                        // What a failure of this call would lose, read when the chat archives
                        // itself.
                        if let Some(effect) = self.sh.host.get().and_then(|h| {
                            crate::selfarchive::Effect::of(
                                h.tools.registry(),
                                &name,
                                &d["toolSource"],
                                v.get("args").unwrap_or(&Value::Null),
                            )
                        }) {
                            d["effect"] = json!(effect);
                        }
                        // Stored with the row so every later view of this call can show it too.
                        if !summary.is_empty() {
                            d["toolSummary"] = json!(&summary);
                        }
                        d
                    },
                    entry_id: None,
                    parent_id: None,
                };
                self.upsert_row(&row);
                self.tools.insert(
                    id,
                    LiveToolRec {
                        name,
                        args,
                        summary,
                        started_at: started,
                        stoppable,
                    },
                );
                self.emit_rows(&[row.source_key]);
                self.emit_thread();
            }
            "tool_execution_update" => {
                let id = str_of(&v, "toolCallId").unwrap_or_default();
                if let Some(s) = v.get("stoppable").and_then(Value::as_bool) {
                    if let Some(t) = self.tools.get_mut(&id) {
                        t.stoppable = s;
                        self.emit_thread();
                    }
                }
            }
            "tool_execution_end" => {
                let id = str_of(&v, "toolCallId").unwrap_or_default();
                let rec = self.tools.remove(&id);
                let result = v
                    .get("result")
                    .and_then(|r| r.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let is_error = v.get("isError").and_then(Value::as_bool).unwrap_or(false);
                let images =
                    self.keep_result_images(&id, v.get("result").and_then(|r| r.get("images")));
                let ts = now();
                let entry = ToolEntry {
                    id: format!("t:{id}"),
                    parent_id: None,
                    timestamp: ts,
                    tool_call_id: id.clone(),
                    tool_name: rec
                        .as_ref()
                        .map(|r| r.name.clone())
                        .or_else(|| str_of(&v, "toolName"))
                        .unwrap_or_default(),
                    args: rec.as_ref().map(|r| r.args.clone()).unwrap_or_default(),
                    result,
                    is_error,
                    started_at: rec.as_ref().map(|r| r.started_at).unwrap_or(ts),
                    ended_at: ts,
                    images,
                };
                self.record(Entry::Tool(entry));
                self.emit_thread();
            }
            "auto_retry_start" => {
                let attempt = v.get("attempt").and_then(Value::as_u64).unwrap_or(1) as u32;
                let state = if v.get("waiting").and_then(Value::as_bool) == Some(true) {
                    RetryState::Waiting
                } else {
                    RetryState::Retrying
                };
                self.mark_retry(state, attempt);
                self.retrying = Some(attempt);
                if self.launched_local.is_some() {
                    // A busy server is worth any wait: the chat keeps its place there.
                    let status = v.get("errorStatus").and_then(Value::as_u64);
                    if matches!(status, Some(429 | 503 | 529)) {
                        self.clear_timer(|t| *t == Timer::ServerDown);
                    } else if !self.timers.iter().any(|(_, t)| *t == Timer::ServerDown) {
                        self.add_timer(SERVER_DOWN, Timer::ServerDown);
                    }
                }
                let id = self.chat_id.clone();
                self.write(|t| {
                    t.execute(
                        "INSERT INTO chat_retry_markers(chat_id, attempt, reason) VALUES (?1, ?2, ?3)
                         ON CONFLICT(chat_id) DO UPDATE SET attempt = excluded.attempt, reason = excluded.reason",
                        rusqlite::params![id, attempt, v.get("errorMessage").and_then(Value::as_str)],
                    )
                });
            }
            "auto_retry_end" => {
                let attempt = v.get("attempt").and_then(Value::as_u64).unwrap_or(1) as u32;
                let state = match str_of(&v, "state").as_deref() {
                    Some("recovered") => RetryState::Recovered,
                    Some("retried") => RetryState::Retried,
                    Some("cancelled") => RetryState::Cancelled,
                    _ => RetryState::Failed,
                };
                self.end_retry(state, attempt);
                if state != RetryState::Retried {
                    self.clear_timer(|t| *t == Timer::ServerDown);
                }
            }
            "agent_settled" => {
                let outcome = match str_of(&v, "outcome") {
                    Some(word) => TurnOutcome::parse(&word).unwrap_or(TurnOutcome::Interrupted),
                    None => TurnOutcome::Complete,
                };
                if let Some(s) = str_of(&v, "sessionId") {
                    self.native_session = Some(s);
                }
                self.settle(outcome, str_of(&v, "error"));
            }
            "extension_ui_request" => {
                let method = str_of(&v, "method").unwrap_or_default();
                let id = str_of(&v, "id").unwrap_or_default();
                // A re-request or dismissal ends any hold on that card id.
                self.clear_timer(|t| *t == Timer::GateDeadline(id.clone()));
                let mut parsed = None;
                {
                    let mut live = self.live.lock().unwrap();
                    live.thread.interactions.retain(|i| i.id != id);
                    if method != "dismiss" {
                        let mut obj = r.clone();
                        obj.remove("type");
                        obj.remove("remaining");
                        obj.insert("chatId".into(), json!(self.chat_id));
                        match serde_json::from_value::<Interaction>(Value::Object(obj)) {
                            Ok(i) => parsed = Some(i),
                            Err(e) => {
                                log::warn!("chat {}: unreadable interaction: {e}", self.chat_id)
                            }
                        }
                    }
                }
                if let Some(mut i) = parsed {
                    // The question gate goes first: a card it holds waits for its verdict (or
                    // the hold deadline), marked as being checked. Everything it passes follows
                    // the old path: while AFK is on it may answer it at once; otherwise (or when
                    // it defers) the card waits for the user.
                    if self.gate_hold(&mut i) || !self.afk_handle(&i, false) {
                        self.live.lock().unwrap().thread.interactions.push(i);
                    }
                }
                self.emit_thread();
            }
            "question_record" => match serde_json::from_value::<AskedRecord>(v.clone()) {
                Ok(asked) => self.question_row(asked),
                Err(e) => log::warn!("chat {}: unreadable question record: {e}", self.chat_id),
            },
            "permission_mode" => {
                self.live.lock().unwrap().thread.permission_mode = str_of(&v, "mode");
                self.emit_thread();
            }
            "native_session" => {
                self.native_session = str_of(&v, "sessionId");
                self.save_binding();
            }
            "submission_delivered" => {
                // Claude Code read the message: the start is under way.
                self.clear_timer(|t| *t == Timer::StartReady);
                if let Some(sid) = str_of(&v, "submissionId") {
                    let sub = self
                        .submission(&sid)
                        // Read after all, though its answer never came or Helm had given it up.
                        .filter(|s| {
                            matches!(
                                s.state,
                                SubmissionState::Accepted
                                    | SubmissionState::Dispatching
                                    | SubmissionState::Saved
                            )
                        });
                    if let Some(sub) = sub {
                        self.set_submission(&sid, SubmissionState::Delivered);
                        self.stay_for_message();
                        self.clear_timer(|t| *t == Timer::WaitLimit(sid.clone()));
                        self.emit_pending();
                        self.log_steer_read(&sub);
                    }
                }
            }
            "submission_cancelled" => {
                // Claude dropped a message it never read, outside a Stop or a withdrawal: it is
                // not coming, so it must neither keep the chat running nor read as delivered. It
                // waits again, and goes once this turn is over.
                if let Some(sid) = str_of(&v, "submissionId") {
                    let accepted = self
                        .submission(&sid)
                        .is_some_and(|s| s.state == SubmissionState::Accepted);
                    if accepted && self.stopping.is_none() {
                        self.keep_unread(&sid);
                        self.clear_timer(|t| *t == Timer::WaitLimit(sid.clone()));
                        self.emit_pending();
                    }
                }
            }
            "background_tasks" => {
                let tasks: Vec<BackgroundTask> = v
                    .get("tasks")
                    .and_then(|t| serde_json::from_value(t.clone()).ok())
                    .unwrap_or_default();
                let ended = tasks.is_empty() && {
                    let live = self.live.lock().unwrap();
                    !live.thread.background_tasks.is_empty()
                };
                self.live.lock().unwrap().thread.background_tasks = tasks;
                self.emit_thread();
                if ended && self.relaunch_on_idle && !self.agents_running() {
                    self.on_quiet();
                }
            }
            "subagent_start" | "subagent_step" | "subagent_end" => {
                self.on_subagent(kind, &v);
                if kind == "subagent_end" && !self.agents_running() {
                    self.on_quiet();
                }
            }
            "compaction_start" => {
                self.live.lock().unwrap().thread.compacting = Some(Compacting {
                    started_at: now(),
                    retrying: false,
                });
                self.emit_thread();
            }
            "compaction_end" => {
                {
                    let mut live = self.live.lock().unwrap();
                    live.thread.compacting = None;
                    live.context_gen += 1;
                }
                self.emit_thread();
                self.context_row(ContextKind::Compaction, "Context compacted");
            }
            "notice" => {
                // A model picked while a Stop settled is changed to only now, long after the pick was
                // answered: when Claude Code refuses it, the chat moves on as for any other pick.
                let moved = str_of(&v, "modelError").is_some_and(|e| self.model_change_refused(&e));
                if let Some(text) = str_of(&v, "text").filter(|_| !moved) {
                    self.context_row(ContextKind::Notice, &text);
                }
            }
            "rule_stopped" => {
                if let Some(text) = str_of(&v, "text") {
                    self.context_row(ContextKind::RuleStop, &text);
                }
            }
            "rules_shown" => {
                // A tool call went out with a rule note beside it. Taking this line here also
                // means the skills registry never sees it, so record the acknowledged notes here:
                // a note that was never shown may come again, and one that was must not repeat.
                if let Some(text) = str_of(&v, "text") {
                    self.context_row(ContextKind::Rules, &text);
                }
                let agent = v
                    .get("agentId")
                    .and_then(Value::as_str)
                    .filter(|a| !a.is_empty())
                    .unwrap_or("root");
                let keys: Vec<(String, String)> = v
                    .get("keys")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|e| {
                                Some((
                                    e.get("key")?.as_str()?.to_owned(),
                                    e.get("revision")?.as_str()?.to_owned(),
                                ))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !keys.is_empty() {
                    helm_skills::triggers::mark_tool_notes(&self.chat_id, agent, &keys);
                }
            }
            "shell_changes" => self.on_shell_changes(&v),
            "worker_error" => {
                self.worker_error = str_of(&v, "error");
            }
            "chat_request" => {
                crate::hostcalls::on_request(&self.sh, &self.chat_id, &mut self.host_calls, &v)
            }
            "chat_cancel" => crate::hostcalls::on_cancel(&mut self.host_calls, &v),
            _ => crate::hostcalls::other_line(&self.sh, &self.chat_id, &v),
        }
        // A switch waiting for the turn's next step: a call or agent that just ended, a card
        // answered or a compaction finished may be that step.
        if self.switch_at_step.is_some() {
            self.switch_if_safe();
        }
    }

    pub(super) fn on_response(&mut self, r: Map<String, Value>) {
        let id = r
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let Some(p) = self.pending.remove(&id) else {
            return;
        };
        let ok = r.get("success") == Some(&json!(true));
        let data = r.get("data").cloned().unwrap_or(Value::Null);
        match p {
            Pending::Ready => self.on_ready(&r),
            Pending::Catalogue { reply } => {
                let mut stored = false;
                let models = crate::catalogue::from_get_state(&data)
                    .filter(|_| self.launched_local.is_none());
                if let Some(models) = models {
                    crate::catalogue::note_versions(&self.sh.cfg.profile_dir, &data);
                    if crate::catalogue::store(&self.sh.cfg.profile_dir, models).is_ok() {
                        stored = true;
                        self.emit(ChatEvent::Catalogue {
                            harness: Harness::Claude,
                        });
                    }
                }
                let _ = reply.send(stored && ok);
            }
            Pending::Prompt { submission_id } => {
                self.clear_timer(|t| *t == Timer::Ack(id.clone()));
                if let Some(t) = self.timeline.as_mut() {
                    if t.submission_id == submission_id {
                        t.acked = Some(now());
                        t.prompt = r.get("timing").cloned();
                    }
                }
                self.finish_carry(&submission_id, ok);
                // Delivery may already have been reported for a turn-opening prompt.
                let cur = self.submission(&submission_id).map(|s| s.state);
                if !ok {
                    self.keep_unread(&submission_id);
                } else if cur != Some(SubmissionState::Delivered) {
                    self.set_submission(&submission_id, SubmissionState::Accepted);
                }
                if ok {
                    self.arm_wait_limit(&submission_id);
                } else if self.goes_to_a_new_worker(&submission_id, &r) {
                    return;
                } else if self.status() == ChatStatus::Starting && !ok {
                    let err = str_of(&Value::Object(r.clone()), "error")
                        .unwrap_or_else(|| "Claude Code did not take the message.".into());
                    let key = format!("u:{submission_id}");
                    let cid = self.chat_id.clone();
                    self.write(|t| {
                        t.execute(
                            "UPDATE messages SET status = 'error' WHERE chat_id = ?1 AND source_key = ?2",
                            [&cid, &key],
                        )
                    });
                    self.emit_rows(&[key]);
                    self.keep_all_unread();
                    self.end_run(Ended::failed(err));
                }
                self.emit_pending();
            }
            Pending::Abort => {
                let cancelled: Vec<String> = data
                    .get("cancelledSubmissionIds")
                    .and_then(|c| serde_json::from_value(c.clone()).ok())
                    .unwrap_or_default();
                if !cancelled.is_empty() {
                    self.return_unread(&cancelled);
                }
                if data.get("state").and_then(Value::as_str) == Some("idle") {
                    self.settle(TurnOutcome::Stopped, None);
                }
            }
            Pending::Model => {
                let refused = str_of(&Value::Object(r), "error").filter(|_| !ok);
                if let Some(e) = refused {
                    self.model_change_refused(&e);
                }
            }
            Pending::Withdraw {
                submission_id,
                reply,
            } => {
                let withdrawn = ok && data.get("withdrawn").and_then(Value::as_bool) == Some(true);
                if withdrawn {
                    self.clear_timer(|t| *t == Timer::WaitLimit(submission_id.clone()));
                }
                let _ = reply.send(if ok {
                    Ok(withdrawn)
                } else {
                    Err(str_of(&Value::Object(r.clone()), "error").unwrap_or_default())
                });
            }
            Pending::DeliverNow { submission_id } => {
                let result = data
                    .get("result")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if ok && result == "waiting" {
                    self.log_steer_wait(&submission_id, &data);
                    // Nothing movable yet: try again in a second (never an interrupt).
                    let lim = self.sh.cfg.limits.wait_retry;
                    self.add_timer(lim, Timer::WaitLimit(submission_id));
                }
            }
            Pending::ToolStop { reply } => {
                let stopped = ok && data.get("stopped").and_then(Value::as_bool) == Some(true);
                let _ = reply.send(if ok {
                    Ok(stopped)
                } else {
                    Err(str_of(&Value::Object(r.clone()), "error").unwrap_or_default())
                });
            }
            Pending::PlanUsage { reply } => {
                if ok {
                    let _ = reply.send(data);
                }
            }
            Pending::Compact { reply } => {
                let _ = reply.send(if ok {
                    Ok(())
                } else {
                    Err(str_of(&Value::Object(r.clone()), "error").unwrap_or_default())
                });
            }
        }
    }
}
