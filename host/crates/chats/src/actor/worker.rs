//! The chat's worker process: starting one, its first answer, its exit, and what an exit leaves
//! behind. [`Actor::ensure_worker`] is the only way a worker starts.

use super::*;

impl Actor {
    pub(super) fn ensure_worker(&mut self) -> bool {
        // A running worker lists Helm's web search (only) when its launch was offered it. When
        // the user enters or forgets the search key, or flips "Offer in Claude chats", that
        // answer no longer matches the running worker's tool list: close it so the launch below
        // lists the tools again, resuming the same session so the conversation carries over.
        // Never mid-turn: while the chat is working or its background agents are running the
        // relaunch waits for this idle point, so the change lands at the chat's next turn. A
        // chat with no worker needs nothing: its next launch reads the current setting.
        if self.link.is_some()
            && !self.link_closing
            && self.launched_web_tools
                != Some(crate::hostcalls::web_tools_offered(
                    &self.sh,
                    self.launched_local.is_some(),
                ))
        {
            if self.status().is_busy() || self.holds_work() {
                self.relaunch_on_idle = true;
            } else if let Some(l) = &self.link {
                self.link_closing = true;
                l.send(&json!({"type": "shutdown"}));
            }
        }
        // A worker that was told to shut down is winding down: its stdin closes and a prompt
        // handed to it would be lost with it. Drop the closing link (the process is already
        // ending itself) and start a fresh one below, so a send that lands in the gap between a
        // relaunch and the old worker's exit is never left uncertain. Not when a quit or an edit
        // is waiting for that exit: dropping the receiver would lose it, and the quit or the edit
        // would wait for ever. The send stays saved until the exit arrives.
        if self.link_closing && (!self.shutdown_replies.is_empty() || self.edit_waiting) {
            return false;
        }
        if self.link_closing {
            self.link = None;
            self.out = None;
            self.link_closing = false;
            self.ready = false;
            self.deferred.clear();
            if !self
                .sh
                .shutting_down
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                // A retirement the send overtook is off: the chat is working again.
                self.retiring = false;
            }
        }
        if self.link.is_some() {
            return true;
        }
        let Some(chat) = self.chat() else {
            return false;
        };
        let binding = ClaudeBinding::load(&self.sh.cfg.sessions(), &self.chat_id)
            .filter(|b| b.cwd == chat.cwd && b.harness_switch_id.is_none());
        let own = binding.as_ref().and_then(|b| b.native_session_id.clone());
        // A whole-chat fork's first launch resumes its source's session as a new one.
        let fork_of = binding
            .as_ref()
            .filter(|_| own.is_none())
            .and_then(|b| b.fork_of.clone());
        self.native_session = own.clone();
        let fork_session = fork_of.is_some();
        let resume = own.or(fork_of);
        // A resumed session's cost starts from its saved total, which earlier turns already counted.
        self.cost_base = resume
            .as_deref()
            .and_then(|s| {
                self.sh
                    .db
                    .snapshot(|t| crate::turn_usage::baseline(t, s))
                    .ok()
                    .flatten()
            })
            .unwrap_or_default();
        self.relaunch_on_idle = false;
        self.provider_switch_pending = false;
        // A chat on a local model starts the worker for the name its preparation answered (for
        // Ollama, Helm's variant of the model).
        let local = local_of(&chat).map(|(server_id, model)| crate::runtime::LocalSpawn {
            server_id,
            model: self.prepared.take().unwrap_or(model),
            thinking_tokens: crate::local::thinking_tokens(chat.effort.as_deref()),
            server: None,
        });
        self.launched_local = local
            .as_ref()
            .map(|l| (l.server_id.clone(), l.model.clone()));
        // The same lookup the launch makes for its window, without the key (the launch itself
        // reads that off this task).
        self.launched_window = self
            .launched_local
            .as_ref()
            .zip(self.sh.local.get())
            .and_then(|((server, model), seam)| seam.window(server, model));
        self.launched_end_check = chat.end_check.clone();
        self.launched_as = local_of(&chat).map(|(server, model)| crate::local::id(&server, &model));
        self.pictures_warned = false;
        // The launch lists web search on this answer, and the actor remembers it: a send that
        // finds the setting has since changed restarts the worker (above) so the tool list
        // follows the user's settings without making them wait for the next chat.
        let web_tools = crate::hostcalls::web_tools_offered(&self.sh, local.is_some());
        self.launched_web_tools = Some(web_tools);
        let req = SpawnRequest {
            chat_id: self.chat_id.clone(),
            cwd: chat.cwd.clone(),
            model: chat.model.clone(),
            effort: chat.effort.clone(),
            resume_session_id: resume,
            fork_session,
            // The chat's own fast-mode pick, if it has one; the spawner falls back to the
            // runtime file's default.
            fast_mode: chat.fast_mode,
            host: crate::hostcalls::launch(
                &self.sh,
                &self.chat_id,
                &chat.cwd,
                local.is_some(),
                web_tools,
            ),
            local,
        };
        if let Some(t) = self.timeline.as_mut() {
            t.spawn = Some(now());
        }
        // The start itself runs on the blocking pool; a failure comes back as `SpawnFailed`.
        let (link, out) = crate::spawning::spawn_off_actor(&self.sh, req);
        self.link = Some(link);
        self.tree_base = 2;
        self.worker_started = Some(Instant::now());
        self.out = Some(out);
        self.ready = false;
        self.worker_error = None;
        {
            let mut live = self.live.lock().unwrap();
            live.has_worker = true;
            live.context_gen += 1;
            live.local_model = self.launched_local.as_ref().map(|(_, m)| m.clone());
        }
        // get_state goes out first, ahead of anything deferred.
        let id = self.new_id();
        self.pending.insert(id.clone(), Pending::Ready);
        if let Some(l) = &self.link {
            l.send(&json!({"type": "get_state", "id": id}));
        }
        true
    }

    /// The worker never started: nothing reached it, so what it was given waits again, and the run
    /// fails with the reason.
    pub(super) fn on_spawn_failed(&mut self, error: String) {
        log::error!("chat {}: {error}", self.chat_id);
        self.spawn_failed_at = Some(Instant::now());
        self.link = None;
        self.link_closing = false;
        self.out = None;
        self.ready = false;
        self.deferred.clear();
        self.launched_local = None;
        self.launched_as = None;
        {
            let mut live = self.live.lock().unwrap();
            live.has_worker = false;
            live.local_model = None;
        }
        for submission_id in self.drop_requests(&error) {
            self.finish_carry(&submission_id, false);
        }
        self.clear_timer(|t| matches!(t, Timer::Ack(_) | Timer::ModelAck(_)));
        self.fail_run(&error);
        if let Some(s) = self.stopping.take() {
            let status = self.status();
            for r in s.replies {
                let _ = r.send(status);
            }
        }
        for r in self.shutdown_replies.drain(..) {
            let _ = r.send(());
        }
        let quitting = self
            .sh
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst);
        if self.retiring || quitting {
            self.finished = true;
        }
        if std::mem::take(&mut self.edit_waiting) {
            self.apply_edit();
        }
        self.emit_thread();
    }

    pub(super) fn on_ready(&mut self, resp: &Map<String, Value>) {
        if resp.get("success") != Some(&json!(true)) {
            let err = str_of(&Value::Object(resp.clone()), "error")
                .unwrap_or_else(|| "The worker could not start Claude Code.".into());
            self.fail_run(&err);
            self.close_worker_now();
            return;
        }
        if let Some(t) = self.timeline.as_mut() {
            t.ready = Some(now());
            t.launch = resp.get("timing").cloned();
        }
        let data = resp.get("data").cloned().unwrap_or(Value::Null);
        let caps: Capabilities = data
            .get("capabilities")
            .and_then(|c| serde_json::from_value(c.clone()).ok())
            .unwrap_or_default();
        let skills: Vec<SkillInfo> = data
            .get("skills")
            .and_then(|s| serde_json::from_value(s.clone()).ok())
            .unwrap_or_default();
        // Mark the skills that came from Helm's own skills folder (the CLI may show them under a
        // plugin prefix), so the `/` menu can say so; the marked list is what gets cached too.
        let own = helm_skills::skill_names(&self.sh.cfg.profile_dir);
        let skills: Vec<SkillInfo> = skills
            .into_iter()
            .map(|mut s| {
                s.scope = helm_skill_scope(&own, &s.name).to_string();
                s
            })
            .collect();
        {
            let mut live = self.live.lock().unwrap();
            live.thread.capabilities = caps;
            live.skills = skills;
        }
        // A chat on a local model lists that server's models, not Claude's: never cache them.
        let models =
            crate::catalogue::from_get_state(&data).filter(|_| self.launched_local.is_none());
        if let Some(models) = models {
            crate::catalogue::note_versions(&self.sh.cfg.profile_dir, &data);
            if crate::catalogue::store(&self.sh.cfg.profile_dir, models).is_ok() {
                self.emit(ChatEvent::Catalogue {
                    harness: Harness::Claude,
                });
            }
        }
        self.ready = true;
        self.sample_tree_base();
        // Registered start lines (for example `mcp_config`) go ahead of anything deferred.
        let start = crate::hostcalls::start_lines(&self.sh, &self.chat_id);
        for cmd in start.into_iter().chain(std::mem::take(&mut self.deferred)) {
            if let Some(l) = &self.link {
                l.send(&cmd);
            }
        }
        self.emit_thread();
    }

    /// Every message this chat's worker was given and Claude has not read is saved again, for the
    /// worker after it: Claude says when it reads one, so these were not read. Written before the
    /// chat's status, so nobody sees it stopped while they still look on their way. A message the
    /// person stopped before its turn began reads "not sent" instead, and so does everything in
    /// an archived chat.
    pub(super) fn keep_all_unread(&mut self) {
        let id = self.chat_id.clone();
        let stopped = self.stopping.as_ref().is_some_and(|s| !s.switch);
        let opener = self.turn_opener.clone().filter(|_| stopped);
        let archived = self.archived;
        self.write(|t| {
            t.execute(
                "UPDATE submissions
                 SET state = CASE WHEN ?2 OR id = ?3 THEN 'uncertain' ELSE 'saved' END
                 WHERE chat_id = ?1 AND state IN ('dispatching', 'accepted')",
                rusqlite::params![id, archived, opener],
            )
        });
    }

    /// The same for one message the worker did not take or did not answer for.
    pub(super) fn keep_unread(&mut self, sid: &str) {
        let to = if self.archived { "uncertain" } else { "saved" };
        self.write(|t| {
            t.execute(
                "UPDATE submissions SET state = ?1
                 WHERE id = ?2 AND state IN ('dispatching', 'accepted')",
                [to, sid],
            )
        });
    }

    /// End the worker process, and let nothing more go to it even if it outlives that.
    pub(super) fn close_worker_now(&mut self) {
        if let Some(l) = &self.link {
            self.link_closing = true;
            l.terminate();
        }
    }

    /// Forget what was asked of a worker that will not answer any more, telling whoever waits
    /// `why`. The messages it never acknowledged are the caller's to settle.
    pub(super) fn drop_requests(&mut self, why: &str) -> Vec<String> {
        let mut unsent = Vec::new();
        for (_, p) in self.pending.drain() {
            match p {
                Pending::Withdraw { reply, .. } | Pending::ToolStop { reply } => {
                    let _ = reply.send(Err(why.into()));
                }
                Pending::Compact { reply } => {
                    let _ = reply.send(Err(why.into()));
                }
                Pending::Prompt { submission_id } => unsent.push(submission_id),
                _ => {}
            }
        }
        unsent
    }

    pub(super) fn on_exit(&mut self, reason: String) {
        self.stop_ended = false;
        // A launch record must not outlive its worker: the next send would diff against a dead
        // launch and the relaunch would carry the fresh rules twice. The new worker's own launch
        // records again from its prompt build.
        helm_skills::triggers::with_sent(|s| s.end_worker(&self.chat_id));
        // The timers go with the worker, and a verdict could no longer be followed by a nudge.
        self.release_stop_hold(true);
        crate::hostcalls::sweep_tools_dir(&crate::hostcalls::tools_dir(
            &self.sh.cfg.profile_dir,
            &self.chat_id,
        ));
        self.link = None;
        self.link_closing = false;
        self.out = None;
        self.ready = false;
        self.deferred.clear();
        self.launched_local = None;
        self.launched_as = None;
        {
            let mut live = self.live.lock().unwrap();
            live.has_worker = false;
            live.local_model = None;
            // The worker's jobs went with it: a list it never got to clear would read as still
            // running to the waits and the finished-chat sweep.
            live.thread.background_tasks.clear();
        }
        for submission_id in self.drop_requests("the worker stopped") {
            self.finish_carry(&submission_id, false);
        }
        self.timers.clear();
        // A switch waiting on this turn's stop is over.
        let restart = self.switch_restart.take();
        self.switch_at_step = None;
        // A switch's own stop that the worker did not live through still carries the turn on
        // (below), on a fresh worker: the stop was on purpose, so nothing else will.
        let carry = self.switch_continue.take();
        // A self-archive it was holding for the turn's end goes with it.
        crate::selfarchive::forget(&self.chat_id);
        self.keep_all_unread();
        let quitting = self
            .sh
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst);
        // A turn still waiting for its place, or for its local model to be made ready, had not
        // reached the worker that went away: it waits on, and starts a worker of its own.
        let waits = self.run_id.is_none()
            && self.stopping.is_none()
            && !quitting
            && (self.start_wait.is_some()
                || self.prepare.as_ref().is_some_and(|p| p.sid.is_some()));
        if self.status().is_busy() && !waits {
            let error = if quitting {
                helm_core::recovery::INTERRUPTED_ERROR.to_owned()
            } else {
                self.worker_error.clone().unwrap_or(reason)
            };
            // A stop that closed a worker whose turn never began is a stop that worked.
            let closed_for_stop = self.stopping.as_ref().is_some_and(|s| s.close_worker);
            self.end_run(
                Ended::worker_gone(error, self.archived || closed_for_stop)
                    .if_asked(self.stopping.is_some()),
            );
            self.emit_pending();
            if let Some(s) = self.stopping.take() {
                // Stopped on purpose, the worker killed: a roll over the chat asked for is
                // dropped, as it is when the stop ends the turn quietly.
                crate::rollover::turn_stopped(&self.chat_id);
                let carries = !self.archived && !self.retiring && !quitting;
                if let Some(sid) = restart.filter(|_| carries && s.switch) {
                    self.open_again(&sid);
                }
                if let Some(kind) = carry.filter(|_| carries) {
                    self.carry_on(kind);
                }
                self.settle_dropped(s.resend);
                let answer = if s.close_worker {
                    ChatStatus::Stopped
                } else {
                    ChatStatus::Interrupted
                };
                for r in s.replies {
                    let _ = r.send(answer);
                }
            }
        }
        // Before the quit sequence hears the worker is gone, so the app cannot exit first.
        self.end_running_subagents("The worker stopped before this agent finished.");
        for r in self.shutdown_replies.drain(..) {
            let _ = r.send(());
        }
        if std::mem::take(&mut self.edit_waiting) {
            self.apply_edit();
        }
        // Sends that waited for this exit: handed over now (after an edit, into the turn it
        // opened), or left saved for the next start when the app is quitting.
        // Messages a switch kept from this worker go the same way.
        let mut held = std::mem::take(&mut self.held_for_exit);
        held.append(&mut self.held_for_switch);
        if !self
            .sh
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            for sid in held {
                self.dispatch(&sid);
            }
        }
        if self.retiring
            || self
                .sh
                .shutting_down
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            self.finished = true;
        }
        if !quitting {
            self.reopen_held_start();
        }
        self.emit_thread();
    }

    /// The run failed before or outside a turn (spawn failure, refused get_state, model timeout).
    pub(super) fn fail_run(&mut self, error: &str) {
        self.keep_all_unread();
        if self.status().is_busy() {
            self.end_run(Ended::failed(error).if_asked(self.stopping.is_some()));
        }
        self.emit_pending();
    }

    /// Whether a local chat's running worker was launched with another window than its server's
    /// last answer gives now. A window nobody knows now never counts, so a server that does not
    /// say never restarts the worker on every turn; nor does a worker whose background agents or
    /// commands are still running (the next idle turn start looks again).
    pub(super) fn local_window_moved(&self) -> bool {
        if self.holds_work() {
            return false;
        }
        let Some((server, model)) = self.launched_local.as_ref() else {
            return false;
        };
        let Some(seam) = self.sh.local.get() else {
            return false;
        };
        seam.window(server, model)
            .is_some_and(|now| Some(now) != self.launched_window)
    }

    /// Whether the chat's end-of-turn check is another than the running worker was launched with.
    /// As with the window, background work still running puts it off to the next idle turn start.
    pub(super) fn end_check_moved(&self) -> bool {
        !self.holds_work()
            && self
                .sh
                .db
                .snapshot(|tx| crate::end_check::get(tx, &self.chat_id))
                .is_ok_and(|now| now != self.launched_end_check)
    }

    /// Close the idle worker so the next send starts one with the current settings.
    pub(super) fn relaunch_worker(&mut self) {
        self.relaunch_on_idle = false;
        self.provider_switch_pending = false;
        if let Some(l) = &self.link {
            self.link_closing = true;
            l.send(&json!({"type": "shutdown"}));
        }
    }

    /// The call that started last, with its command: the one most likely to say what ended the
    /// worker (a command of the agent's own, say).
    pub(super) fn newest_tool(&self) -> Option<(String, String)> {
        let t = self.tools.values().max_by_key(|t| t.started_at)?;
        let command = serde_json::from_str::<Value>(&t.args)
            .ok()
            .and_then(|a| a.get("command").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| t.args.clone());
        Some((t.name.clone(), command))
    }

    /// What the other chats were running, newest first.
    fn tools_elsewhere(&self) -> Vec<Value> {
        let mut found: Vec<(i64, Value)> = Vec::new();
        for (id, h) in self.sh.actors.lock().unwrap().iter() {
            if *id == self.chat_id {
                continue;
            }
            for t in &h.live.lock().unwrap().thread.live_tools {
                let call = json!({"chatId": id, "tool": t.name, "what": t.summary, "startedAt": t.started_at});
                found.push((t.started_at, call));
            }
        }
        found.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        found.into_iter().take(20).map(|(_, v)| v).collect()
    }

    /// What is known about the worker that just exited, read before [`Self::on_exit`] clears it.
    pub(super) fn exit_facts(
        &self,
        code: Option<i32>,
        signal: Option<i32>,
        by_host: bool,
        job_active: Option<u32>,
        stderr: String,
    ) -> crate::exits::ExitFacts {
        use crate::exits::HostReason;
        let quitting = self
            .sh
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst);
        let host_reason = if quitting {
            Some(HostReason::Quit)
        } else if self.archived {
            Some(HostReason::Archive)
        } else if self.stopping.is_some() || self.stop_ended {
            Some(HostReason::Stop)
        } else if by_host {
            Some(HostReason::Ended)
        } else if self.link_closing
            || self.retiring
            || self.edit_waiting
            || !self.shutdown_replies.is_empty()
        {
            Some(HostReason::Close)
        } else {
            None
        };
        // A worker whose Claude Code died first reports the turn's end before its own, which clears
        // the calls: what that end cut off still says what was running.
        let last_tool = self.newest_tool().or_else(|| {
            let (at, tool) = self.tool_cut.clone()?;
            (at.elapsed() < std::time::Duration::from_secs(10)).then_some(tool)
        });
        let elsewhere = match host_reason {
            None => self.tools_elsewhere(),
            Some(_) => Vec::new(),
        };
        // Claude had read the prompt that opened the turn (a turn it opened by itself has none).
        let prompt_read = self.turn_opener.as_deref().is_none_or(|sid| {
            self.submission(sid).is_some_and(|s| {
                matches!(
                    s.state,
                    SubmissionState::Delivered | SubmissionState::Complete
                )
            })
        });
        let chat = self.chat();
        crate::exits::ExitFacts {
            chat_id: self.chat_id.clone(),
            at_ms: now(),
            code,
            signal,
            host_reason,
            worker_error: self.worker_error.clone(),
            job_active,
            stderr,
            last_tool,
            elsewhere,
            uptime_ms: self.worker_started.map(|t| t.elapsed().as_millis() as i64),
            model: self
                .launched_local
                .as_ref()
                .map(|(_, m)| m.clone())
                .or_else(|| chat.as_ref().and_then(|c| c.model.clone())),
            provider: self.launched_local.as_ref().map(|(s, _)| s.clone()),
            turn_open: self.status().is_busy(),
            prompt_read,
            run_id: self.run_id.clone(),
            launch_path: Some(
                self.sh
                    .cfg
                    .profile_dir
                    .join("workers")
                    .join(&self.chat_id)
                    .join("launch.json"),
            ),
            cwd: chat.map(|c| c.cwd),
        }
    }

    /// Remember how many processes the worker's group holds now, as what the chat's own helpers
    /// account for ([`Self::tree_base`]). Never below the worker and the CLI themselves.
    pub(super) fn sample_tree_base(&mut self) {
        let now = self.link.as_ref().and_then(|l| l.tree_size()).unwrap_or(0);
        self.tree_base = self.tree_base.max(now).max(2);
    }
}
