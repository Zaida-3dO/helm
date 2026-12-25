//! The subagents of a chat: live on its thread while they run, written onto their tool row when
//! they settle.

use super::*;

impl Actor {
    /// `subagent_start` / `subagent_step` / `subagent_end` (see "Native subagents" in
    /// `worker/PROTOCOL-NOTES.md`). The live list is kept on the thread and never written per step;
    /// the end is written to the Agent call's tool row.
    pub(super) fn on_subagent(&mut self, kind: &str, v: &Value) {
        let Some(id) = str_of(v, "toolCallId").filter(|s| !s.is_empty()) else {
            return;
        };
        let int = |k: &str| v.get(k).and_then(Value::as_i64);
        let reported = str_of(v, "model").filter(|m| !m.is_empty());
        // Any subagent activity keeps this worker the most recently used, so the idle cap
        // retires other workers first.
        self.touch();
        match kind {
            "subagent_start" => {
                let s = Subagent {
                    tool_call_id: id.clone(),
                    agent_type: str_of(v, "agentType").unwrap_or_else(|| "general-purpose".into()),
                    name: str_of(v, "name").unwrap_or_default(),
                    description: str_of(v, "description").unwrap_or_default(),
                    assignment: str_of(v, "assignment").unwrap_or_default(),
                    model: None,
                    status: SubagentStatus::Running,
                    step_tool: None,
                    step: None,
                    started_at: now(),
                    ended_at: None,
                    duration_ms: None,
                    tokens: None,
                    tool_uses: None,
                    error: None,
                    report: None,
                    report_truncated: false,
                };
                self.evicted.retain(|x| x.tool_call_id != id);
                {
                    let mut live = self.live.lock().unwrap();
                    let list = &mut live.thread.subagents;
                    list.retain(|x| x.tool_call_id != id);
                    list.push(s);
                    while list.len() > MAX_SUBAGENTS {
                        // Drop the oldest settled agent; with none settled, the oldest.
                        let i = list
                            .iter()
                            .position(|x| x.status != SubagentStatus::Running)
                            .unwrap_or(0);
                        let gone = list.remove(i);
                        if gone.status == SubagentStatus::Running {
                            self.evicted.push(gone);
                        }
                    }
                    recount(&mut live.thread);
                }
                self.emit_thread();
            }
            "subagent_step" => {
                // Every step repeats the model; it is read (and, for a local chat, looked up)
                // once, when the agent first reports one.
                let lacks_model = self
                    .live
                    .lock()
                    .unwrap()
                    .thread
                    .subagents
                    .iter()
                    .any(|x| x.tool_call_id == id && x.model.is_none());
                let model = reported
                    .filter(|_| lacks_model)
                    .map(|m| self.subagent_model(m));
                let changed = {
                    let mut live = self.live.lock().unwrap();
                    match live
                        .thread
                        .subagents
                        .iter_mut()
                        .find(|x| x.tool_call_id == id && x.status == SubagentStatus::Running)
                    {
                        Some(s) => {
                            if s.model.is_none() {
                                s.model = model;
                            }
                            s.step_tool = str_of(v, "tool");
                            s.step = str_of(v, "text").filter(|t| !t.is_empty());
                            s.tokens = int("tokens").or(s.tokens);
                            s.tool_uses = int("toolUses").or(s.tool_uses);
                            true
                        }
                        None => false,
                    }
                };
                if changed {
                    self.emit_thread_with(false);
                }
            }
            _ => {
                let status = match str_of(v, "status").as_deref() {
                    Some("completed") => SubagentStatus::Completed,
                    Some("stopped") => SubagentStatus::Stopped,
                    _ => SubagentStatus::Failed,
                };
                let report = str_of(v, "report").filter(|r| !r.is_empty());
                let model = reported.map(|m| self.subagent_model(m));
                let ended = {
                    let mut live = self.live.lock().unwrap();
                    let ended = live
                        .thread
                        .subagents
                        .iter_mut()
                        .find(|x| x.tool_call_id == id && x.status == SubagentStatus::Running)
                        .map(|s| {
                            let t = now();
                            if s.model.is_none() {
                                s.model = model.clone();
                            }
                            s.status = status;
                            s.ended_at = Some(t);
                            s.duration_ms = int("durationMs").or(Some(t - s.started_at));
                            s.tokens = int("tokens").or(s.tokens);
                            s.tool_uses = int("toolUses").or(s.tool_uses);
                            s.error = str_of(v, "error").filter(|e| !e.is_empty());
                            let full = s.clone();
                            set_report(s, report.as_deref(), LIVE_REPORT_BYTES);
                            full
                        });
                    recount(&mut live.thread);
                    ended
                };
                // One pushed off the list while it ran still gets its end onto its tool row.
                let ended = ended.or_else(|| {
                    let i = self.evicted.iter().position(|x| x.tool_call_id == id)?;
                    let mut s = self.evicted.remove(i);
                    let t = now();
                    if s.model.is_none() {
                        s.model = model;
                    }
                    s.status = status;
                    s.ended_at = Some(t);
                    s.duration_ms = int("durationMs").or(Some(t - s.started_at));
                    s.tokens = int("tokens").or(s.tokens);
                    s.tool_uses = int("toolUses").or(s.tool_uses);
                    s.error = str_of(v, "error").filter(|e| !e.is_empty());
                    Some(s)
                });
                if let Some(mut full) = ended {
                    crate::claimed::check_helper(&self.sh, &self.chat_id, &full, report.as_deref());
                    set_report(&mut full, report.as_deref(), ROW_REPORT_BYTES);
                    self.persist_subagent(&full);
                    self.emit_thread();
                }
            }
        }
    }

