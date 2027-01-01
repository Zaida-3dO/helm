//! What a busy chat is doing, for the sidebar and for the chat that started it: quiet spells, the
//! wait at a local server, and the notes to a parent whose child went silent or ended unreported.

use super::*;

impl Actor {
    /// Worker output arrived: note the activity (written at most every 15 s) and end a stall.
    pub(super) fn note_output(&mut self) {
        self.last_output = Instant::now();
        if self.live.lock().unwrap().stalled {
            self.set_stalled(false);
        }
        // The model is answering this chat now: its first words end any wait.
        self.set_local_ahead(None);
        let due = self
            .activity_written
            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(15));
        if due {
            self.activity_written = Some(Instant::now());
            let id = self.chat_id.clone();
            self.write(|t| {
                t.execute(
                    "INSERT INTO chat_activity(chat_id, last_activity_at) VALUES (?1, ?2)
                     ON CONFLICT(chat_id) DO UPDATE SET last_activity_at = excluded.last_activity_at",
                    rusqlite::params![id, now()],
                )
            });
        }
    }

    pub(super) fn set_stalled(&self, on: bool) {
        self.live.lock().unwrap().stalled = on;
        let id = self.chat_id.clone();
        self.write(|t| {
            t.execute(
                "INSERT INTO chat_activity(chat_id, last_activity_at, stalled) VALUES (?1, ?2, ?3)
                 ON CONFLICT(chat_id) DO UPDATE SET stalled = excluded.stalled",
                rusqlite::params![id, now(), on],
            )
        });
        self.emit_chat();
        crate::attention::publish(&self.sh);
    }

    /// Store and announce how many chats stand ahead of this one at its model server (the chat
    /// record's `localAhead`; `set_stalled` above is the same shape). The header, the sidebar and
    /// the dock all read it from the record. `None` means not waiting.
    pub(super) fn set_local_ahead(&self, on: Option<i64>) {
        {
            let mut live = self.live.lock().unwrap();
            if live.local_ahead == on {
                return;
            }
            live.local_ahead = on;
        }
        let id = self.chat_id.clone();
        self.write(|t| {
            t.execute(
                "INSERT INTO chat_activity(chat_id, last_activity_at, local_ahead) VALUES (?1, ?2, ?3)
                 ON CONFLICT(chat_id) DO UPDATE SET local_ahead = excluded.local_ahead",
                rusqlite::params![id, now(), on],
            )
        });
        self.emit_chat();
    }

    /// What the busy chat is doing right now, for the chip, the chat list and the silent check.
    /// A card waiting on the person outranks a tool call: the turn cannot move without them.
    /// Nothing here asks a model or a server — it reads only what the actor already knows.
    pub(super) fn compute_state(
        &self,
        silent_limit: std::time::Duration,
    ) -> Option<crate::types::ChatState> {
        use crate::types::ChatState;
        if !self.status().is_busy() {
            return None;
        }
        if !self.live.lock().unwrap().thread.interactions.is_empty() {
            return Some(ChatState::WaitingUser);
        }
        if let Some(rec) = self.tools.values().min_by_key(|r| r.started_at) {
            return Some(ChatState::Tool {
                name: rec.name.clone(),
                since: rec.started_at,
                summary: (!rec.summary.is_empty()).then(|| rec.summary.clone()),
            });
        }
        {
            // A turn start held at the chat's start — by the server's cap, the plan windows or
            // the app's limit — is queued whoever counts the line.
            let live = self.live.lock().unwrap();
            let reason = live.hold_reason;
            if reason.is_some() || live.local_ahead.is_some() {
                // A Claude hold says which rule holds it, how full the window reads and when
                // the wait ends.
                let wait = live.hold_wait;
                return Some(ChatState::Queued {
                    ahead: live.local_ahead.filter(|a| *a >= 0),
                    reason: reason.map(str::to_owned),
                    pct: wait.and_then(|w| w.pct),
                    until: wait.map(|w| w.until),
                    why: wait.map(|w| w.why.as_str().to_owned()),
                    share: wait.and_then(|w| w.share),
                    next_share: wait.and_then(|w| w.next_share()),
                });
            }
        }
        let last_ms = now() - self.last_output.elapsed().as_millis() as i64;
        if self.last_output.elapsed() >= silent_limit {
            return Some(ChatState::Silent { since: last_ms });
        }
        Some(ChatState::Generating { since: last_ms })
    }

    /// Store and announce the live state (the `chat_activity.state` column, read into the chat
    /// record's `state`); writes only when it changed.
    pub(super) fn publish_state(&mut self, state: Option<crate::types::ChatState>) {
        if self.state == state {
            return;
        }
        self.state = state.clone();
        let json = state.as_ref().and_then(|s| serde_json::to_string(s).ok());
        let id = self.chat_id.clone();
        self.write(|t| {
            t.execute(
                "INSERT INTO chat_activity(chat_id, last_activity_at, state) VALUES (?1, ?2, ?3)
                 ON CONFLICT(chat_id) DO UPDATE SET state = excluded.state",
                rusqlite::params![id, now(), json],
            )
        });
        self.emit_chat();
    }

    /// A child chat went silent: say so in its parent, so an orchestrator learns of it without
    /// polling. The stalled flag on the child covers the person watching the board; this covers
    /// the chat that made the child.
    ///
    /// The note goes only to a parent that is busy: it joins the turn already open, as a message
    /// does. An idle parent is left idle (a timer must not start a model call), and finds the
    /// child's silence in the chat list when it next looks. A child tells its parent once per
    /// [`SILENT_NOTE_GAP`] at most, however often it flips between silent and talking.
    pub(super) fn notify_parent_silent(&mut self, since: i64) {
        let Some(chat) = self.chat() else { return };
        let Some(parent) = chat.parent_chat_id.clone() else {
            return;
        };
        if self
            .silent_noted_at
            .is_some_and(|t| t.elapsed() < SILENT_NOTE_GAP)
        {
            return;
        }
        let parent_busy = self
            .sh
            .actors
            .lock()
            .unwrap()
            .get(&parent)
            .is_some_and(|h| h.live.lock().unwrap().thread.status.is_busy());
        if !parent_busy {
            return;
        }
        self.silent_noted_at = Some(Instant::now());
        let minutes = ((now() - since) / 60_000).max(1);
        let text = format!(
            "Helm noticed: your subchat \"{}\" has been silent for {minutes} minute{} — its turn \
             is open with no output, no tool call and no queue wait. Check it, or send it a \
             message or stop it if it looks lost.",
            chat.title,
            if minutes == 1 { "" } else { "s" }
        );
        self.send_note_to_parent(parent, text, "silent-child");
    }

    /// A child's turn ended without reporting: tell its parent once, so an orchestrator whose
    /// child that ended its turn early, with no closing reply, hears of it. Unlike the
    /// silent note, this goes to an idle parent too: a turn ending is an event, not a timer, and
    /// the idle parent is the one that would otherwise wait for ever. Once per turn end, and the
    /// flag resets when the child works again.
    pub(super) fn notify_parent_unreported(&mut self) {
        if self.unreported_noted {
            return;
        }
        let hour = std::time::Duration::from_secs(3600);
        self.unreported_at.retain(|t| t.elapsed() < hour);
        if self.unreported_at.len() >= UNREPORTED_NOTES_PER_HOUR {
            return;
        }
        let id = self.chat_id.clone();
        let found = self
            .sh
            .db
            .snapshot(|tx| crate::childnote::unreported_turn(tx, &id));
        let Ok(Some((parent, why))) = found else {
            return;
        };
        let Some(chat) = self.chat() else { return };
        self.unreported_noted = true;
        self.unreported_at.push(Instant::now());
        self.send_note_to_parent(
            parent,
            crate::childnote::note_text(&chat.title, why),
            "unreported-child",
        );
    }

    /// The chat archived itself: its parent is told if it never heard from it.
    pub(super) fn notify_parent_left(&self) {
        let id = self.chat_id.clone();
        let found = self
            .sh
            .db
            .snapshot(|tx| crate::childnote::left_without_a_word(tx, &id));
        let (Ok(Some(parent)), Some(chat)) = (found, self.chat()) else {
            return;
        };
        self.send_note_to_parent(
            parent,
            crate::childnote::left_note(&chat.title),
            "archived-child",
        );
    }

    /// A turn of a model that is not Claude, ended with a tool call written out as text, did
    /// nothing: the chat is sent one line to make the call itself. A second such turn right after
    /// it means the model cannot, so the chat is flagged for the person ("the model's tool calls
    /// failed") and the parent, if any, is told. Only a chat that is idle, not archived, and
    /// runs on such a model is looked at; a turn that ends any other way clears the count.
    pub(super) fn check_tool_call_text(&mut self) {
        if self.archived || self.retiring || !self.is_local_chat() {
            return;
        }
        let id = self.chat_id.clone();
        let wrote = self
            .sh
            .db
            .snapshot(|tx| crate::childnote::wrote_tool_call_as_text(tx, &id))
            .unwrap_or(false);
        if !wrote {
            self.markup_nudged = false;
            return;
        }
        if !self.markup_nudged {
            self.markup_nudged = true;
            let sid = uuid::Uuid::new_v4().to_string();
            self.markup_nudge = Some(sid.clone());
            let sh = self.sh.clone();
            self.sh.handle.spawn(async move {
                let rt = crate::runtime::ChatRuntime { sh };
                let sent = crate::submit::host_send(
                    &rt,
                    crate::submit::HostSend {
                        chat_id: &id,
                        submission_id: &sid,
                        text: crate::childnote::TOOL_CALL_NUDGE,
                        origin: crate::types::SubmissionOrigin::App,
                        page: None,
                        kind: Some(crate::types::MessageKind::Nudge),
                        wait: None,
                    },
                );
                if let Err(e) = sent {
                    log::debug!("tool call nudge not sent to {id}: {}", e.message);
                }
            });
            return;
        }
        self.markup_nudged = false;
        let filed = self.write(|t| {
            crate::flags::file(
                t,
                &id,
                "The model's tool calls failed: it wrote them out as text again after being asked not to.",
                "Tool calls came out as text twice in a row, so nothing ran.",
                "normal",
                now(),
            )
        });
        if filed
            .flatten()
            .is_some_and(|f| f != crate::flags::Filed::Duplicate)
        {
            crate::attention::publish(&self.sh);
        }
        let Some(chat) = self.chat() else { return };
        if let Some(parent) = chat.parent_chat_id.clone() {
            self.send_note_to_parent(
                parent,
                crate::childnote::tool_call_note(&chat.title),
                "failed-tool-calls",
            );
        }
    }

    /// Send `text` into the parent as the app, off the actor's task. A refusal is logged only.
    pub(super) fn send_note_to_parent(&self, parent: String, text: String, what: &'static str) {
        let sh = self.sh.clone();
        self.sh.handle.spawn(async move {
            let rt = crate::runtime::ChatRuntime { sh };
            let sid = uuid::Uuid::new_v4().to_string();
            let sent = crate::submit::host_send(
                &rt,
                crate::submit::HostSend {
                    chat_id: &parent,
                    submission_id: &sid,
                    text: &text,
                    origin: crate::types::SubmissionOrigin::App,
                    page: None,
                    // A note from Helm to the parent, asking it to notice its child: a nudge.
                    kind: Some(crate::types::MessageKind::Nudge),
                    wait: None,
                },
            );
            if let Err(e) = sent {
                log::debug!("{what} note not sent to {parent}: {}", e.message);
            }
        });
    }

    /// The maintenance tick's other question about a busy chat: is its turn waiting on a local
    /// model that answers one request at a time? Says so on the record when it is. Only asks the
    /// server while a turn of ours is open against it, and only every [`QUEUE_STALE`].
    pub(super) fn check_local_wait(&self) {
        // The launched model, not the chat's current pick: a switch queued for the next idle moment
        // must not change which server this wait is measured against.
        let Some(server) = self
            .launched_local
            .as_ref()
            .filter(|(server, _)| crate::local::on_card(server))
            .map(|(server, _)| server.clone())
        else {
            self.set_local_ahead(None);
            return;
        };
        // While the model is still being made ready (loading, starting), the loading line already
        // says what is happening; no request of ours is at the server yet to wait behind others.
        if self.prepare.is_some()
            || !self.status().is_busy()
            || self.last_output.elapsed() < self.sh.cfg.limits.stall_unit
        {
            self.set_local_ahead(None);
            return;
        }
        // A tool call in flight: the silence is the tool's, not the queue's.
        if !self.tools.is_empty() {
            self.set_local_ahead(None);
            return;
        }
        let mine = self.live.lock().unwrap().turn_opened_ms;
        let ahead = self.chats_ahead_on(&server, mine);
        let seen = self.server_queue(&server);
        let waiting = ahead > 0 || seen.is_some_and(|q| q.busy || q.queued.unwrap_or(0) > 0);
        self.set_local_ahead(if waiting { Some(ahead as i64) } else { None });
    }

    /// The maintenance tick's question about a local chat with helpers: does their server still
    /// answer? Claude Code tries a helper's request again for hours and says nothing about it, so
    /// the server is asked while helpers run. One that has not answered for [`SERVER_DOWN`] ends
    /// their work, and the chat is carried on as after any other failure.
    pub(super) fn check_helpers_server(&mut self) {
        let server = self
            .launched_local
            .as_ref()
            .filter(|(server, _)| crate::local::on_card(server) && self.agents_running())
            .map(|(server, _)| server.clone());
        let (Some(server), Some(seam)) = (server, self.sh.local.get().cloned()) else {
            self.helpers_server = Default::default();
            return;
        };
        let down = {
            let mut s = self.helpers_server.lock().unwrap();
            if s.down_since.is_some_and(|t| t.elapsed() >= SERVER_DOWN) {
                true
            } else if std::mem::replace(&mut s.asking, true) {
                return;
            } else {
                false
            }
        };
        if down {
            self.helpers_server = Default::default();
            return self.server_failed();
        }
        let asked = Instant::now();
        let seen = self.helpers_server.clone();
        self.sh.handle.spawn_blocking(move || {
            let answers = seam.answers(&server);
            let mut s = seen.lock().unwrap();
            s.asking = false;
            s.down_since = match answers {
                Some(false) => s.down_since.or(Some(asked)),
                _ => None,
            };
        });
    }

    /// The local model server has failed for [`SERVER_DOWN`]: the turn, or the helpers that ran on
    /// after it, ends as failed, and what comes next is [`crate::recovery`]'s.
    pub(super) fn server_failed(&mut self) {
        let status = self.status();
        let quitting = self
            .sh
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst);
        let over = !status.is_busy();
        if !(over || status == ChatStatus::Running)
            || self.stopping.is_some()
            || self.archived
            || quitting
        {
            return;
        }
        let error = format!(
            "{} {} minutes.",
            crate::failure::SERVER_KEPT_FAILING,
            SERVER_DOWN.as_secs() / 60
        );
        log::error!("chat {}: {error}", self.chat_id);
        self.worker_error = Some(error.clone());
        self.keep_all_unread();
        if over {
            // The chat's own turn had ended: it is carried on from there.
            let id = self.chat_id.clone();
            let run: Option<String> = self
                .sh
                .db
                .snapshot(|t| {
                    t.query_row(
                        "SELECT max(id) FROM runs WHERE chat_id = ?1 AND started_at =
                             (SELECT max(started_at) FROM runs WHERE chat_id = ?1)",
                        [&id],
                        |r| r.get(0),
                    )
                })
                .unwrap_or(None);
            crate::recovery::failed(&self.sh, &id, &error, run.as_deref(), now());
            self.set_status(ChatStatus::Interrupted, Some(&error));
        } else {
            self.end_run(Ended::failed(error));
        }
        self.emit_pending();
        self.close_worker_now();
    }

    /// How many other chats of ours have an open turn on this server whose request got there
    /// before this chat's. Counts Helm's own chats only: the server cannot tell whose request is
    /// whose. An unorderable pair is not counted (under-count beats a wrong number).
    pub(super) fn chats_ahead_on(&self, server: &str, mine: Option<i64>) -> usize {
        let handles: Vec<crate::runtime::ActorHandle> = self
            .sh
            .actors
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| **id != self.chat_id)
            .map(|(_, h)| h.clone())
            .collect();
        let mut n = 0;
        for h in handles {
            let l = h.live.lock().unwrap();
            if !l.thread.status.is_busy() || l.server_id.as_deref() != Some(server) {
                continue;
            }
            if matches!((mine, l.turn_opened_ms), (Some(m), Some(o)) if o < m) {
                n += 1;
            }
        }
        n
    }

    /// What the server says about requests waiting on it, from the cache; starts a read on the
    /// blocking pool when the cache has aged out. A read that comes back saying nothing keeps
    /// the previous answer. Reachability is not touched either way — this read says nothing about
    /// a server being up.
    pub(super) fn server_queue(&self, server: &str) -> Option<crate::local::QueueInfo> {
        let seam = self.sh.local.get().cloned()?;
        let mut fetch = false;
        let last = {
            let mut map = self.sh.local_queue.lock().unwrap();
            let e = map
                .entry(server.to_owned())
                .or_insert(crate::runtime::QueueSeen {
                    at: Instant::now() - QUEUE_STALE,
                    info: None,
                    good_at: None,
                    fetching: false,
                });
            if e.at.elapsed() >= QUEUE_STALE && !e.fetching {
                e.fetching = true;
                fetch = true;
            }
            // Only a reading that is still recent counts, so a server that stops answering
            // reads as unknown rather than busy with whatever it last said.
            recent_reading(e.info, e.good_at)
        };
        if fetch {
            let sh = self.sh.clone();
            let id = server.to_owned();
            self.sh.handle.spawn_blocking(move || {
                let info = seam.queue(&id);
                let mut map = sh.local_queue.lock().unwrap();
                let e = map.entry(id).or_insert(crate::runtime::QueueSeen {
                    at: Instant::now(),
                    info: None,
                    good_at: None,
                    fetching: false,
                });
                // A failed or shapeless read says nothing, so it does not erase what the last
                // good read said. The next good answer replaces it; the read keeps being retried
                // every QUEUE_STALE while a chat asks.
                if info.is_some() {
                    e.info = info;
                    e.good_at = Some(Instant::now());
                }
                e.at = Instant::now();
                e.fetching = false;
            });
        }
        last
    }
}
