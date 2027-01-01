//! A run from its row to its end. Every end goes through [`Actor::end_run`] with an
//! [`Ended`](crate::outcome::Ended); [`Actor::settle`] is the end of a turn the worker reports,
//! and [`Actor::on_quiet`] what happens once nothing runs any more.

use super::*;

impl Actor {
    pub(super) fn open_run(&mut self) {
        if self.run_id.is_some() {
            return;
        }
        let run = self.new_run_id();
        let id = self.chat_id.clone();
        let chat = self.chat();
        self.write(|t| Self::insert_run(t, &run, &id, chat.as_ref()));
    }

    /// Start a run in memory: the caller writes the row (see `insert_run`).
    pub(super) fn new_run_id(&mut self) -> String {
        // Whatever starts a turn ends a hold on the one before.
        self.release_stop_hold(true);
        self.last_output = Instant::now();
        self.stop_ended = false;
        // A request to archive the chat was made for the end of the turn before.
        crate::selfarchive::forget(&self.chat_id);
        let run = uuid::Uuid::new_v4().to_string();
        self.run_id = Some(run.clone());
        run
    }

    pub(super) fn insert_run(
        t: &rusqlite::Transaction<'_>,
        run: &str,
        chat_id: &str,
        chat: Option<&ChatRecord>,
    ) -> rusqlite::Result<()> {
        t.execute(
            "INSERT INTO runs(id, chat_id, cwd, model, thinking, status, started_at) VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)",
            rusqlite::params![
                run,
                chat_id,
                chat.map(|c| c.cwd.clone()),
                chat.and_then(|c| c.model.clone()),
                chat.and_then(|c| c.effort.clone()),
                now()
            ],
        )
        .map(|_| ())
    }