    /// The model a subagent is shown on. A chat on a local model sends everything, subagents
    /// included, to that one server, so what ran is the chat's own model: its id names the server
    /// and carries the user's name for it, which the server's bare model name would not. Any other
    /// chat keeps the name the API gave.
    pub(super) fn subagent_model(&self, reported: String) -> String {
        self.chat()
            .and_then(|c| c.model)
            .filter(|m| crate::local::split(m).is_some())
            .unwrap_or(reported)
    }

    /// Write a settled subagent onto its Agent call's tool row (`details.subagent`).
    pub(super) fn persist_subagent(&self, s: &Subagent) {
        let key = format!("t:{}", s.tool_call_id);
        let patch = json!({ "subagent": s }).to_string();
        let rev = self.sh.clock.next();
        let id = self.chat_id.clone();
        let k = key.clone();
        let n = self.write(|t| {
            t.execute(
                "UPDATE messages SET details = json_patch(COALESCE(details, '{}'), ?1), revision = ?2
                 WHERE chat_id = ?3 AND source_key = ?4",
                rusqlite::params![patch, rev, id, k],
            )
        });
        if n.unwrap_or(0) > 0 {
            self.emit_rows(&[key]);
        }
    }

    /// Background agents of this chat still running (they keep the worker busy).
    pub(super) fn agents_running(&self) -> bool {
        self.live.lock().unwrap().thread.subagents_running > 0
    }

    /// The worker holds agents or background commands that closing it would kill.
    pub(super) fn holds_work(&self) -> bool {
        self.live.lock().unwrap().thread.holds_work()
    }

    /// Keep the number of running agents beside the chat, for what reads chats from the database
    /// (attention, the idle check, the restart that owes the chat a word). Helm closing ends the
    /// agents too, and that restart must still find them, so nothing is written then.
    pub(super) fn note_helpers(&self) {
        use std::sync::atomic::Ordering;
        let n = self.live.lock().unwrap().thread.subagents_running;
        if self.sh.shutting_down.load(Ordering::SeqCst)
            || self.helpers_noted.swap(n, Ordering::Relaxed) == n
        {
            return;
        }
        let id = self.chat_id.clone();
        self.write(|t| {
            t.execute(
                "INSERT INTO chat_activity(chat_id, last_activity_at, helpers) VALUES (?1, ?2, ?3)
                 ON CONFLICT(chat_id) DO UPDATE SET helpers = excluded.helpers",
                rusqlite::params![id, now(), n],
            )
        });
    }

