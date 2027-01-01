//! Before a turn starts: the queue's gate, the wait for a place, and making a local model ready.
//! A send held here waits in a chat that shows as starting.

use super::*;

impl Actor {
    pub(super) fn is_local_chat(&self) -> bool {
        self.chat().is_some_and(|c| local_of(&c).is_some())
    }

    /// [`Self::is_local_chat`], for a model that runs on this PC's graphics card: not a
    /// pay-as-you-go one.
    pub(super) fn is_card_chat(&self) -> bool {
        self.chat()
            .and_then(|c| local_of(&c))
            .is_some_and(|(server, _)| crate::local::on_card(&server))
    }

    /// Whether the running worker was launched on a model on this PC's graphics card.
    pub(super) fn launched_on_card(&self) -> bool {
        self.launched_local
            .as_ref()
            .is_some_and(|(server, _)| crate::local::on_card(server))
    }

    /// Whether this chat's local model cannot look at pictures, from what its server last said.
    /// A Claude chat, a picture chat, or a local model nobody has said anything about counts as
    /// able, so its pictures go as they always did.
    pub(super) fn local_model_cannot_view_pictures(&self) -> bool {
        let Some(local) = self.sh.local.get().cloned() else {
            return false;
        };
        self.chat()
            .and_then(|c| local_of(&c))
            .is_some_and(|(server, model)| local.sees_pictures(&server, &model) == Some(false))
    }

