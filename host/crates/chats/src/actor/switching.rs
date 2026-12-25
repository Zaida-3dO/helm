//! Changing the model, the effort or the provider of a chat, also in the middle of a turn: at once
//! when nothing runs, else at the turn's next step; and moving off a model that has gone.

use super::*;

impl Actor {
    pub(super) fn apply_model(&mut self, mut model: Option<String>, effort: Option<String>) {
        if model.is_some() {
            // The model changed: anything made ready for the old one does not carry over.
            self.prepared = None;
        }
        if self.link.is_none() {
            return; // the next launch carries it
        }
        if model.is_some()
            && model == self.launched_as
            && (self.switch_at_step == Some(StepSwitch::Provider) || self.provider_switch_pending)
            && self.switch_continue.is_none()
            && self.switch_restart.is_none()
        {
            // Back to the local model the worker runs, before a switch away from it took effect:
            // no switch is needed any more, and what it held goes to the running turn. Only a new
            // effort, if one came with it, is left to tell the worker.
            if self.switch_at_step == Some(StepSwitch::Provider) {
                self.switch_at_step = None;
            }
            self.provider_switch_pending = false;
            self.relaunch_on_idle = false;
            self.release_held_for_switch();
            model = None;
        }
        if model.is_some()
            && (self.launched_local.is_some()
                || model
                    .as_deref()
                    .is_some_and(|m| crate::local::split(m).is_some()))
        {
            // A local chat's model is part of its launch, and a worker started for one
            // provider cannot simply be retold to use the other: start a new worker,
            // which resumes the same session binding so the conversation carries
            // over — now when nothing runs, otherwise at the running turn's next step
            // (or, with only background work left, the next idle point). An
            // effort-only change is not a provider change: it falls through to the
            // live retelling below, where the worker turns the new effort into the
            // local model's thinking budget without a respawn.
            if self.status().is_busy() || self.holds_work() {
                if self.holds_work()
                    || !self.turn_quiet()
                    || self.turn_opened_by.is_none()
                    || self.turn_acted
                {
                    // Something is in flight, or the turn has already replied or run a tool
                    // (starting it again would repeat what it did). A running turn is stopped at
                    // its next step and carried on there on the new model; otherwise the change
                    // lands at the next idle point.
                    self.relaunch_on_idle = true;
                    self.provider_switch_pending = true;
                    if self.status() == ChatStatus::Running {
                        self.switch_at_step = Some(StepSwitch::Provider);
                        self.switch_if_safe();
                    }
                } else {
                    // The turn is open but nothing is running: for a local chat this is the
                    // wait in the model server's queue, which is not work in progress. Stop
                    // the turn now and send its opening message again on the new model,
                    // rather than letting the queued request answer on the old one.
                    self.context_row(
                        ContextKind::Notice,
                        "The model was changed: the turn stops now and starts again on the new model.",
                    );
                    self.switch_restart = self.turn_opened_by.clone();
                    self.provider_switch_pending = true;
                    self.stop_for_switch();
                }
            } else {
                self.relaunch_worker();
            }
            return;
        }
        if model.is_some() && self.switch_at_step == Some(StepSwitch::Provider) {
            // Back to the provider the worker runs on before the switch took effect: no switch
            // is needed any more, and what it held goes to the running turn.
            self.switch_at_step = None;
            self.provider_switch_pending = false;
            self.release_held_for_switch();
        }
        // The running worker takes these at once: Claude Code reads the model and effort afresh
        // for its next request, so the step after the tool calls now running already has them.
        if let Some(m) = model {
            let id = self.request(json!({"type": "set_model", "model": m}), Pending::Model);
            let lim = self.sh.cfg.limits.model_ack;
            self.add_timer(lim, Timer::ModelAck(id));
        }
        if let Some(e) = effort {
            let id = self.request(
                json!({"type": "set_thinking_level", "level": e}),
                Pending::Model,
            );
            let lim = self.sh.cfg.limits.model_ack;
            self.add_timer(lim, Timer::ModelAck(id));
            // Except a local chat's thinking budget, which a turn keeps to its end: a running
            // turn is carried over into a new one at its next step, which starts with the budget.
            if self.launched_local.is_some()
                && self.status() == ChatStatus::Running
                && self.switch_at_step.is_none()
                && self.switch_continue.is_none()
                && self.switch_restart.is_none()
            {
                if self.turn_quiet()
                    && !self.turn_acted
                    && self.turn_opened_by.is_some()
                    && !self.agents_running()
                {
                    // Nothing has happened in the turn yet: it waits in the model server's queue
                    // with its request already sent. Stopping it would only send it to the back
                    // of that queue, so the new effort lands at the next turn instead.
                    self.context_row(
                        ContextKind::Notice,
                        "The effort was changed: it applies from the next turn, since this one is already waiting at the model server.",
                    );
                } else {
                    self.switch_at_step = Some(StepSwitch::Effort);
                    self.switch_if_safe();
                }
            }
        }
    }