    /// The worker is gone: no agent of it can still be running.
    pub(super) fn end_running_subagents(&mut self, reason: &str) {
        let ended: Vec<Subagent> = {
            let mut live = self.live.lock().unwrap();
            let t = now();
            let ended = live
                .thread
                .subagents
                .iter_mut()
                .filter(|s| s.status == SubagentStatus::Running)
                .map(|s| {
                    s.status = SubagentStatus::Stopped;
                    s.ended_at = Some(t);
                    s.duration_ms = Some(t - s.started_at);
                    s.error = Some(reason.to_owned());
                    s.clone()
                })
                .collect();
            recount(&mut live.thread);
            ended
        };
        let mut ended = ended;
        for mut s in std::mem::take(&mut self.evicted) {
            s.status = SubagentStatus::Stopped;
            s.ended_at = Some(now());
            s.duration_ms = Some(now() - s.started_at);
            s.error = Some(reason.to_owned());
            ended.push(s);
        }
        for s in &ended {
            self.persist_subagent(s);
        }
    }
}

/// Subagents on the live thread and on their tool row, against the in-process fake worker.
#[cfg(test)]
mod tests {
    use crate::runtime_tests::{harness, FakeWorker, H};
    use serde_json::{json, Value};

    async fn running(h: &mut H) -> (String, FakeWorker) {
        let chat = h.create().await;
        h.send(&chat, "dispatch", "default").await;
        let mut w = h.worker().await;
        w.ready().await;
        let p = w.expect("prompt").await;
        w.respond(
            &p,
            json!({"submissionId": p["submissionId"], "state": "accepted"}),
        )
        .await;
        w.emit(json!({"type": "agent_start"})).await;
        crate::runtime_tests::echo(&w, p["submissionId"].as_str().unwrap()).await;
        h.until("running", |h| h.status(&chat) == "running").await;
        (chat, w)
    }

