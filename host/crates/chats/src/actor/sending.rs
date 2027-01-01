//! A message on its way to Claude Code: [`Actor::dispatch`] hands it over, steers are watched until
//! they are read, and what Claude never read comes back.

use super::*;

impl Actor {
    /// Phase two of an edit, then send the edited message.
    pub(super) fn apply_edit(&mut self) {
        // The log and Claude's session change under us: reopen both from scratch.
        self.log = None;
        self.native_session = None;
        let rev = self.sh.clock.next();
        match crate::edit::apply(&self.sh.db, &self.sh.cfg.profile_dir, &self.chat_id, rev) {
            Ok(Some(sid)) => {
                self.emit(ChatEvent::Refresh {
                    chat_id: self.chat_id.clone(),
                });
                self.emit_pending();
                self.emit_chat();
                self.dispatch(&sid);
            }
            Ok(None) => {}
            Err(e) => {
                log::error!("chat {}: edit not applied: {}", self.chat_id, e.message);
                let id = self.chat_id.clone();
                self.write(|t| {
                    t.execute(
                        "UPDATE submissions SET state = 'rejected' WHERE id = (SELECT submission_id FROM pending_edits WHERE chat_id = ?1)",
                        [&id],
                    )?;
                    t.execute("DELETE FROM pending_edits WHERE chat_id = ?1", [&id])
                });
                self.context_row(
                    ContextKind::Notice,
                    "The edit could not be applied; your message is kept so you can recover it.",
                );
                self.emit_pending();
            }
        }
    }

    pub(super) fn dispatch(&mut self, sid: &str) {
        #[cfg(test)]
        let before = write_counts::get(&self.chat_id);
        self.dispatch_inner(sid);
        // The actor is one thread and the only user of `write` for its chat, so the difference is
        // exactly this dispatch's own transactions.
        #[cfg(test)]
        write_counts::set_last_dispatch(&self.chat_id, write_counts::get(&self.chat_id) - before);
    }

    /// A send that found the worker closing for a quit or an edit waits, still saved, for the
    /// exit; see `ensure_worker`.
    pub(super) fn hold_until_exit(&mut self, sid: &str) {
        if self.link_closing && !self.held_for_exit.iter().any(|h| h == sid) {
            self.held_for_exit.push(sid.to_owned());
        }
    }