    /// A switch waits on the running turn ([`StepSwitch`]), and this is the moment it can act:
    /// no tool call, subagent, card or compaction is running, so the model is writing or waiting
    /// at its server and nothing that is in progress is cut off. The turn is stopped here; once
    /// the stop settles, [`Self::carry_on`] opens the turn that continues it. Called when the
    /// change arrives and after every worker record while it waits.
    pub(super) fn switch_if_safe(&mut self) {
        let Some(kind) = self.switch_at_step else {
            return;
        };
        if self.status() != ChatStatus::Running
            || self.stopping.is_some()
            || !self.tools.is_empty()
            || self.agents_running()
            // A new provider needs a new worker, which would kill a command still running.
            || (matches!(kind, StepSwitch::Provider) && self.holds_work())
        {
            return;
        }
        {
            let live = self.live.lock().unwrap();
            if !live.thread.interactions.is_empty() || live.thread.compacting.is_some() {
                return;
            }
        }
        self.switch_at_step = None;
        self.switch_continue = Some(kind);
        let chat = self.chat();
        let text = match kind {
            StepSwitch::Provider => {
                let to = chat.as_ref().and_then(|c| c.model.clone());
                let to = to.map_or_else(
                    || "the default model".to_owned(),
                    |m| crate::local::words(self.sh.local.get().cloned(), &m),
                );
                format!(
                    "The model was changed to {to}: the turn carries on there from its last step."
                )
            }
            StepSwitch::Effort => {
                let to = chat
                    .and_then(|c| c.effort)
                    .unwrap_or_else(|| "default".into());
                format!("The effort was changed to {to}: the turn carries on with it from its last step.")
            }
        };
        self.context_row(ContextKind::Notice, &text);
        self.stop_for_switch();
    }

    /// The stop a switch makes to carry the turn on. It is marked as the switch's own only when it
    /// starts a stop: one joining a stop already under way belongs to whoever asked first.
    pub(super) fn stop_for_switch(&mut self) {
        let joins = self.stopping.is_some();
        let (tx, _rx) = oneshot::channel();
        self.stop(tx, true);
        if !joins {
            if let Some(s) = self.stopping.as_mut() {
                s.switch = true;
            }
        }
    }

    /// Open the turn that continues one a switch stopped at its step: one note from Helm, asking
    /// the model to carry on where the stopped turn left off. It goes through the normal send
    /// path, so a new provider gets its fresh worker (resuming the same session) for it.
    pub(super) fn carry_on(&mut self, kind: StepSwitch) {
        let sid = uuid::Uuid::new_v4().to_string();
        let chat = self.chat_id.clone();
        let saved = self.write(|t| {
            crate::submit::insert_submission(
                t,
                &crate::submit::NewSubmission {
                    id: &sid,
                    chat_id: &chat,
                    text: kind.carry_on_text(),
                    mode: SubmissionMode::Prompt,
                    state: SubmissionState::Saved,
                    origin: SubmissionOrigin::App,
                    priority: None,
                    kind: None,
                    now: now(),
                },
            )
        });
        if saved.is_some() {
            self.dispatch(&sid);
        }
    }

    /// Hand over the messages a switch held back, in the order they were sent.
    pub(super) fn release_held_for_switch(&mut self) {
        for sid in std::mem::take(&mut self.held_for_switch) {
            self.dispatch(&sid);
        }
    }

    /// Nothing is in flight: no tool call running and no message being generated. A turn in
    /// this state is waiting — at the model server's queue, or between requests — not working,
    /// so a provider change need not wait for it.
    pub(super) fn turn_quiet(&self) -> bool {
        self.tools.is_empty() && self.stream.is_empty()
    }