    /// A resumed conversation sends its whole history with every request, pictures included, and
    /// only a new message's pictures are turned into files for a model that cannot see. So a chat
    /// whose earlier messages carried pictures, now on such a model, may be refused on every
    /// request: it is told so once per launch, with the ways out.
    pub(super) fn warn_pictures_in_history(&mut self, sid: &str) {
        if self.pictures_warned
            || self.native_session.is_none()
            || !self.local_model_cannot_view_pictures()
        {
            return;
        }
        let chat = self.chat_id.clone();
        let earlier: bool = self
            .sh
            .db
            .snapshot(|t| {
                t.query_row(
                    "SELECT EXISTS(SELECT 1 FROM chat_attachments a
                     JOIN submissions s ON s.id = a.submission_id
                     WHERE a.chat_id = ?1 AND a.submission_id <> ?2
                       AND s.state IN ('delivered', 'complete'))",
                    rusqlite::params![chat, sid],
                    |r| r.get(0),
                )
            })
            .unwrap_or(false);
        if !earlier {
            return;
        }
        self.pictures_warned = true;
        let model = self.chat().and_then(|c| c.model).map_or_else(
            || "This model".to_owned(),
            |m| crate::local::words(self.sh.local.get().cloned(), &m),
        );
        self.context_row(
            ContextKind::Notice,
            &format!(
                "Earlier messages in this chat hold pictures, and {model} cannot look at pictures, so its server may refuse every request while they are in the conversation. If it does, roll this chat over (the new chat carries a summary, not the pictures) or switch back to a model that can see."
            ),
        );
    }

    /// The note for a message whose pictures the model cannot see: each saved as a readable
    /// file, the note naming the files. `None` when the submission carried no pictures.
    pub(super) fn cannot_view_note(&self, sid: &str) -> Option<String> {
        let refs = crate::message_images::for_submission(&self.sh.db, sid);
        if refs.is_empty() {
            return None;
        }
        let dir = self.sh.cfg.profile_dir.join("attachments");
        let mut saved = Vec::new();
        for r in &refs {
            if let Ok(path) =
                crate::message_images::view_copy(&self.sh.db, &dir, &self.chat_id, &r.id)
            {
                saved.push(path.to_string_lossy().into_owned());
            }
        }
        Some(crate::message_images::cannot_view_note(refs.len(), &saved))
    }

    pub(super) fn set_loading(&mut self, text: String) {
        {
            let mut live = self.live.lock().unwrap();
            let since = live
                .thread
                .loading
                .as_ref()
                .map_or_else(now, |l| l.started_at);
            live.thread.loading = Some(LocalLoading {
                text,
                started_at: since,
            });
        }
        self.emit_thread();
    }

    /// The graphics card is busy with something else, before this turn or in the middle of it:
    /// the chat says so for as long as that lasts.
    pub(super) fn on_card_wait(&mut self, why: Option<String>) {
        match why {
            Some(why) if self.status().is_busy() => {
                self.set_loading(why);
                self.card_wait = true;
            }
            Some(_) => {}
            None => self.clear_loading(),
        }
        self.last_output = Instant::now();
    }

    /// The model's first words have arrived (or the turn ended): the loading line goes.
    pub(super) fn clear_loading(&mut self) {
        self.card_wait = false;
        let had = self.live.lock().unwrap().thread.loading.take().is_some();
        if had {
            self.emit_thread();
        }
    }

    /// The chat's model changed: take down the preparation made for the old one. Its late answer
    /// is ignored (it is matched by token), and its loading line goes. A preparation that had a
    /// send behind it hands back that send and the ones held behind it.
    pub(super) fn drop_stale_prepare(&mut self) -> Option<(String, Vec<String>)> {
        let p = self.prepare.take()?;
        if p.line {
            self.clear_loading();
        }
        p.sid.map(|sid| (sid, p.held))
    }

    /// Put sends that were waiting on a dropped preparation through the model the chat has now:
    /// prepared afresh when it is a local one, otherwise sent as the turn it was always going to
    /// open.
    pub(super) fn restart_prepare(&mut self, sid: String, held: Vec<String>) {
        if self.begin_prepare(&sid) {
            match self.prepare.as_mut() {
                Some(p) => p.held = held,
                // Back at the start-capacity wait (the server refilled meanwhile): the held
                // sends go in front of it too. Only a refusal leaves them nowhere.
                None => match self.start_wait.as_mut() {
                    Some(w) => w.1.extend(held),
                    None => self.give_back(held),
                },
            }
            return;
        }
        self.opening = Some(sid.clone());
        self.dispatch(&sid);
        for h in held {
            self.dispatch(&h);
        }
    }

    /// Where this chat stands in the queue right now: the class of `sid`'s send, and its place
    /// in line — the one it took when it started to wait, or the next one it would get
    /// ([`Self::next_place`]). The pushed-to-top flag is re-read from the queue's own table,
    /// so a change made from outside the actor takes effect on the next look.
    pub(super) fn my_place(&self, sid: &str) -> (crate::queue::QueueClass, u64) {
        let origin = self
            .submission(sid)
            .map(|s| s.origin)
            .unwrap_or(SubmissionOrigin::Typed);
        let class = if self.is_card_chat() {
            crate::queue::class_for_local(origin.as_str())
        } else {
            crate::queue::class_for_origin(origin.as_str())
        };
        let top = crate::queue::top_of(&self.sh.db, &self.chat_id);
        let mut live = self.live.lock().unwrap();
        live.hold_top = top;
        let seq = live.held_at_start.unwrap_or_else(|| self.next_place());
        (class, seq)
    }

    /// The place in line a turn that starts now gets: the chat's own from a moment ago, or the
    /// end of the line.
    fn next_place(&self) -> u64 {
        self.place
            .and_then(|p| p.kept(self.made.elapsed()))
            .unwrap_or_else(crate::queue::next_seq)
    }

    /// The other chats of ours busy on local model `server`: how many are working, and the ones
    /// held at their start with their standing.
    pub(super) fn server_line(&self, server: &str) -> (usize, Vec<crate::queue::Waiter>) {
        let handles: Vec<ActorHandle> = self
            .sh
            .actors
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| **id != self.chat_id)
            .map(|(_, h)| h.clone())
            .collect();
        let mut working = 0usize;
        let mut waiters = Vec::new();
        for h in handles {
            let l = h.live.lock().unwrap();
            if !l.thread.working() || l.server_id.as_deref() != Some(server) {
                continue;
            }
            match l.held_at_start {
                None => working += 1,
                Some(seq) => waiters.push(crate::queue::Waiter {
                    class: l.hold_class.unwrap_or(crate::queue::QueueClass::Normal),
                    top: l.hold_top,
                    seq,
                }),
            }
        }
        (working, waiters)
    }

    /// The other chats of ours waiting for the Claude plan windows to open again.
    pub(super) fn plan_line(&self) -> Vec<crate::queue::Waiter> {
        let handles: Vec<ActorHandle> = self
            .sh
            .actors
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| **id != self.chat_id)
            .map(|(_, h)| h.clone())
            .collect();
        let mut waiters = Vec::new();
        for h in handles {
            let l = h.live.lock().unwrap();
            match (l.held_at_start, l.hold_reason) {
                (Some(seq), Some(r)) if r != crate::queue::LOCAL_CAP => {
                    waiters.push(crate::queue::Waiter {
                        class: l.hold_class.unwrap_or(crate::queue::QueueClass::Normal),
                        top: l.hold_top,
                        seq,
                    })
                }
                _ => {}
            }
        }
        waiters
    }

    /// How many of our chats are working right now, not counting this one.
    pub(super) fn working_chats(&self) -> usize {
        self.sh
            .actors
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| **id != self.chat_id)
            .filter(|(_, h)| {
                // A chat held at its start is waiting, not working.
                let l = h.live.lock().unwrap();
                l.thread.working() && l.held_at_start.is_none()
            })
            .count()
    }

    /// The queue's whole answer to "may this turn open now", for the saved send `sid`. Only
    /// asked where no turn of this chat is open: a chat mid-turn is never preempted.
    ///
    /// A local chat's place is the line on its server: the server carries at most its own cap
    /// (set in the server's settings) or else `localChatCap` (0 switches the cap off), and only
    /// chats that are working count against it — a chat held at its start is not working, so
    /// waiters never block each other; they go pushed-to-top first, then normal before
    /// background, then in the order they began to wait. What counts as working is the server's
    /// own answer about itself (its busy and waiting counts, whoever's requests those are),
    /// floored by this instance's chats open on it, so a chat waits while the GPU is busy even
    /// when another app or person is using it. The cap is deliberately soft at the margin: a chat that has passed
    /// this check but has not opened its turn yet counts as neither working nor waiting, so
    /// briefly one chat more than the cap can be preparing; it settles as soon as the turn
    /// opens. A chat on Claude instead asks the plan's rules ([`Self::plan_wait`]) and the app's
    /// own working-chat limit. In every case an interactive start is never held, and a
    /// hand-parked chat waits whatever the rest answers.
    pub(super) fn turn_gate(
        &self,
        sid: &str,
    ) -> (
        crate::queue::QueueClass,
        crate::queue::Verdict,
        Option<helm_core::plan_limits::Wait>,
    ) {
        use crate::queue;
        let Some(chat) = self.chat() else {
            return (queue::QueueClass::Normal, queue::Verdict::Go, None);
        };
        let local = local_of(&chat);
        let (class, seq) = self.my_place(sid);
        let mine = queue::Mine {
            class,
            top: self.live.lock().unwrap().hold_top,
            seq,
        };
        let manual = queue::is_manual(&self.sh.db, &self.chat_id);
        let (working, waiters, cap) = match &local {
            // A pay-as-you-go service answers as many at once as it is asked.
            Some((server, _)) if !crate::local::on_card(server) => (0, Vec::new(), usize::MAX),
            Some((server, _)) => {
                // The server's own cap (its settings) beats the default preference.
                let cap = queue::server_cap(&self.sh.db, server).unwrap_or_else(|| {
                    self.sh
                        .db
                        .snapshot(|tx| {
                            Ok::<_, rusqlite::Error>(helm_core::prefs::read(tx, "localChatCap"))
                        })
                        .ok()
                        .flatten()
                        .and_then(|v| v.as_u64())
                        .unwrap_or(DEFAULT_LOCAL_CAP)
                }) as usize;
                // Cap off still orders the waiters; only the working-chat count is lifted.
                let cap = if cap == 0 { usize::MAX } else { cap };
                let (w, waits) = self.server_line(server);
                // The server's own answer about itself is the truth of what it carries — its
                // request being answered plus what it holds waiting, whoever put those there —
                // floored by our own open turns on it, whose requests may not have landed yet.
                // A server that answers nothing about its queue keeps the old instance count.
                let seen = self.server_queue(server);
                (queue::server_working(seen, w), waits, cap)
            }
            None => (0, self.plan_line(), usize::MAX),
        };
        // The plan's rules answer only for chats that run on Claude; every other chat costs the
        // plan nothing. A Start anyway lets exactly its own chat's one start through while they say
        // wait (the Go path spends it); it never reaches an interactive start, which is answered
        // in words instead of queueing.
        let wait =
            if local.is_some() || (self.start_anyway && class != queue::QueueClass::Interactive) {
                None
            } else {
                self.plan_wait(chat.model.as_deref(), Some(sid))
            };
        let at_limit = self.working_chats() >= self.sh.cfg.limits.max_active;
        (
            class,
            queue::decide(
                &mine,
                &waiters,
                working,
                cap,
                wait.is_some(),
                at_limit,
                manual,
            ),
            wait,
        )
    }

    /// What Claude's plan limits say about a turn of this chat opened by the saved send `sid`.
    fn plan_wait(
        &self,
        model: Option<&str>,
        sid: Option<&str>,
    ) -> Option<helm_core::plan_limits::Wait> {
        self.sh
            .db
            .snapshot(|tx| {
                let who = crate::starter::who(tx, &self.chat_id, sid, now())?;
                Ok::<_, rusqlite::Error>(helm_core::plan_limits::read_in(tx, now())?.may_start(
                    who,
                    model,
                    now(),
                ))
            })
            .ok()
            .flatten()
    }

    /// Park this turn start at the chat's start: the send stays saved, the chat shows as
    /// starting and queued, and the queue's own table keeps the reason, class, server and line
    /// place until it opens, goes back or is released.
    pub(super) fn arm_hold(
        &mut self,
        sid: &str,
        class: crate::queue::QueueClass,
        reason: crate::queue::Reason,
        server: Option<&str>,
        ahead: Option<usize>,
    ) {
        if self.start_wait.is_none() {
            self.last_output = Instant::now();
        }
        let seq = self.set_held_at_start(true);
        self.set_queue_reason(Some(reason));
        self.live.lock().unwrap().hold_class = Some(class);
        let hold_server = if reason == crate::queue::LOCAL_CAP {
            server
        } else {
            None
        };
        crate::queue::write_hold(
            &self.sh.db,
            &self.chat_id,
            reason,
            class,
            hold_server,
            seq,
            now(),
        );
        self.set_local_ahead(ahead.map(|a| a as i64));
        self.set_status(ChatStatus::Starting, None);
        self.start_wait = Some((sid.to_owned(), Vec::new()));
    }

    /// Record and announce why this chat's turn start waits (the `chat_activity.queue_reason`
    /// column, read into the chat record's `queueReason`); writes only when it changed.
    pub(super) fn set_queue_reason(&self, on: Option<&'static str>) {
        {
            let mut live = self.live.lock().unwrap();
            if on != Some(crate::queue::CLAUDE_CAPACITY) {
                live.hold_wait = None;
            }
            if live.hold_reason == on {
                return;
            }
            live.hold_reason = on;
        }
        let id = self.chat_id.clone();
        self.write(|t| {
            t.execute(
                "INSERT INTO chat_activity(chat_id, last_activity_at, queue_reason) VALUES (?1, ?2, ?3)
                 ON CONFLICT(chat_id) DO UPDATE SET queue_reason = excluded.queue_reason",
                rusqlite::params![id, now(), on],
            )
        });
        self.emit_chat();
    }

    /// The plain sentence a full plan window answers an interactive start with, in the
    /// transcript and (through the relay's own reply line) back to the speaker or Telegram.
    pub(super) fn claude_full_notice(&self, wait: Option<helm_core::plan_limits::Wait>) -> String {
        crate::queue::claude_full_line(wait, now())
    }

    /// Note that this chat's turn is held at its start (keeping its place if it already was) or
    /// is not. The place is a sequence number taken when the wait began ([`Self::next_place`]).
    pub(super) fn set_held_at_start(&self, on: bool) -> u64 {
        let mut live = self.live.lock().unwrap();
        live.held_at_start = match (on, live.held_at_start) {
            (true, None) => Some(self.next_place()),
            (true, kept) => kept,
            (false, _) => None,
        };
        live.held_at_start.unwrap_or(0)
    }

    /// Every turn start passes the queue's gate here ([`Self::turn_gate`]): one that may go on
    /// a local model gets its model made ready before the turn opens (the memory check, the
    /// load, Ollama's variant), started on the blocking pool, answering true; the turn goes
    /// ahead, or is refused, when it reports back. One that may not yet go waits at the chat's
    /// start — it queues here, where a place is known to free, rather than piling requests
    /// onto a server or a full plan window — and a turn that may open straight away on Claude
    /// answers false, so the caller sends it.
    pub(super) fn begin_prepare(&mut self, sid: &str) -> bool {
        let Some(chat) = self.chat() else {
            return false;
        };
        let local = local_of(&chat);
        // The queue first: nothing refuses a start — what cannot open now waits at the chat's
        // start, and an interactive start with Claude's windows full is answered in words
        // instead of started. A Claude chat's turn opens straight after this answer.
        let (class, verdict, wait) = self.turn_gate(sid);
        let server = local.as_ref().map(|(s, _)| s.as_str());
        match verdict {
            crate::queue::Verdict::Go => {
                crate::queue::clear_auto_hold(&self.sh.db, &self.chat_id);
                self.set_queue_reason(None);
                // A Start anyway has done its one job, whatever else decided this start.
                self.start_anyway = false;
                self.live.lock().unwrap().hold_class = None;
                self.place = self.is_card_chat().then(|| {
                    let (_, seq) = self.my_place(sid);
                    crate::queue::Place::opened(self.place, seq, self.made.elapsed())
                });
                // A chat that waited is a working chat from here on, Claude or local, so the
                // cap counts it.
                self.set_held_at_start(false);
            }
            crate::queue::Verdict::Refuse => {
                let line = if crate::queue::is_manual(&self.sh.db, &self.chat_id) {
                    "This chat is parked in Helm's queue, so nothing was started. Release it in \
                     the queue on the PC, then send it again."
                        .to_owned()
                } else {
                    self.claude_full_notice(wait)
                };
                self.refuse_local(&[sid.to_owned()], &line);
                return true;
            }
            crate::queue::Verdict::Behind(a) => {
                self.arm_hold(sid, class, crate::queue::LOCAL_CAP, server, Some(a));
                return true;
            }
            crate::queue::Verdict::Hold(reason, a) => {
                let ahead = (reason != crate::queue::MANUAL).then_some(a);
                self.arm_hold(sid, class, reason, server, ahead);
                self.live.lock().unwrap().hold_wait =
                    wait.filter(|_| reason == crate::queue::CLAUDE_CAPACITY);
                return true;
            }
        }
        let Some((server_id, model)) = local else {
            return false;
        };
        let Some(seam) = self.sh.local.get().cloned() else {
            self.refuse_local(&[sid.to_owned()], crate::local::NOT_AVAILABLE);
            return true;
        };
        self.set_held_at_start(false);
        // The chat shows as starting while its model is made ready; Stop works as usual. The wait
        // is not silence: the stall flag counts from here, not from the chat's last output.
        self.last_output = Instant::now();
        self.set_status(ChatStatus::Starting, None);
        self.prepare_start(seam, server_id, model, Some(sid.to_owned()));
        true
    }

    /// The first keystroke of a draft in an idle local chat: make its model ready now, so the
    /// turn the message opens rides on this preparation instead of waiting for it. Nothing else
    /// happens: no turn opens, no worker starts, no status changes. A warm-up runs at most once
    /// between turns and never more often than [`WARM_MIN_GAP`] apart; a failed one stays quiet
    /// — the send path reports in its own words when the message goes. A pay-as-you-go model has
    /// nothing to load.
    pub(super) fn warm_now(&mut self) {
        if !self.is_card_chat() || self.prepare.is_some() || self.warmed || self.status().is_busy()
        {
            return;
        }
        // A worker still booting warms itself; a local chat with no worker is the usual case.
        if self.link.is_some() && !self.ready {
            return;
        }
        if self.last_warm.is_some_and(|t| t.elapsed() < WARM_MIN_GAP) {
            return;
        }
        let Some(chat) = self.chat() else { return };
        let Some((server_id, model)) = local_of(&chat) else {
            return;
        };
        let Some(seam) = self.sh.local.get().cloned() else {
            return; // a send would be refused the same way; stay quiet for now
        };
        self.last_warm = Some(Instant::now());
        self.warmed = true;
        self.prepare_start(seam, server_id, model, None);
    }

    /// The preparation itself: [`Prepare`] for `sid` (`None` = a warm-up no send has claimed
    /// yet), the live-state reads, and the seam call on the blocking pool.
    pub(super) fn prepare_start(
        &mut self,
        seam: crate::local::SharedLocal,
        server_id: String,
        model: String,
        sid: Option<String>,
    ) {
        // A warm-up is for a draft: a person is typing.
        let lane = sid
            .as_deref()
            .and_then(|id| self.submission(id))
            .map_or(crate::local::Lane::Typed, |s| {
                crate::local::Lane::of(s.origin)
            });
        self.prepare_count += 1;
        let token = self.prepare_count;
        let for_send = sid.is_some();
        self.prepare = Some(Prepare {
            token,
            sid,
            line: false,
            held: Vec::new(),
            target: (server_id.clone(), model.clone()),
        });
        // Read one at a time: the guard of this chat's own live state is among those taken below.
        let launched = self.live.lock().unwrap().local_model.clone();
        let in_use: Vec<String> = self
            .sh
            .actors
            .lock()
            .unwrap()
            .values()
            .filter_map(|h| h.live.lock().unwrap().local_model.clone())
            .collect();
        let turn = crate::local::LocalTurn {
            chat_id: self.chat_id.clone(),
            server_id,
            model,
            launched,
            in_use,
            lane,
        };
        let weak = self.me.clone();
        let rt = crate::runtime::ChatRuntime {
            sh: self.sh.clone(),
        };
        self.sh.handle.spawn(async move {
            let notes = weak.clone();
            let result = tokio::task::spawn_blocking(move || {
                let note = |text: &str| {
                    if let Some(tx) = notes.upgrade() {
                        let _ = tx.try_send(Cmd::LocalNote {
                            token,
                            text: text.to_owned(),
                        });
                    }
                };
                let result = seam.prepare(&turn, &note);
                // A model that has gone: the chat moves to the one that stands in for it, as if
                // the person had picked that, and the change takes this send along.
                if result.is_err() && for_send && move_to_stand_in(&rt, &*seam, &turn) {
                    return None;
                }
                Some(result)
            })
            .await
            .unwrap_or_else(|e| Some(Err(format!("Helm could not get the model ready: {e}"))));
            if let (Some(tx), Some(result)) = (weak.upgrade(), result) {
                let _ = tx.send(Cmd::LocalPrepared { token, result }).await;
            }
        });
    }

    pub(super) fn on_prepared(&mut self, token: u64, result: Result<String, String>) {
        let Some(p) = self.prepare.take_if(|p| p.token == token) else {
            return; // stopped or replaced meanwhile
        };
        // The chat may have been pointed at another model while this one was made ready. A
        // preparation for the old model cannot answer for the send: prepare the current one with
        // the same send waiting, or (the chat no longer on a local model) drop the answer.
        let current = self.chat().and_then(|c| local_of(&c));
        let mut keep_name = true;
        if current.as_ref() != Some(&p.target) {
            match (current, self.sh.local.get().cloned()) {
                (Some((server, model)), Some(seam)) if result.is_ok() => {
                    let (line, held) = (p.line, p.held);
                    self.prepare_start(seam, server, model, p.sid);
                    if let Some(n) = self.prepare.as_mut() {
                        n.line = line;
                        n.held = held;
                    }
                    return;
                }
                // Not a local chat any more (or no server seam): the name is no use to a launch.
                _ => keep_name = false,
            }
        }
        match (result, p.sid) {
            (Ok(name), Some(sid)) => {
                self.prepared = keep_name.then_some(name);
                self.opening = Some(sid.clone());
                self.dispatch(&sid);
                for held in p.held {
                    self.dispatch(&held);
                }
            }
            (Ok(name), None) => {
                // A warm-up: no turn opens. The next worker launched for this chat asks the
                // server for this model by name, and the loading line it showed, if any, goes.
                self.prepared = keep_name.then_some(name);
                if p.line {
                    self.clear_loading();
                }
            }
            (Err(why), Some(sid)) => {
                let ids = std::iter::once(sid).chain(p.held).collect::<Vec<_>>();
                self.not_made_ready(ids, &why);
            }
            (Err(_), None) => {
                // A warm-up's failure stays quiet — but quiet is not a stuck line: what it
                // showed goes, and the send reports afresh in its own words.
                if p.line {
                    self.clear_loading();
                }
            }
        }
    }

    /// The model could not be made ready. What the person typed goes back to their draft: they are
    /// looking at it. Anything else (a schedule, another chat, the phone) has nobody to send it
    /// again, so it stays, and the chat is tried again as after any other failure.
    fn not_made_ready(&mut self, ids: Vec<String>, why: &str) {
        let (typed, kept): (Vec<String>, Vec<String>) = ids.into_iter().partition(|id| {
            self.submission(id)
                .is_none_or(|s| s.origin == SubmissionOrigin::Typed)
        });
        if kept.is_empty() {
            return self.refuse_local(&typed, why);
        }
        self.give_back(typed);
        self.end_run(Ended::failed(why));
        self.emit_pending();
    }

    /// No turn starts: say why in the transcript, put the typed text back in the draft and leave
    /// the chat idle.
    pub(super) fn refuse_local(&mut self, ids: &[String], why: &str) {
        self.give_back(ids.to_vec());
        self.context_row(ContextKind::Notice, why);
        self.end_run(Ended::not_started(TurnOutcome::Refused));
        self.emit_pending();
    }

    /// A send held at this chat's start (the plan windows, the app's chat limit, a local
    /// server's cap) waits in a chat that shows as starting, and the maintenance tick reopens it
    /// from there. A turn that ends while one still waits is not the held one: it is a turn
    /// Claude Code ran by itself (a background command finished) and it failed or finished with
    /// the chat's status moved on to idle or interrupted. The held start is not over, so it goes
    /// through the gate again now: it opens if the gate lets it, and otherwise the chat shows
    /// as waiting again, with the reason, instead of the send sitting parked unseen.
    pub(super) fn reopen_held_start(&mut self) {
        if self.status().is_busy() {
            return;
        }
        if let Some((sid, held)) = self.take_held_start() {
            self.restart_prepare(sid, held);
        }
    }

    /// The send parked at the start and the ones behind it, taken out of the wait; those that are
    /// no longer saved (given back, rejected) are left out. `None` when nothing is left.
    pub(super) fn take_held_start(&mut self) -> Option<(String, Vec<String>)> {
        let (first, held) = self.start_wait.take()?;
        let mut waiting: Vec<String> = std::iter::once(first)
            .chain(held)
            .filter(|id| {
                self.submission(id)
                    .is_some_and(|s| s.state == SubmissionState::Saved)
            })
            .collect();
        if waiting.is_empty() {
            return None;
        }
        let first = waiting.remove(0);
        Some((first, waiting))
    }
}

/// Blocking. Move the chat off a local model that has gone, to the one that stands in for it.
/// `false`: the model is still there, nothing can stand in, or this conversation does not fit.
fn move_to_stand_in(
    rt: &crate::runtime::ChatRuntime,
    local: &dyn crate::local::LocalModels,
    turn: &crate::local::LocalTurn,
) -> bool {
    let Some(to) = local.stand_in(&turn.server_id, &turn.model, true) else {
        return false;
    };
    let moved = crate::submit::chat_set_model(
        rt,
        ChatSetModelArgs {
            chat_id: turn.chat_id.clone(),
            model: Some(to),
            effort: None,
            reason: Some(format!("{} is no longer available.", turn.model)),
        },
    );
    if let Err(e) = &moved {
        log::info!(
            "chat {}: not moved off {}: {}",
            turn.chat_id,
            turn.model,
            e.message
        );
    }
    moved.is_ok()
}
