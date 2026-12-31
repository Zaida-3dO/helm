//! Turn ends and cards held for a judge: the away-mode answer, the question gate's verdict on a
//! card, and the hold on a turn's finish while its stop is being judged.

use super::*;

impl Actor {
    /// Ask the AFK policy about one interaction. Returns true when AFK answered it (so it is not
    /// listed as waiting). A deferral is written to the transcript and the card stays.
    pub(super) fn afk_handle(&mut self, i: &Interaction, at_flip: bool) -> bool {
        let Some(policy) = self.sh.afk.get().cloned() else {
            return false;
        };
        match policy.decide(&self.chat_id, i, at_flip) {
            crate::seams::AfkAction::Leave => false,
            crate::seams::AfkAction::Defer { marker } => {
                self.context_row(ContextKind::Afk, &marker);
                false
            }
            crate::seams::AfkAction::Answer { mut fields, marker } => {
                fields.insert("id".into(), json!(i.id));
                fields.insert("type".into(), json!("extension_ui_response"));
                self.send(Value::Object(fields));
                self.context_row(ContextKind::Afk, &marker);
                true
            }
        }
    }

    /// Offer one new card to the question gate. True when the gate holds it: the card is marked
    /// as being checked, and until its verdict or the hold deadline it reaches neither AFK nor
    /// the waiting tracker. The safety line is checked here as well as in the gate: a card that
    /// grants authority to act (a permission or trust card) or takes a secret input is never
    /// offered — those are safety gates, not questions.
    ///
    /// A card the worker sends with a prefill is a step the user went back to (the card's Back
    /// button asks it again with their earlier answer filled in): they are revising their own
    /// answer, so it is theirs and never offered.
    pub(super) fn gate_hold(&mut self, i: &mut Interaction) -> bool {
        if i.secret == Some(true) || !matches!(i.attention, Some(InteractionAttention::Question)) {
            return false;
        }
        if i.prefill.is_some() {
            return false;
        }
        let Some(gate) = self.sh.gate.get().cloned() else {
            return false;
        };
        if gate.offer(&self.chat_id, i) != crate::seams::GateOffer::Hold {
            return false;
        }
        i.gate = Some(GateState {
            state: GateStatus::Checking,
            brief: None,
            note: None,
        });
        self.add_timer(
            self.sh.cfg.limits.gate_deadline,
            Timer::GateDeadline(i.id.clone()),
        );
        true
    }

    /// The hold on a card ended without a decision: it is a normal card again, with a quiet
    /// line. AFK then gets its usual say over it, exactly as if the gate had passed it.
    pub(super) fn gate_fail_card(&mut self, id: &str, note: &str) {
        self.clear_timer(|t| *t == Timer::GateDeadline(id.to_owned()));
        {
            let mut live = self.live.lock().unwrap();
            if let Some(i) = live.thread.interactions.iter_mut().find(|i| i.id == id) {
                if i.gate
                    .as_ref()
                    .is_some_and(|g| g.state == GateStatus::Checking)
                {
                    i.gate = Some(GateState {
                        state: GateStatus::Failed,
                        brief: None,
                        note: Some(note.to_owned()),
                    });
                }
            }
        }
        let card = self
            .live
            .lock()
            .unwrap()
            .thread
            .interactions
            .iter()
            .find(|i| i.id == id)
            .cloned();
        if let Some(i) = card {
            if self.afk_handle(&i, false) {
                self.live
                    .lock()
                    .unwrap()
                    .thread
                    .interactions
                    .retain(|x| x.id != id);
            }
        }
        self.emit_thread();
    }

    /// Apply the question gate's verdict to a card it was holding. Only a card still being
    /// checked accepts one: a card the user answered first, or that went away another way, is
    /// not here, and the answer comes back false. The actor is the card's only owner, so this
    /// is where every race settles.
    pub(super) fn gate_verdict(&mut self, id: &str, outcome: crate::seams::GateOutcome) -> bool {
        self.clear_timer(|t| *t == Timer::GateDeadline(id.to_owned()));
        let held = self
            .live
            .lock()
            .unwrap()
            .thread
            .interactions
            .iter()
            .any(|i| {
                i.id == id
                    && i.gate
                        .as_ref()
                        .is_some_and(|g| g.state == GateStatus::Checking)
            });
        if !held {
            return false;
        }
        match outcome {
            crate::seams::GateOutcome::Decide {
                mut fields,
                marker,
                ask_id,
            } => {
                fields.insert("id".into(), json!(id));
                fields.insert("type".into(), json!("extension_ui_response"));
                self.send(Value::Object(fields));
                self.live
                    .lock()
                    .unwrap()
                    .thread
                    .interactions
                    .retain(|i| i.id != id);
                self.context_row_keyed(&ask_id, ContextKind::Gatekeeper, &marker, None, None);
            }
            crate::seams::GateOutcome::Escalate { brief } => {
                let mut live = self.live.lock().unwrap();
                if let Some(i) = live.thread.interactions.iter_mut().find(|i| i.id == id) {
                    let rec = brief.recommendation.trim().to_owned();
                    i.gate = Some(GateState {
                        state: GateStatus::Escalated,
                        brief: Some(brief),
                        note: None,
                    });
                    // The recommended option arrives pre-filled, so one click answers it.
                    if !rec.is_empty()
                        && i.options
                            .as_ref()
                            .is_some_and(|o| o.iter().any(|x| x.trim() == rec))
                    {
                        i.prefill = Some(rec);
                    }
                }
            }
            crate::seams::GateOutcome::Failed { note } => self.gate_fail_card(id, &note),
        }
        self.emit_thread();
        true
    }