    pub(super) fn dispatch_inner(&mut self, sid: &str) {
        // Sent while the chat rolls over: it waits, and moves to the successor.
        if crate::rollover::holds(&self.sh.db, &self.chat_id, sid) {
            self.emit_pending();
            return;
        }
        // Read after that check: a roll over may have moved it to the successor meanwhile, and
        // sent from here it would read "Sending" there for good.
        let Some(sub) = self.submission(sid).filter(|s| s.chat_id == self.chat_id) else {
            return;
        };
        // Only a message still waiting to be handed over is sent. Every sender saves the row
        // before asking for a dispatch, and this is where it stops being saved, so a second ask
        // for the same message (start-up hands over everything unsent, a settle sends what was
        // returned) never writes a second prompt.
        if sub.state != SubmissionState::Saved {
            return;
        }
        // A message ends any hold on the last turn's finish: that is written and announced first,
        // exactly as it would have been, and the judge's late verdict then finds nothing.
        self.release_stop_hold(true);
        // Handed over before, so Claude may have seen it: it goes again under a new id (Claude Code
        // never runs a message id twice) and keeps its place in the conversation.
        let (priority, again): (Option<String>, bool) = self
            .sh
            .db
            .snapshot(|t| {
                use rusqlite::OptionalExtension;
                t.query_row(
                    "SELECT priority, run_id IS NOT NULL FROM submission_meta
                     WHERE submission_id = ?1",
                    [sid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
            })
            .ok()
            .flatten()
            .unwrap_or_default();
        if self.start_wait.is_some() && !self.status().is_busy() {
            // A wait always belongs to a chat that shows as starting: the tick that reopens it
            // visits busy chats only. One left behind by a turn that ended some other way would
            // park this send behind it for ever, so the wait goes through the gate again now,
            // with this send behind it.
            let mut waiting: Vec<String> = self
                .take_held_start()
                .map(|(first, held)| std::iter::once(first).chain(held).collect())
                .unwrap_or_default();
            if !waiting.iter().any(|h| h == sid) {
                waiting.push(sid.to_owned());
            }
            let first = waiting.remove(0);
            self.restart_prepare(first, waiting);
            return;
        }
        if let Some(w) = self.start_wait.as_mut() {
            // The turn is waiting at the model server's start capacity: this send waits in
            // front of it, and the maintenance tick reopens the pair when a place frees.
            if w.0 != sid && !w.1.iter().any(|h| h == sid) {
                w.1.push(sid.to_owned());
            }
            return;
        }
        // A warm-up started for the model the chat has since left cannot answer for this send:
        // drop it first (its late answers are ignored by token) and prepare the current model.
        let stale = self.prepare.as_ref().is_some_and(|p| {
            p.sid.is_none() && self.chat().and_then(|c| local_of(&c)) != Some(p.target.clone())
        });
        if stale {
            let had_line = self.prepare.as_ref().is_some_and(|p| p.line);
            self.prepare = None;
            if had_line {
                self.clear_loading();
            }
        }
        if let Some(p) = self.prepare.as_mut() {
            // A warm-up for this chat's next turn is running with no send yet: this send takes it
            // over instead of starting a second preparation, and the answer dispatches it as if
            // the preparation had been made for it. Only now does the chat show a turn opening.
            let takeover = p.sid.is_none();
            if takeover {
                p.sid = Some(sid.to_owned());
            } else if p.sid.as_deref() != Some(sid) && !p.held.iter().any(|h| h == sid) {
                // The model of the turn that is opening is still being made ready: this send
                // waits behind it.
                p.held.push(sid.to_owned());
            }
            if takeover {
                self.last_output = Instant::now();
                self.set_status(ChatStatus::Starting, None);
            }
            return;
        }
        let opening = self.opening.as_deref() == Some(sid);
        if opening {
            self.opening = None;
        }
        let busy = !opening && self.status().is_busy();
        if busy
            && (self.switch_at_step.is_some()
                || self.switch_continue.is_some()
                || self.switch_restart.is_some())
        {
            // The running turn is about to move to a new model or effort: a message sent now
            // must not go into it on the old one. It waits, and follows the note that carries
            // the turn on (or opens the next turn).
            if !self.held_for_switch.iter().any(|h| h == sid) {
                self.held_for_switch.push(sid.to_owned());
            }
            return;
        }
        if !busy && !opening && self.begin_prepare(sid) {
            return;
        }
        if !busy && self.provider_switch_pending && self.link.is_some() && !self.link_closing {
            // The model changed provider while background work kept the old worker alive. This
            // message opens a turn, and the old worker would answer it on the wrong provider (for
            // a switch to a local model, under the user's own sign-in): so that work is stopped
            // now, with a notice, and the message goes to a fresh worker. A switch made while the
            // message only waited on its model's preparation stopped nothing, so says nothing.
            if self.holds_work() {
                self.context_row(
                    ContextKind::Notice,
                    "Helpers and commands running in the background were stopped to switch this chat to its new model.",
                );
            }
            self.relaunch_worker();
        }
        if !busy && self.link.is_some() && !self.link_closing && self.local_window_moved() {
            // The turn's check found the server running with another window than the worker was
            // launched with (it was restarted with other launch words): Claude Code would compact
            // at the old size, too late or far too early. A fresh worker resumes the same
            // session at the new size before this message opens the turn.
            log::info!(
                "chat {}: the local model's window changed, starting its worker again",
                self.chat_id
            );
            self.relaunch_worker();
        }
        if !busy {
            let mut t = crate::timeline::SendTimeline::new(sid, sub.created_at, now());
            t.warm = self.ready;
            t.warming = self.link.is_some() && !self.ready;
            self.timeline = Some(t);
            // Start the worker first, so it boots on the blocking pool while the
            // turn's writes below go to disk. A chat whose record is gone stops here.
            if !self.ensure_worker() {
                self.hold_until_exit(sid);
                return;
            }
        }
        if !self.ensure_worker() {
            self.hold_until_exit(sid);
            return;
        }
        // The turn's opening writes go in one transaction (one fsync, not four): the status, the
        // run, the user row and the submission's 'dispatching' state. The submission is saved as
        // 'dispatching' before the prompt line is written (never resend).
        let opens_run = !busy && self.run_id.is_none();
        let mut new_run: Option<(String, Option<ChatRecord>)> = None;
        if opens_run {
            let run = self.new_run_id();
            new_run = Some((run, self.chat()));
        }
        if !busy {
            self.turn_opener = Some(sid.to_owned());
            self.turn_opened_by = Some(sid.to_owned());
            self.turn_acted = false;
            self.turn_outputs = 0;
            self.unreported_noted = false;
            if self.markup_nudge.as_deref() != Some(sid) {
                self.markup_nudged = false;
            }
            self.sample_tree_base();
        }
        let row = if !busy {
            // A prompt that opens a turn: its user row shows at once, as saved.
            let mut details = json!({"submissionId": sid, "mode": sub.mode});
            if sub.origin != SubmissionOrigin::Typed {
                details["origin"] = json!(sub.origin);
            }
            // A page's send carries its card words so the card survives reloads.
            if let Some(t) = &sub.page_title {
                details["pageTitle"] = json!(t);
            }
            if let Some(o) = &sub.page_overview {
                details["pageOverview"] = json!(o);
            }
            // A chat-to-chat send or a note Helm wrote carries its kind for the chip's tag; a
            // `wait-finished` note also carries the chat it is about, so the short line can name it.
            if let Some(k) = sub.kind {
                details["kind"] = json!(k);
            }
            if let Some(w) = &sub.wait_chat {
                details["waitChat"] = json!(w);
            }
            if let Some(e) = &sub.english {
                details["english"] = json!(e);
            }
            let images = crate::message_images::for_submission(&self.sh.db, sid);
            if !images.is_empty() {
                details["images"] = json!(images);
            }
            let refs = crate::attachments::for_row(&self.sh.db, sid);
            if !refs.is_empty() {
                details["refs"] = json!(refs);
            }
            Some(RowWrite {
                source_key: format!("u:{sid}"),
                role: "user",
                text: sub.text.clone(),
                thinking: String::new(),
                tool_name: None,
                tool_call_id: None,
                status: "saved",
                // A message sent again keeps its place, above what its first try left behind.
                timestamp: again
                    .then(|| self.row_time(&format!("u:{sid}")))
                    .flatten()
                    .unwrap_or_else(now),
                details,
                entry_id: None,
                parent_id: None,
            })
        } else {
            None
        };
        let run = self.run_id.clone();
        let id = self.chat_id.clone();
        let rev = self.sh.clock.next();
        let artifacts = self.sh.cfg.artifacts();
        let carry_in_flight = self.carry_in_flight.is_some();
        let carry: Option<String> = self
            .write(|t| {
                if !busy {
                    Self::set_status_in(t, &id, ChatStatus::Starting, None)?;
                }
                if let Some((r, chat)) = &new_run {
                    Self::insert_run(t, r, &id, chat.as_ref())?;
                }
                if let Some(row) = &row {
                    session_log::upsert_row(t, &artifacts, &id, row, rev)?;
                }
                t.execute(
                    "UPDATE submissions SET state = 'dispatching' WHERE id = ?1",
                    [sid],
                )?;
                t.execute(
                    "UPDATE submission_meta SET run_id = ?1 WHERE submission_id = ?2",
                    rusqlite::params![run, sid],
                )?;
                // A message fork's carried history goes once, with its first prompt. It stays saved
                // until the worker takes that prompt (see `Pending::Prompt`), and no second prompt
                // carries it while the first is still waiting for its answer.
                use rusqlite::OptionalExtension;
                if carry_in_flight {
                    return Ok(None);
                }
                t.query_row(
                    "SELECT text FROM fork_carry WHERE chat_id = ?1",
                    [&id],
                    |r| r.get(0),
                )
                .optional()
            })
            .flatten();
        if carry.is_some() {
            self.carry_in_flight = Some(sid.to_owned());
        }
        if !busy {
            self.after_status(ChatStatus::Starting);
        }
        if let Some(row) = &row {
            self.emit_rows(std::slice::from_ref(&row.source_key));
        }
        let mut cmd = json!({"type": "prompt", "submissionId": sid, "text": sub.for_agent()});
        if again {
            cmd["again"] = json!(true);
        }
        let context: Option<String> = self
            .sh
            .db
            .snapshot(|t| {
                use rusqlite::OptionalExtension;
                t.query_row(
                    "SELECT text FROM submission_context WHERE submission_id = ?1",
                    [sid],
                    |r| r.get(0),
                )
                .optional()
            })
            .ok()
            .flatten();
        self.warn_pictures_in_history(sid);
        // Attached images go as stream-json image blocks with the prompt, unless the chat's
        // local model cannot look at pictures: a server with no vision rejects every request
        // that carries an image block, so the pictures are saved as files and the prompt says
        // where they are instead.
        let refs = crate::message_images::for_submission(&self.sh.db, sid);
        if !refs.is_empty() {
            if self.local_model_cannot_view_pictures() {
                if let Some(note) = self.cannot_view_note(sid) {
                    cmd["text"] = json!(if sub.text.trim().is_empty() {
                        note
                    } else {
                        format!("{}\n\n{note}", sub.for_agent())
                    });
                }
            } else {
                let images = self
                    .sh
                    .db
                    .snapshot(|t| {
                        crate::attachments::images_for(
                            t,
                            &self.sh.cfg.profile_dir.join("attachments"),
                            sid,
                        )
                    })
                    .unwrap_or_default();
                if !images.is_empty() {
                    cmd["images"] = json!(images);
                }
            }
        }
        let context = match (carry, context) {
            (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
            (a, b) => a.or(b),
        };
        // While AFK is on, every turn says so (AFK's own notes already say it).
        let afk_note: bool = self
            .sh
            .db
            .snapshot(|t| {
                t.query_row(
                    "SELECT afk_note <> 0 FROM submission_meta WHERE submission_id = ?1",
                    [sid],
                    |r| r.get(0),
                )
            })
            .unwrap_or(false);
        let afk_text = self
            .sh
            .afk
            .get()
            .filter(|_| !afk_note)
            .and_then(|p| p.turn_text(&self.chat_id));
        let context = match (context, afk_text) {
            (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
            (a, b) => a.or(b),
        };
        // The stop judge's own line (a changed working mode, say) rides beside AFK's.
        let judge_text = self
            .sh
            .stop_judge
            .get()
            .and_then(|j| j.turn_line(&self.chat_id));
        let context = match (context, judge_text) {
            (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
            (a, b) => a.or(b),
        };
        if let Some(c) = context {
            // A separate content block after the text.
            cmd["context"] = json!(c);
        }
        if busy && sub.mode == SubmissionMode::Steer {
            cmd["streamingBehavior"] = json!("steer");
        }
        if busy && priority.as_deref() == Some("now") {
            cmd["priority"] = json!("now");
        }
        // A turn is opening: typing may warm the model again for the one after it.
        self.warmed = false;
        let id = self.request(
            cmd,
            Pending::Prompt {
                submission_id: sid.to_owned(),
            },
        );
        let lim = self.sh.cfg.limits.ack;
        self.add_timer(lim, Timer::Ack(id));
        if !busy {
            // The turn is opening: Claude Code has this long to show any sign of reading the
            // message. Without it a worker that never gets going holds the chat at "starting"
            // (and its place in the queue) for ever.
            let lim = self.sh.cfg.limits.start_ready;
            self.clear_timer(|t| *t == Timer::StartReady);
            self.add_timer(lim, Timer::StartReady);
        }
        self.emit_pending();
    }

    /// The worker was closing when the message that opens a turn reached it (a Stop it did not
    /// answer, say): nothing went wrong, so a new worker takes the message now. Once for each
    /// message; false when the refusal is some other one.
    pub(super) fn goes_to_a_new_worker(
        &mut self,
        sid: &str,
        answer: &serde_json::Map<String, Value>,
    ) -> bool {
        let closing = answer
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|e| e.starts_with(crate::failure::WORKER_CLOSING));
        if !closing
            || self.status() != ChatStatus::Starting
            || self.stopping.is_some()
            || self.archived
            || self.refused_closing.as_deref() == Some(sid)
        {
            return false;
        }
        self.refused_closing = Some(sid.to_owned());
        self.link_closing = true;
        self.opening = Some(sid.to_owned());
        self.dispatch(sid);
        true
    }

    /// Whether messages sent before `sid` still wait in this chat, which is doing nothing: they go
    /// first. Not what is kept back on purpose (for the graphics card, say).
    pub(super) fn others_wait(&self, sid: &str) -> bool {
        if self.status().is_busy()
            || self.link_closing
            || self.prepare.is_some()
            || self.start_wait.is_some()
            || self.saved_sends() < 2
        {
            return false;
        }
        let rt = crate::runtime::ChatRuntime {
            sh: self.sh.clone(),
        };
        self.submission(sid)
            .is_some_and(|s| s.state == SubmissionState::Saved)
            && !crate::submit::kept_back(&rt, &self.chat_id)
            && !crate::submit::card_taken(&rt, &self.chat_id)
    }

    /// Everything saved and unsent goes now, in order, if nothing is under way.
    pub(super) fn hand_over(&mut self) {
        if self.status().is_busy() || self.prepare.is_some() || self.start_wait.is_some() {
            return;
        }
        self.settle_dropped(true);
    }

    /// Send the message that opened a turn once more, to open the next one.
    pub(super) fn open_again(&mut self, sid: &str) {
        self.write(|t| {
            t.execute(
                "UPDATE submissions SET state = 'saved', mode = 'prompt' WHERE id = ?1",
                [sid],
            )
        });
        self.dispatch(sid);
    }

    /// Put the text of typed submissions that were never sent back in the draft, and their images
    /// and files back in the composer's staged set. Any other submission is only marked rejected.
    pub(super) fn give_back(&mut self, ids: Vec<String>) {
        let chat = self.chat_id.clone();
        self.write(|t| {
            use rusqlite::OptionalExtension;
            for id in &ids {
                let text: Option<String> = t
                    .query_row(
                        "SELECT text FROM submissions WHERE id = ?1 AND state = 'saved'",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(text) = text {
                    t.execute(
                        "UPDATE submissions SET state = 'rejected' WHERE id = ?1",
                        [id],
                    )?;
                    // Only what the user typed goes back into their draft. A message another
                    // part of the app sent (a wait firing, a schedule, a phone message) stays
                    // "not delivered" for whoever sent it to see; its text is not theirs to edit.
                    let typed: bool = t
                        .query_row(
                            "SELECT COALESCE((SELECT origin FROM submission_meta WHERE submission_id = ?1), 'typed') = 'typed'",
                            [id],
                            |r| r.get(0),
                        )?;
                    if typed {
                        // The images and files go back to the chat's unstaged set with the
                        // text, so the composer can attach them to the next send.
                        crate::attachments::unlink(t, id)?;
                        crate::submit::text_to_draft(t, &chat, &text)?;
                    }
                }
            }
            Ok(())
        });
    }

    /// The worker answered (or can no longer answer) the prompt that carried a message fork's
    /// saved history. Taken: the history is dropped. Otherwise it stays saved for the next prompt.
    pub(super) fn finish_carry(&mut self, sid: &str, taken: bool) {
        if self.carry_in_flight.as_deref() != Some(sid) {
            return;
        }
        self.carry_in_flight = None;
        if taken {
            let id = self.chat_id.clone();
            self.write(|t| t.execute("DELETE FROM fork_carry WHERE chat_id = ?1", [&id]));
        }
    }

    pub(super) fn deliver_now(&mut self, sid: &str, reason: &'static str) {
        let caps = self.live.lock().unwrap().thread.capabilities;
        if self.link.is_none() || !caps.deliver_now {
            return;
        }
        let limit_s = self
            .live
            .lock()
            .unwrap()
            .thread
            .send_behavior
            .wait_limit_seconds
            .unwrap_or(10);
        let min_run_ms = u64::from(limit_s.min(10)) * 1000;
        self.request(
            json!({"type": "deliver_now", "submissionId": sid, "reason": reason, "minRunMs": min_run_ms}),
            Pending::DeliverNow {
                submission_id: sid.to_owned(),
            },
        );
    }

    /// A `waiting` answer to `deliver_now`: the first one for a steer, and one every 30 s after,
    /// goes to the send-timeline log with what holds it back.
    pub(super) fn log_steer_wait(&mut self, sid: &str, data: &Value) {
        let at = now();
        let Some(answer) = self.steer_waits.waiting(sid, at) else {
            return;
        };
        let Some(saved) = self.submission(sid).map(|s| s.created_at) else {
            return;
        };
        let line = crate::timeline::steer_wait_line(sid, saved, at, answer, data);
        crate::timeline::log_line(&self.sh.cfg.profile_dir, &self.chat_id, saved, &line);
    }

    /// Claude read a steer: log how long after it was saved, and how often it was held.
    pub(super) fn log_steer_read(&mut self, sub: &Submission) {
        let answers = self.steer_waits.read(&sub.id);
        if sub.mode != SubmissionMode::Steer {
            return;
        }
        let line = crate::timeline::steer_read_line(&sub.id, sub.created_at, now(), answers);
        crate::timeline::log_line(
            &self.sh.cfg.profile_dir,
            &self.chat_id,
            sub.created_at,
            &line,
        );
    }

    pub(super) fn arm_wait_limit(&mut self, sid: &str) {
        let Some(sub) = self.submission(sid) else {
            return;
        };
        if sub.mode != SubmissionMode::Steer || !sub.origin.is_users_own() {
            return;
        }
        let Some(secs) = self
            .live
            .lock()
            .unwrap()
            .thread
            .send_behavior
            .wait_limit_seconds
        else {
            return;
        };
        self.add_timer(
            std::time::Duration::from_secs(u64::from(secs)),
            Timer::WaitLimit(sid.to_owned()),
        );
    }

    /// Steers the CLI gave back unread on an interrupt: they were never read, so they go back to
    /// the sendable state. When the stop settles they are handed to Claude again at once.
    pub(super) fn return_unread(&mut self, ids: &[String]) {
        let chat = self.chat_id.clone();
        self.write(|t| {
            for sid in ids {
                t.execute(
                    "UPDATE submissions SET state = 'saved' WHERE id = ?1 AND chat_id = ?2
                     AND state IN ('accepted', 'dispatching')",
                    [sid, &chat],
                )?;
            }
            Ok(())
        });
        for sid in ids {
            self.clear_timer(|t| *t == Timer::WaitLimit(sid.clone()));
        }
        self.emit_pending();
    }

    /// Hand over again what this chat holds that nothing is moving. First a send parked at the
    /// start that no starting chat stands behind, which goes through the gate again; then, if
    /// the chat is still doing nothing, every saved send, oldest first (the first opens the
    /// turn, the rest are read at its first boundary). A chat in the middle of a turn, or one
    /// whose worker is closing or whose local model is being made ready, is left alone: those
    /// sends are waiting for something real.
    pub(super) fn unstick(&mut self, auto: bool) {
        if self.archived || self.link_closing || self.prepare.is_some() {
            return;
        }
        // A picture chat's lane owns its saved messages, and a GPU hold or a picture in progress
        // keeps a local chat's messages back on purpose: their end hands them over.
        let rt = crate::runtime::ChatRuntime {
            sh: self.sh.clone(),
        };
        if crate::submit::kept_back(&rt, &self.chat_id) {
            return;
        }
        // The chat stopped on a failure: when to try again is decided there.
        let owned = |t: &rusqlite::Transaction<'_>| crate::recovery::owns(t, &self.chat_id);
        if auto && self.sh.db.snapshot(owned).unwrap_or(false) {
            return;
        }
        let before = self.saved_sends();
        if before == 0 && self.start_wait.is_none() {
            return;
        }
        // A start that really is held shows as starting: only the user's own ask puts that one
        // through the gate again.
        let held_by_hand = !auto && self.start_wait.is_some();
        if self.status().is_busy() && !held_by_hand {
            return;
        }
        if auto {
            log::warn!(
                "chat {}: {before} saved message(s) were waiting with nothing holding them; handing them over again",
                self.chat_id
            );
        }
        if let Some((sid, held)) = self.take_held_start() {
            self.restart_prepare(sid, held);
        }
        if !self.status().is_busy() && self.start_wait.is_none() && self.prepare.is_none() {
            // A "waiting for" line it showed is over: the message goes now.
            crate::pictures::clear_wait(&rt, &self.chat_id);
            self.settle_dropped(true);
        }
        self.emit_pending();
    }

    /// How many sends of this chat are saved and not yet handed to Claude, leaving out what its
    /// roll over holds back.
    pub(super) fn saved_sends(&self) -> usize {
        let chat = self.chat_id.clone();
        let ids = self.sh.db.snapshot(|t| {
            t.prepare("SELECT id FROM submissions WHERE chat_id = ?1 AND state = 'saved'")?
                .query_map([&chat], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        });
        ids.unwrap_or_default()
            .iter()
            .filter(|sid| !crate::rollover::holds(&self.sh.db, &chat, sid))
            .count()
    }
}