    /// Starts an Agent call `id` whose call returns at once (a background agent).
    async fn launch(w: &FakeWorker, id: &str) {
        w.emit(json!({"type": "tool_execution_start", "toolCallId": id, "toolName": "Agent", "args": {"description": "Echo alpha"}, "stoppable": false}))
            .await;
        w.emit(json!({"type": "subagent_start", "toolCallId": id, "agentType": "reviewer", "name": "Echo alpha", "description": "Echo alpha", "assignment": "Run echo alpha.", "startedAt": 1}))
            .await;
        w.emit(json!({"type": "tool_execution_end", "toolCallId": id, "toolName": "Agent", "result": {"text": "Async agent launched successfully."}, "isError": false}))
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_running_subagent_pushed_off_the_roster_still_settles_onto_its_row() {
        let mut h = harness();
        let (chat, w) = running(&mut h).await;
        launch(&w, "sa_0").await;
        // The rest only need their roster entry: no tool rows to write.
        for i in 1..31 {
            w.emit(json!({"type": "subagent_start", "toolCallId": format!("sa_{i}"), "name": format!("agent {i}")}))
                .await;
        }
        patiently(&h, "31 launched", |h| {
            h.rt.live_thread(&chat)
                .is_some_and(|t| t.subagents.iter().any(|s| s.tool_call_id == "sa_30"))
        })
        .await;
        let t = h.rt.live_thread(&chat).unwrap();
        assert_eq!(t.subagents.len(), 30);
        assert!(
            t.subagents.iter().all(|s| s.tool_call_id != "sa_0"),
            "the oldest was pushed off"
        );
        w.emit(json!({"type": "subagent_end", "toolCallId": "sa_0", "status": "completed", "report": "done early", "durationMs": 10}))
            .await;
        patiently(&h, "the evicted agent settled on its row", |h| {
            subagent_col(h, "sa_0", ".status") == ["completed"]
        })
        .await;
        assert_eq!(subagent_col(&h, "sa_0", ".report"), ["done early"]);
        assert_eq!(subagent_col(&h, "sa_0", ".name"), ["Echo alpha"]);
        // A report naming a commit that was never made: the chat that started the agent is told.
        crate::claimed::tests::make_repository(&h.work, "one");
        w.emit(json!({"type": "subagent_end", "toolCallId": "sa_1", "status": "completed", "report": "Done in commit 0123456789abcdef."}))
            .await;
        patiently(&h, "the missing commit was told", |h| {
            h.col("SELECT COUNT(*) FROM submissions WHERE text LIKE '%\"agent 1\": commit 0123456789abcdef does not exist%'") == ["1"]
        })
        .await;
    }

    /// `H::until` allows two seconds; this test sends 30 events and is run under heavy load too.
    async fn patiently(h: &H, what: &str, f: impl Fn(&H) -> bool) {
        for _ in 0..1000 {
            if f(h) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    /// A chat whose helper still works is asked to wind it up before it is archived. The user can
    /// archive again to do it at once, or write in the chat to keep it.
    #[tokio::test(start_paused = true)]
    async fn a_chat_is_archived_once_its_helpers_have_wound_up() {
        for how in ["helper ends", "archived again", "user writes"] {
            let mut h = harness();
            crate::runtime_tests::attach_ops_host(&h);
            let (chat, mut w) = running(&mut h).await;
            launch(&w, "sa_1").await;
            w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
                .await;
            h.until("idle", |h| h.status(&chat) == "idle").await;
            let archive = json!({"chatId": chat});
            let r = h.call("chat_archive", archive.clone()).await.unwrap();
            assert_eq!(r["archived"], false, "{how}");
            let ask = w.expect("prompt").await;
            let text = ask["text"].as_str().unwrap();
            assert!(
                text.contains("1 helper is still working for you: \"Echo alpha\""),
                "{text}"
            );
            crate::runtime_tests::ack(&w, &ask).await;
            w.emit(json!({"type": "agent_start"})).await;
            crate::runtime_tests::echo(&w, ask["submissionId"].as_str().unwrap()).await;
            w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
                .await;
            let archived = |h: &H| h.col("SELECT archived FROM chats") == ["1"];
            h.until("asked", |h| h.status(&chat) == "idle").await;
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            assert!(!archived(&h), "{how}: the helper still works");
            match how {
                "helper ends" => {
                    w.emit(json!({"type": "subagent_end", "toolCallId": "sa_1", "status": "completed", "report": "saved"}))
                        .await;
                    patiently(&h, how, archived).await;
                }
                "archived again" => {
                    let r = h.call("chat_archive", archive).await.unwrap();
                    assert_eq!(r["archived"], true);
                }
                _ => {
                    h.send(&chat, "stay, one more thing", "default").await;
                    tokio::time::sleep(crate::windup::WAIT * 2).await;
                    assert!(!archived(&h), "{how}");
                }
            }
        }
    }

    fn subagent_col(h: &H, id: &str, path: &str) -> Vec<String> {
        h.col(&format!(
            "SELECT json_extract(details, '$.subagent{path}') FROM messages WHERE source_key = 't:{id}'"
        ))
    }

    #[tokio::test(start_paused = true)]
    async fn a_subagent_lives_on_the_thread_and_settles_onto_its_tool_row() {
        let mut h = harness();
        let (chat, w) = running(&mut h).await;
        launch(&w, "sa_1").await;
        h.until("tool row ended", |h| {
            h.col("SELECT status FROM messages WHERE source_key = 't:sa_1'") == ["complete"]
        })
        .await;
        let t = h.rt.live_thread(&chat).unwrap();
        assert_eq!(t.subagents.len(), 1);
        assert_eq!(t.subagents[0].agent_type, "reviewer");
        assert_eq!(t.subagents[0].assignment, "Run echo alpha.");
        assert_eq!(t.subagents_running, 1);

        assert_eq!(t.subagents[0].model, None, "no model until it has replied");

        w.emit(json!({"type": "subagent_step", "toolCallId": "sa_1", "tool": "Bash", "text": "echo alpha", "tokens": 1200, "toolUses": 1, "model": "claude-haiku-4-5-20251001"}))
            .await;
        h.until("step on the thread", |h| {
            h.rt.live_thread(&chat).is_some_and(|t| {
                t.subagents[0].step.as_deref() == Some("echo alpha")
                    && t.subagents[0].step_tool.as_deref() == Some("Bash")
                    && t.subagents[0].tokens == Some(1200)
            })
        })
        .await;
        // The first model reported is the one kept.
        w.emit(json!({"type": "subagent_step", "toolCallId": "sa_1", "text": "next", "model": "claude-opus-5-5"}))
            .await;
        h.until("second step on the thread", |h| {
            h.rt.live_thread(&chat)
                .is_some_and(|t| t.subagents[0].step.as_deref() == Some("next"))
        })
        .await;
        assert_eq!(
            h.rt.live_thread(&chat).unwrap().subagents[0]
                .model
                .as_deref(),
            Some("claude-haiku-4-5-20251001")
        );
        assert_eq!(
            subagent_col(&h, "sa_1", ""),
            ["NULL"],
            "a step is never written to the database"
        );

        // The parent's turn ends while its agent works on: idle, with a running subagent.
        w.emit(json!({"type": "agent_settled", "outcome": "complete"}))
            .await;
        h.until("idle", |h| h.status(&chat) == "idle").await;
        assert_eq!(h.rt.live_thread(&chat).unwrap().subagents_running, 1);
        // It still counts as working: for keep-awake, the working list, the idle check, and the
        // word it is owed should Helm close now.
        assert_eq!(h.rt.attention().unwrap().busy, 1);
        assert_eq!(h.rt.active_chats().len(), 1);
        assert_eq!(h.col(crate::schema::OWED_CONTINUATIONS), [chat.as_str()]);
        let waits = h.db.snapshot(crate::triage::helpers_working_sql).unwrap();
        assert_eq!(
            h.col(&format!("SELECT c.id FROM chats c WHERE {waits}")),
            [chat.as_str()]
        );

        let report = "r".repeat(3000);
        w.emit(json!({"type": "subagent_end", "toolCallId": "sa_1", "status": "completed", "report": report, "durationMs": 4200, "tokens": 1500, "toolUses": 2}))
            .await;
        h.until("settled on the row", |h| {
            subagent_col(h, "sa_1", ".status") == ["completed"]
        })
        .await;
        assert_eq!(subagent_col(&h, "sa_1", ".report"), [report.as_str()]);
        assert_eq!(subagent_col(&h, "sa_1", ".durationMs"), ["4200"]);
        assert_eq!(subagent_col(&h, "sa_1", ".tokens"), ["1500"]);
        assert_eq!(
            subagent_col(&h, "sa_1", ".model"),
            ["claude-haiku-4-5-20251001"],
            "the model survives onto the saved row"
        );
        // The tool row keeps its own details beside the subagent's.
        assert_eq!(
            h.col("SELECT json_extract(details, '$.toolArgs') FROM messages WHERE source_key = 't:sa_1'"),
            [r#"{"description":"Echo alpha"}"#]
        );
        let t = h.rt.live_thread(&chat).unwrap();
        assert_eq!(t.subagents_running, 0);
        assert_eq!(h.rt.attention().unwrap().busy, 0);
        assert!(h.col(crate::schema::OWED_CONTINUATIONS).is_empty());
        let s = &t.subagents[0];
        assert_eq!(s.status, crate::types::SubagentStatus::Completed);
        assert_eq!(
            s.report.as_deref().map(str::len),
            Some(2048),
            "the live thread carries a preview"
        );
        assert!(s.report_truncated);
        // The row event carries the settled subagent to the UI. `persist_subagent` emits it after
        // the write it reads back, so the database can show the row before the event is out: wait
        // for the event itself rather than reading the sink the moment the row lands.
        h.until("a message event carries details.subagent", |h| {
            h.events("message").iter().any(|e| {
                e["rows"].as_array().is_some_and(|rows| {
                    rows.iter()
                        .any(|r| r["details"]["subagent"]["status"] == "completed")
                })
            })
        })
        .await;
        let rows: Vec<Value> = h
            .events("message")
            .iter()
            .flat_map(|e| e["rows"].as_array().cloned().unwrap_or_default())
            .filter(|r| r["details"]["subagent"]["status"] == "completed")
            .collect();
        assert!(!rows.is_empty(), "a message event carries details.subagent");
        assert_eq!(rows[0]["details"]["subagent"]["reportTruncated"], false);
        assert_eq!(
            rows[0]["details"]["subagent"]["model"],
            "claude-haiku-4-5-20251001"
        );
        // State saved before the model was recorded still loads, with none.
        let old: crate::types::Subagent =
            serde_json::from_value(json!({"toolCallId": "sa_old", "status": "completed"})).unwrap();
        assert_eq!(old.model, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_local_chats_subagent_shows_the_chats_own_model() {
        let mut h = harness();
        let (chat, w) = running(&mut h).await;
        // A chat on a local model: the server names the model its own way, but everything the
        // chat's agents run goes to that one model, which the chat's id names.
        h.db.write(|tx| {
            tx.execute(
                "UPDATE chats SET model = 'local/strata/qwen3-8b' WHERE id = ?1",
                [&chat],
            )
        })
        .unwrap();
        launch(&w, "sa_3").await;
        launch(&w, "sa_4").await;
        h.until("both on the thread", |h| {
            h.rt.live_thread(&chat)
                .is_some_and(|t| t.subagents_running == 2)
        })
        .await;
        w.emit(json!({"type": "subagent_step", "toolCallId": "sa_3", "text": "hm", "model": "qwen3-8b-q4"}))
            .await;
        h.until("model on the thread", |h| {
            h.rt.live_thread(&chat).is_some_and(|t| {
                t.subagents
                    .iter()
                    .any(|s| s.tool_call_id == "sa_3" && s.model.is_some())
            })
        })
        .await;
        let t = h.rt.live_thread(&chat).unwrap();
        let model = |id: &str| {
            t.subagents
                .iter()
                .find(|s| s.tool_call_id == id)
                .unwrap()
                .model
                .clone()
        };
        assert_eq!(model("sa_3").as_deref(), Some("local/strata/qwen3-8b"));
        assert_eq!(model("sa_4"), None);
        // An end that carries the model fills one a step never did.
        w.emit(json!({"type": "subagent_end", "toolCallId": "sa_4", "status": "completed", "report": "ok", "durationMs": 5, "model": "qwen3-8b-q4"}))
            .await;
        h.until("settled on the row", |h| {
            subagent_col(h, "sa_4", ".status") == ["completed"]
        })
        .await;
        assert_eq!(
            subagent_col(&h, "sa_4", ".model"),
            ["local/strata/qwen3-8b"]
        );
        w.emit(json!({"type": "subagent_end", "toolCallId": "sa_3", "status": "completed", "durationMs": 5}))
            .await;
        h.until("the other settled", |h| {
            subagent_col(h, "sa_3", ".status") == ["completed"]
        })
        .await;
        assert_eq!(
            subagent_col(&h, "sa_3", ".model"),
            ["local/strata/qwen3-8b"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn tool_stop_reaches_a_running_subagent_and_a_worker_exit_stops_the_rest() {
        let mut h = harness();
        let (chat, mut w) = running(&mut h).await;
        launch(&w, "sa_2").await;
        h.until("subagent on the thread", |h| {
            h.rt.live_thread(&chat)
                .is_some_and(|t| t.subagents_running == 1)
        })
        .await;
        // Its Agent call has returned, yet Stop still goes to the worker for the agent.
        let (r, _) = tokio::join!(
            h.call("tool_stop", json!({"chatId": chat, "toolCallId": "sa_2"})),
            async {
                let c = w.expect("stop_tool").await;
                assert_eq!(c["toolCallId"], "sa_2");
                w.respond(&c, json!({"stopped": true})).await;
            }
        );
        assert_eq!(r.unwrap()["stopped"], true);
        // An id that is neither a live tool nor a running agent is refused without asking.
        let refused = h
            .call("tool_stop", json!({"chatId": chat, "toolCallId": "nope"}))
            .await;
        assert!(refused.is_err());

        w.exit().await;
        h.until("stopped on the row", |h| {
            subagent_col(h, "sa_2", ".status") == ["stopped"]
        })
        .await;
        assert_eq!(
            subagent_col(&h, "sa_2", ".error"),
            ["The worker stopped before this agent finished."]
        );
        assert_eq!(h.rt.live_thread(&chat).unwrap().subagents_running, 0);
    }
}