    /// Close the run, finish any live rows and tools, clear interactions, set the chat status.
    pub(super) fn end_run(&mut self, ended: Ended) {
        let Ended {
            outcome,
            status,
            error,
            failed,
        } = ended;
        crate::timeline::finish(
            &mut self.timeline,
            &self.sh.cfg.profile_dir,
            &self.chat_id,
            None,
        );
        self.flush_rows(true);
        let now_up = self.made.elapsed();
        if let Some(place) = &mut self.place {
            place.left(now_up);
        }
        // A worker that went away in the middle of a retry never says how it ended.
        if let Some(attempt) = self.retrying {
            self.end_retry(RetryState::Cancelled, attempt);
        }
        let keys: Vec<String> = self.stream.keys().cloned().collect();
        for key in &keys {
            let id = self.chat_id.clone();
            let k = key.clone();
            self.write(|t| {
                t.execute(
                    "UPDATE messages SET status = 'interrupted' WHERE chat_id = ?1 AND source_key = ?2 AND status = 'streaming'",
                    [&id, &k],
                )
            });
        }
        self.stream.clear();
        self.turn_opened_by = None;
        self.turn_acted = false;
        self.turn_outputs = 0;
        if self.state.is_some() {
            self.publish_state(None);
        }
        let tool_keys: Vec<String> = self.tools.keys().map(|t| format!("t:{t}")).collect();
        for key in &tool_keys {
            let id = self.chat_id.clone();
            let k = key.clone();
            self.write(|t| {
                t.execute(
                    "UPDATE messages SET status = 'interrupted' WHERE chat_id = ?1 AND source_key = ?2 AND status = 'streaming'",
                    [&id, &k],
                )
            });
        }
        if let Some(tool) = self.newest_tool() {
            self.tool_cut = Some((Instant::now(), tool));
        }
        self.tools.clear();
        let mut all = keys;
        all.extend(tool_keys);
        self.emit_rows(&all);
        let run = self.run_id.take();
        let quitting = self
            .sh
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst);
        // When the app is quitting the next start carries the chat on.
        let failed = failed && !quitting && !self.archived;
        let over = !failed && !quitting && !status.is_busy();
        if run.is_some() || over {
            let (rs, id) = (outcome.as_str(), self.chat_id.clone());
            let run = run.clone();
            self.write(|t| {
                if let Some(run) = run {
                    t.execute(
                        "UPDATE runs SET status = ?1, ended_at = ?2 WHERE id = ?3",
                        rusqlite::params![rs, now(), run],
                    )?;
                }
                if over {
                    crate::recovery::settled(t, &id, outcome, now())?;
                }
                Ok(())
            });
        }
        if failed {
            crate::recovery::failed(
                &self.sh,
                &self.chat_id,
                error.as_deref().unwrap_or_default(),
                run.as_deref(),
                now(),
            );
        }
        {
            let mut live = self.live.lock().unwrap();
            live.thread.interactions.clear();
            live.thread.compacting = None;
            live.thread.loading = None;
        }
        // Held cards went with them: no hold timer may fire for a card that no longer exists.
        self.clear_timer(|t| {
            matches!(
                t,
                Timer::GateDeadline(_) | Timer::StartReady | Timer::ServerDown
            )
        });
        self.set_status(status, error.as_deref());
        self.save_binding();
        self.emit_thread();
        if !status.is_busy() {
            self.card_freed();
        }
    }

    /// A local chat left its working status, however its turn ended (it finished, was stopped,
    /// or its model could not be made ready): an automatic send to a chat on another local
    /// server waited for the graphics card meanwhile and may go now.
    pub(super) fn card_freed(&self) {
        let local = self.launched_on_card() || {
            let id = self.chat_id.clone();
            self.sh
                .db
                .snapshot(|t| {
                    t.query_row(
                        &format!(
                            "SELECT {} FROM chats WHERE id = ?1",
                            crate::local::on_card_sql("provider")
                        ),
                        [&id],
                        |r| r.get::<_, bool>(0),
                    )
                })
                .unwrap_or(false)
        };
        if local {
            let rt = crate::runtime::ChatRuntime {
                sh: self.sh.clone(),
            };
            let handle = rt.handle().clone();
            handle.spawn_blocking(move || crate::submit::turn_ended_on_card(&rt));
        }
    }

    /// A clean finish: write the completion, announce it once, refresh the chat and attention.
    pub(super) fn complete_turn(&mut self) {
        let id = self.chat_id.clone();
        let done = self
            .write(|t| crate::manage::record_completion(t, &id, now()))
            .flatten();
        if let Some(c) = done {
            self.emit(ChatEvent::Completion { completion: c });
        }
        self.emit_chat();
        crate::attention::publish(&self.sh);
    }

    /// Everything saved and unsent goes to Claude, in order: the first message opens the next turn,
    /// the rest are steered in at its first boundary. After a Stop, that is what Claude had not
    /// read; nothing is held and nothing is dropped.
    pub(super) fn settle_dropped(&mut self, resend: bool) {
        let chat = self.chat_id.clone();
        if self.archived || !resend {
            // An archived chat sends nothing, and neither does a stop that asked for none: what
            // Claude had not read reads "not sent", so the text can be taken back (after a
            // restore, for an archived chat). What waits for a roll over is not part of it: that
            // goes to the successor, or to this chat when there is none.
            let ids: Vec<(String, String)> = self
                .sh
                .db
                .snapshot(|t| {
                    let mut st = t.prepare(
                        "SELECT id, state FROM submissions
                         WHERE chat_id = ?1 AND state IN ('saved', 'accepted')",
                    )?;
                    let rows = st.query_map([&chat], |r| Ok((r.get(0)?, r.get(1)?)))?;
                    rows.collect::<rusqlite::Result<_>>()
                })
                .unwrap_or_default();
            for (sid, state) in &ids {
                let waits = !self.archived
                    && state == "saved"
                    && crate::rollover::holds(&self.sh.db, &chat, sid);
                if !waits {
                    self.write(|t| {
                        t.execute(
                            "UPDATE submissions SET state = 'uncertain' WHERE id = ?1",
                            [sid],
                        )
                    });
                }
            }
            self.emit_pending();
            return;
        }
        let quitting = self
            .sh
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst);
        if quitting || self.retiring {
            return; // still saved: the next start sends them
        }
        let ids: Vec<String> = self
            .sh
            .db
            .snapshot(|t| {
                let mut st = t.prepare(
                    "SELECT id FROM submissions
                     WHERE chat_id = ?1 AND state = 'saved' ORDER BY created_at, rowid LIMIT 100",
                )?;
                let rows = st.query_map([&chat], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()
            })
            .unwrap_or_default();
        let going: Vec<&String> = ids
            .iter()
            .filter(|sid| !crate::rollover::holds(&self.sh.db, &chat, sid))
            .collect();
        for (i, sid) in going.into_iter().enumerate() {
            // The first opens the turn; the rest are read at its first boundary, in order.
            let mode = if i == 0 { "prompt" } else { "steer" };
            self.write(|t| {
                t.execute(
                    "UPDATE submissions SET mode = ?1 WHERE id = ?2",
                    rusqlite::params![mode, sid],
                )
            });
            self.dispatch(sid);
        }
    }

    /// The turn has settled, or the last background agent or command ended: a relaunch held for this point
    /// runs once nothing is left running, and the idle-worker cap is applied.
    pub(super) fn on_quiet(&mut self) {
        self.on_quiet_after(false);
    }

    /// [`Self::on_quiet`]; `stopped` says the turn that ended was stopped on purpose, which
    /// cancels a roll over waiting for the turn's end rather than starting one.
    pub(super) fn on_quiet_after(&mut self, stopped: bool) {
        if self.status().is_busy() {
            return;
        }
        // A self-archive held for this turn's end: carried out if the turn went well, dropped
        // when it was stopped on purpose or a message is waiting to be answered.
        if stopped {
            crate::selfarchive::forget(&self.chat_id);
        } else if self.message_waiting().unwrap_or(false) {
            self.stay_for_message();
        } else {
            match crate::selfarchive::on_turn_end(&self.sh, &self.chat_id) {
                Some(Leaving::Archived) => {
                    self.notify_parent_left();
                    return; // the archive closes the worker
                }
                Some(Leaving::StaysOpen) if self.status() == ChatStatus::Idle => {
                    self.complete_turn();
                    self.notify_parent_unreported();
                }
                _ => {}
            }
        }
        if self.retiring && !self.finished {
            // An archived chat's turn is over: close its worker (on_exit ends the actor).
            if let Some(l) = &self.link {
                // Closing, so a send arriving before the exit starts a fresh worker rather than
                // reaching this one.
                self.link_closing = true;
                l.send(&json!({"type": "shutdown"}));
            } else {
                self.finished = true;
            }
            return;
        }
        if self.relaunch_on_idle && !self.holds_work() {
            self.relaunch_worker();
        }
        // A chat that has grown past the roll-over setting is asked for a hand-off right here,
        // while it is quiet (helm-chats' rollover). Cheap reads; it never interrupts a turn.
        if stopped {
            crate::rollover::turn_stopped(&self.chat_id);
        } else {
            crate::rollover::on_turn_end(&self.sh, &self.chat_id);
        }
        crate::runtime::ChatRuntime {
            sh: self.sh.clone(),
        }
        .retire_idle_over_cap();
    }

    /// A message reached the chat while it was closing: it is answered, and the chat stays open.
    pub(super) fn stay_for_message(&mut self) {
        if crate::selfarchive::forget(&self.chat_id) {
            self.context_row(ContextKind::Notice, crate::selfarchive::STAYS_FOR_MESSAGE);
        }
    }

    /// A sign-in style failure while a Claude plan window reads used up is the limit, not a
    /// sign-in problem: the chat's error says so (and is not retried).
    pub(super) fn limit_notice_for(&self, error: String) -> String {
        if self.launched_local.is_some() {
            return error;
        }
        let shut = helm_core::plan_limits::claude_shut(&self.sh.db, now());
        crate::outage::plan_limit_error(&chrono::Local, &error, shut).unwrap_or(error)
    }

    /// The turn is over (`agent_settled`, or a forced end).
    pub(super) fn settle(&mut self, outcome: TurnOutcome, error: Option<String>) {
        self.clear_timer(|t| matches!(t, Timer::StopDeadline | Timer::WaitLimit(_)));
        let stopping = self.stopping.take();
        let chat = self.chat_id.clone();
        if stopping.is_none() && self.send_again_after_late_refusal(outcome, error.as_deref()) {
            return; // the message that opens the next turn is still on its way
        }
        let unanswered = self.taken_this_run(outcome);
        // Delivered and turn-opening submissions of this turn are complete.
        self.write(|t| {
            t.execute(
                "UPDATE submissions SET state = 'complete' WHERE chat_id = ?1
                 AND (state = 'delivered' OR (state = 'accepted' AND mode != 'steer'))",
                [&chat],
            )
        });
        // Only this run's steers: one left over from an earlier worker or run is not coming, and
        // counting it would keep the chat running after every later turn.
        let run = self.run_id.clone();
        let unread_steers: i64 = self
            .sh
            .db
            .snapshot(|t| {
                t.query_row(
                    "SELECT count(*) FROM submissions s
                     JOIN submission_meta m ON m.submission_id = s.id
                     WHERE s.chat_id = ?1 AND s.state = 'accepted' AND s.mode = 'steer'
                       AND m.run_id = ?2",
                    rusqlite::params![chat, run],
                    |r| r.get(0),
                )
            })
            .unwrap_or(0);
        match stopping {
            Some(stop) => {
                let error = error.or_else(|| self.worker_error.clone());
                self.end_run(Ended::settled(outcome, error, true, self.archived));
                self.stop_ended = true;
                // The stop's answer is how the turn ended; what Claude had not read is sent
                // again right after, which may open the next turn at once.
                let final_status = self.status();
                // The turn moves to the new model only when the switch alone stopped it: an
                // archive, a quit or a Stop that joined its stop ends the turn here, and the
                // switch takes effect at the next send (`provider_switch_pending` stays).
                let quitting = self
                    .sh
                    .shutting_down
                    .load(std::sync::atomic::Ordering::SeqCst);
                let carries = stop.switch && !self.archived && !self.retiring && !quitting;
                let cut = outcome.is_cut();
                // A provider switch stopped a quiet turn to restart it: its opening message
                // goes out first, on the new worker the dispatch below starts. If the turn
                // actually finished before the stop landed, its answer stands and nothing is
                // sent again — the worker relaunches at this quiet point instead.
                if let Some(sid) = self.switch_restart.take().filter(|_| carries) {
                    if cut {
                        // The stopped turn may have read it already.
                        self.open_again(&sid);
                    } else {
                        self.relaunch_on_idle = true;
                    }
                }
                // A switch stopped the turn at its step: a note from Helm carries it on, on the
                // new provider's fresh worker. A turn that finished before the stop landed
                // stands, and a new provider's worker starts at this quiet point instead. A
                // stop of the user's own while a switch waited ends the wait the same way.
                self.switch_at_step = None;
                if let Some(kind) = self.switch_continue.take().filter(|_| carries) {
                    if cut {
                        self.carry_on(kind);
                    } else if kind == StepSwitch::Provider {
                        self.relaunch_on_idle = true;
                    }
                }
                self.settle_dropped(stop.resend);
                if stop.resend {
                    self.release_held_for_switch();
                } else {
                    let held = std::mem::take(&mut self.held_for_switch);
                    self.give_back(held);
                }
                self.emit_pending();
                for r in stop.replies {
                    let _ = r.send(final_status);
                }
            }
            None => {
                if outcome == TurnOutcome::Complete && unread_steers > 0 {
                    // An unread steer opens the CLI's next turn by itself; keep the chat running.
                    self.stay_for_message();
                    self.flush();
                    return;
                }
                if self.resend_on_family_model(outcome, error.as_deref(), &unanswered) {
                    return; // the same turn, opened again
                }
                let error = error.or_else(|| self.worker_error.clone());
                let mut ended = Ended::settled(outcome, error, false, self.archived);
                ended.error = ended.error.map(|e| self.limit_notice_for(e));
                self.end_run(ended);
                self.emit_pending();
                // A chat that archives itself is leaving: its turn is not judged as a stop, and
                // its finish is announced only if it stays open after all ([`Self::on_quiet_after`]).
                if outcome == TurnOutcome::Complete
                    && !crate::selfarchive::asked(&self.chat_id)
                    && !self.stop_hold_offer(run)
                {
                    self.complete_turn();
                    self.notify_parent_unreported();
                    self.check_tool_call_text();
                }
                // The turn ended by itself while a switch waited for its next step: the change
                // lands at this idle point instead, and what the switch held opens the next turn.
                self.switch_at_step = None;
                self.release_held_for_switch();
            }
        }
        if matches!(outcome, TurnOutcome::Complete | TurnOutcome::Stopped) {
            if let (Some((server, model)), Some(local)) =
                (self.launched_local.as_ref(), self.sh.local.get())
            {
                local.finished(&self.chat_id, server, model);
            }
        }
        self.reopen_held_start();
        if !self.status().is_busy() {
            self.on_quiet_after(outcome == TurnOutcome::Stopped);
        }
    }

    /// The messages this run gave Claude that no turn has answered, oldest first, each with
    /// whether Claude has read it. Only a turn that failed asks; empty otherwise.
    pub(super) fn taken_this_run(&self, outcome: TurnOutcome) -> Vec<(String, bool)> {
        let Some(run) = self
            .run_id
            .as_ref()
            .filter(|_| outcome == TurnOutcome::Error)
        else {
            return Vec::new();
        };
        self.sh
            .db
            .snapshot(|t| {
                let mut st = t.prepare(
                    "SELECT s.id, s.state = 'delivered' FROM submissions s
                     JOIN submission_meta m ON m.submission_id = s.id
                     WHERE s.chat_id = ?1 AND m.run_id = ?2
                       AND s.state IN ('dispatching', 'accepted', 'delivered')
                     ORDER BY s.created_at, s.rowid",
                )?;
                let rows = st.query_map([&self.chat_id, run], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<_>>()
            })
            .unwrap_or_default()
    }
}