    /// A clean turn end, offered to the stop judge. True when the judge holds it: the turn's
    /// finish (the completion row, its event and the "finished" notice) waits until the judge's
    /// verdict, the next message, or the hold ending. Never offered: a stop the user or the
    /// app asked for, an interrupted turn, an archived or retiring chat, a quit, a chat being
    /// rolled over or stopped by its parent's roll over (Helm decides what it does next), a chat
    /// with messages waiting to go out, or one whose background agents still run (it is not over).
    pub(super) fn stop_hold_offer(&mut self, run: Option<String>) -> bool {
        let Some(judge) = self.sh.stop_judge.get().cloned() else {
            return false;
        };
        let Some(run_id) = run else {
            return false;
        };
        if self.archived
            || self.retiring
            || self.finished
            || self.agents_running()
            || crate::rollover::settles_next(&self.chat_id)
            || self
                .sh
                .shutting_down
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        // A chat that cannot be read is not judged: it finishes as it always did.
        if self.message_waiting().unwrap_or(true) {
            return false;
        }
        let chat = self.chat_id.clone();
        let ended_at = now();
        let end = crate::seams::TurnEnd {
            run_id: run_id.clone(),
            ended_at,
        };
        if judge.offer(&self.chat_id, &end) != crate::seams::StopOffer::Hold {
            return false;
        }
        self.write(|t| {
            t.execute(
                "INSERT INTO chat_stop_holds(chat_id, since) VALUES (?1, ?2)
                 ON CONFLICT(chat_id) DO UPDATE SET since = excluded.since",
                (&chat, ended_at),
            )
        });
        self.stop_hold = Some(StopHold { run_id });
        self.live.lock().unwrap().thread.stop_check = Some(StopCheck {
            started_at: ended_at,
        });
        self.add_timer(self.sh.cfg.limits.stop_deadline, Timer::StopCheck);
        self.emit_thread();
        true
    }

    /// Whether a message to the chat has not reached the worker yet.
    pub(super) fn message_waiting(&self) -> rusqlite::Result<bool> {
        self.sh.db.snapshot(|t| {
            t.query_row(
                "SELECT EXISTS(SELECT 1 FROM submissions
                 WHERE chat_id = ?1 AND state IN ('saved', 'dispatching'))",
                [&self.chat_id],
                |r| r.get(0),
            )
        })
    }

    /// End the hold on the last turn's finish, whichever way it ended: the verdict, the
    /// deadline, a message, an archive, a stop, or the worker leaving. With `complete` the
    /// finish the hold deferred is written and announced now (exactly once); without it (the
    /// chat is carrying on) it is dropped. False when nothing was held.
    pub(super) fn release_stop_hold(&mut self, complete: bool) -> bool {
        if self.stop_hold.take().is_none() {
            return false;
        }
        self.clear_timer(|t| matches!(t, Timer::StopCheck));
        let chat = self.chat_id.clone();
        self.write(|t| t.execute("DELETE FROM chat_stop_holds WHERE chat_id = ?1", [&chat]));
        self.live.lock().unwrap().thread.stop_check = None;
        self.emit_thread();
        if complete {
            self.complete_turn();
            self.notify_parent_unreported();
        }
        true
    }

    /// Apply the stop judge's verdict to the held turn end of run `run_id`. A verdict for a hold
    /// that is gone (released by a message, the deadline, an archive) or for an earlier turn is
    /// refused, and the judge then sends nothing.
    pub(super) fn stop_verdict(
        &mut self,
        run_id: &str,
        outcome: crate::seams::StopOutcome,
    ) -> bool {
        if self.stop_hold.as_ref().map(|h| h.run_id.as_str()) != Some(run_id) {
            return false;
        }
        use crate::seams::{StopKind, StopOutcome};
        match outcome {
            StopOutcome::Continue => {
                // Marked before the hold goes, so no reader sees the reply as settled in between.
                let chat = self.chat_id.clone();
                self.write(|t| crate::finished::mark_sent_back(t, &chat, now()));
                self.release_stop_hold(false);
            }
            StopOutcome::Stop { kind, line } => {
                let kind = match kind {
                    StopKind::Blocker => ContextKind::StopBlocker,
                    StopKind::Limit => ContextKind::StopLimit,
                    StopKind::Failure => ContextKind::StopFailure,
                    StopKind::Asked => ContextKind::StopAsked,
                };
                self.context_row(kind, &line);
                self.release_stop_hold(true);
            }
            StopOutcome::Done { line } => {
                if let Some(line) = line.filter(|l| !l.trim().is_empty()) {
                    self.context_row(ContextKind::Gatekeeper, &line);
                }
                self.release_stop_hold(true);
            }
            StopOutcome::Failed => {
                self.release_stop_hold(true);
            }
        }
        true
    }
}