    /// A turn Claude refused because its model has gone, before anything was answered or done: move
    /// the chat to the family's newest model, say so in one line, and send the turn's message
    /// again, followed by what else this run had given Claude (`unanswered`). The chat stays busy
    /// throughout, so nothing that waits for the turn to end sees an end. `false` leaves the failed
    /// turn to end as any other.
    pub(super) fn resend_on_family_model(
        &mut self,
        outcome: TurnOutcome,
        error: Option<&str>,
        unanswered: &[(String, bool)],
    ) -> bool {
        let refused = error
            .filter(|_| outcome == TurnOutcome::Error)
            .and_then(crate::model_refusal::refused_by_turn);
        let (Some(refused), Some(sid)) = (refused, self.turn_opened_by.clone()) else {
            return false;
        };
        // The one thing the turn began must be the refusal itself.
        let refusal_row = self
            .last_error_row
            .as_deref()
            .is_some_and(|k| k.starts_with(&self.msg_key("")));
        let nothing_else = self.turn_outputs == 0 || (self.turn_outputs == 1 && refusal_row);
        let quitting = self
            .sh
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst);
        if !nothing_else
            || self.refused_once.as_deref() == Some(sid.as_str())
            || self.launched_local.is_some()
            || self.link.is_none()
            || self.link_closing
            || self.edit_waiting
            || self.archived
            || self.retiring
            || quitting
        {
            return false;
        }
        let Some((from, to)) = self.model_after_refusal(refused) else {
            return false;
        };
        self.refused_once = Some(sid.clone());
        if refusal_row {
            self.mark_retry(RetryState::Retried, 1);
        }
        let others = || unanswered.iter().filter(|(id, _)| *id != sid);
        // A message Claude has not read opens its next turn by itself, on the model that has gone,
        // before the change can reach it. So that worker is closed, and everything goes to a new
        // one in its order. Not while something the chat started still runs in the old worker:
        // that would end with it.
        let restart = others().any(|(_, read)| !read) && !self.holds_work();
        let again: Vec<String> = std::iter::once(sid.clone())
            .chain(
                others()
                    .filter(|(_, read)| *read || restart)
                    .map(|(id, _)| id.clone()),
            )
            .collect();
        self.end_run(Ended::starts_again(outcome));
        if restart {
            for unsent in self.drop_requests("the worker is starting again") {
                self.finish_carry(&unsent, false);
            }
            self.clear_timer(|t| matches!(t, Timer::Ack(_) | Timer::ModelAck(_)));
            self.relaunch_worker();
        }
        self.move_to_model(&from, &to, true);
        self.write(|t| {
            for (i, id) in again.iter().enumerate() {
                let mode = if i == 0 { "prompt" } else { "steer" };
                t.execute(
                    "UPDATE submissions SET state = 'saved', mode = ?1 WHERE id = ?2",
                    [mode, id],
                )?;
            }
            Ok(())
        });
        self.opening = Some(sid);
        for id in &again {
            self.dispatch(id);
        }
        true
    }

    /// A message that was already on its way when Claude refused the chat's model opened its turn on
    /// that model all the same, and was refused in its turn. The chat has moved on since, and the
    /// message that opens its next turn is still to come: this one follows it, once.
    pub(super) fn send_again_after_late_refusal(
        &mut self,
        outcome: TurnOutcome,
        error: Option<&str>,
    ) -> bool {
        let late = error
            .filter(|_| outcome == TurnOutcome::Error && !self.archived && self.link.is_some())
            .and_then(crate::model_refusal::refused_by_turn)
            .zip(self.left_model.as_deref())
            .is_some_and(|(refused, left)| {
                crate::model_refusal::replacement(left, refused).is_some()
            });
        if !late {
            return false;
        }
        let read: Vec<String> = self
            .sh
            .db
            .snapshot(|t| {
                let mut st = t.prepare(
                    "SELECT id FROM submissions WHERE chat_id = ?1 AND state = 'delivered'
                     ORDER BY created_at, rowid",
                )?;
                let rows = st.query_map([&self.chat_id], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()
            })
            .unwrap_or_default();
        let again: Vec<String> = read
            .into_iter()
            .filter(|id| !self.late_again.contains(id))
            .collect();
        if again.is_empty() {
            return false;
        }
        log::info!(
            "chat {}: {} message(s) had still gone to the model that was refused; sending them again",
            self.chat_id,
            again.len()
        );
        self.flush_rows(true);
        self.write(|t| {
            for id in &again {
                t.execute(
                    "UPDATE submissions SET state = 'saved', mode = 'steer' WHERE id = ?1",
                    [id],
                )?;
            }
            Ok(())
        });
        self.late_again.extend(again.iter().cloned());
        for id in &again {
            self.dispatch(id);
        }
        true
    }

    /// Claude Code would not change to the model the chat was just set to, and still runs the one
    /// before: the chat moves to the family's newest instead of naming a model it is not on. Any
    /// other failure to change stays as it was. Whether the chat moved.
    pub(super) fn model_change_refused(&mut self, error: &str) -> bool {
        let refused = crate::model_refusal::refused_by_change(error);
        let Some((from, to)) = refused.and_then(|m| self.model_after_refusal(m)) else {
            return false;
        };
        self.move_to_model(&from, &to, false);
        true
    }

    /// The chat's model and the one it moves to, when `refused` is the chat's own.
    pub(super) fn model_after_refusal(&self, refused: &str) -> Option<(String, String)> {
        let from = self.chat()?.model?;
        let to = crate::model_refusal::replacement(&from, refused)?;
        Some((from, to))
    }

    /// Set the chat to `to` because Claude refused `from`, and tell the worker.
    pub(super) fn move_to_model(&mut self, from: &str, to: &str, resent: bool) {
        log::warn!("chat {}: {from} was refused, moving to {to}", self.chat_id);
        self.left_model = Some(from.to_owned());
        let id = self.chat_id.clone();
        self.write(|t| {
            t.execute(
                "UPDATE chats SET model = ?1, updated_at = ?2 WHERE id = ?3",
                rusqlite::params![to, now(), id],
            )
        });
        self.context_row(
            ContextKind::ModelChange,
            &crate::model_refusal::moved_line(from, to, resent),
        );
        // A worker that is closing is not told: the one after it starts on the new model.
        if !self.link_closing {
            self.apply_model(Some(to.to_owned()), None);
        }
        self.emit_chat();
    }
}
