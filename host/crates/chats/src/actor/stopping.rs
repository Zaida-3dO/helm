//! Stopping a turn: a Stop, and the archive that stops a working chat. The deadline that closes a
//! worker which does not settle runs with the other timers.

use super::*;

impl Actor {
    /// The chat was archived: retire the idle worker, or stop the running turn with a short
    /// deadline (the kill path is the ordinary stop deadline). Nothing sends from here on.
    pub(super) fn on_archived(&mut self) {
        self.archived = true;
        // An archived chat rolls over no more: a roll over it asked for is dropped, and so is a
        // self-archive it was holding.
        crate::rollover::turn_stopped(&self.chat_id);
        crate::selfarchive::forget(&self.chat_id);
        // An archived chat announces nothing (the completion is not written for it), but the hold
        // and the busy mark go.
        self.release_stop_hold(true);
        if !self.status().is_busy() {
            self.on_cmd(Cmd::Retire);
            return;
        }
        self.retiring = true;
        let (reply, _) = oneshot::channel();
        self.stop(reply, false);
        if self.stopping.is_some() {
            self.clear_timer(|t| matches!(t, Timer::StopDeadline));
            let lim = self.sh.cfg.limits.archive_stop;
            self.add_timer(lim, Timer::StopDeadline);
        }
    }

    pub(super) fn stop(&mut self, reply: oneshot::Sender<ChatStatus>, resend: bool) {
        let status = self.status();
        if !status.is_busy() {
            // A Stop on a chat whose turn end is being checked ends the check: it finishes now.
            self.release_stop_hold(true);
            let _ = reply.send(status);
            return;
        }
        if let Some(p) = self.prepare.take() {
            // Stopped while the model was being made ready: nothing was sent, so what was typed
            // goes back to the draft. (A warm-up no send had claimed is never stopped here: the
            // chat is idle, and the stop returns before this.)
            self.give_back(p.sid.into_iter().chain(p.held).collect());
            self.clear_loading();
        }
        if let Some((sid, held)) = self.start_wait.take() {
            // Waiting at the start — the server's cap, the plan windows, the app's limit or a
            // hand-park: nothing reached the server or the plan either.
            self.give_back(std::iter::once(sid).chain(held).collect());
            self.set_local_ahead(None);
            self.set_held_at_start(false);
            self.set_queue_reason(None);
            crate::queue::clear_auto_hold(&self.sh.db, &self.chat_id);
        }
        if let Some(s) = self.stopping.as_mut() {
            s.replies.push(reply);
            s.resend &= resend;
            // Someone else wants the turn to end too: it is no longer only the switch's stop.
            s.switch = false;
            return;
        }
        // The opening message went to the worker and nothing shows Claude Code read it: the
        // turn never began, and a worker that never got going cannot be trusted to say it has
        // stopped. It is closed instead of asked, and the stop is reported once it is gone.
        let never_began =
            self.link.is_some() && self.timers.iter().any(|(_, t)| *t == Timer::StartReady);
        self.stopping = Some(StopState {
            replies: vec![reply],
            resend,
            close_worker: never_began,
            switch: false,
        });
        self.stop_close_sent = false;
        self.set_status(ChatStatus::Stopping, None);
        let lim = self.sh.cfg.limits.stop;
        self.add_timer(lim, Timer::StopDeadline);
        if self.link.is_none() {
            // Nothing is running behind the status: settle at once.
            self.settle(TurnOutcome::Stopped, None);
            return;
        }
        if never_began {
            self.clear_timer(|t| *t == Timer::StartReady);
            self.stop_close_sent = true;
            self.link_closing = true;
            if let Some(l) = &self.link {
                l.terminate();
            }
            return;
        }
        self.request(json!({"type": "abort"}), Pending::Abort);
    }
}
