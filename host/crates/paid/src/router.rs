//! The models a chat can run on besides Claude: the local servers and the pay-as-you-go service,
//! behind the one door the chats have.
//!
//! Every question about a server goes to the local service unchanged, unless it is about
//! [`PAID_PROVIDER`]. A paid model is in no list a background job picks from, holds no graphics
//! card and has no queue, so each question about those has an empty answer here.

use crate::service::Paid;
use helm_chats::local::{
    paid_split, CardBusy, CardHeld, GpuHold, LocalModels, LocalServer, LocalTurn, QueueInfo,
    SharedLocal, PAID_PROVIDER,
};
use helm_chats::types::{ChatSource, LocalModelInfo, OffServer, PaidModelInfo};
use helm_core::plan_limits::Who;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

pub struct Router {
    local: SharedLocal,
    paid: Arc<Paid>,
}

impl Router {
    pub fn new(local: SharedLocal, paid: Arc<Paid>) -> Arc<Self> {
        Arc::new(Self { local, paid })
    }
}

fn is_paid(server: &str) -> bool {
    server == PAID_PROVIDER
}

impl LocalModels for Router {
    fn label(&self, server: &str, model: &str) -> String {
        if is_paid(server) {
            return self.paid.label(model);
        }
        self.local.label(server, model)
    }

    fn knows(&self, server: &str) -> bool {
        if is_paid(server) {
            return self.paid.has_key(crate::keys::Service::OpenRouter);
        }
        self.local.knows(server)
    }

    fn available(&self, server: &str) -> bool {
        if is_paid(server) {
            return self.knows(server);
        }
        self.local.available(server)
    }

    fn server(&self, server: &str, model: &str, chat: Option<&str>) -> Result<LocalServer, String> {
        if is_paid(server) {
            return self.paid.server(model, chat);
        }
        self.local.server(server, model, chat)
    }

    fn prepare(&self, turn: &LocalTurn, progress: &dyn Fn(&str)) -> Result<String, String> {
        if is_paid(&turn.server_id) {
            return self.paid.prepare(&turn.model);
        }
        self.local.prepare(turn, progress)
    }

    fn finished(&self, chat: &str, server: &str, model: &str) {
        if !is_paid(server) {
            self.local.finished(chat, server, model);
        }
    }

    fn catalogue(&self, refresh: bool) -> Vec<LocalModelInfo> {
        self.local.catalogue(refresh)
    }

    fn checked_catalogue(&self) -> Vec<LocalModelInfo> {
        self.local.checked_catalogue()
    }

    fn sees_pictures(&self, server: &str, model: &str) -> Option<bool> {
        if is_paid(server) {
            return self.paid.model(model).map(|m| m.vision);
        }
        self.local.sees_pictures(server, model)
    }

    fn window(&self, server: &str, model: &str) -> Option<u64> {
        if is_paid(server) {
            return self.paid.model(model).map(|m| m.context);
        }
        self.local.window(server, model)
    }

    fn ceiling(&self, server: &str, model: &str) -> Option<u64> {
        if is_paid(server) {
            return self.window(server, model);
        }
        self.local.ceiling(server, model)
    }

    fn refresh_server(&self, server: &str) {
        if !is_paid(server) {
            self.local.refresh_server(server);
        }
    }

    fn off_servers(&self) -> Vec<OffServer> {
        self.local.off_servers()
    }

    fn queue(&self, server: &str) -> Option<QueueInfo> {
        if is_paid(server) {
            return None;
        }
        self.local.queue(server)
    }

    fn answers(&self, server: &str) -> Option<bool> {
        if is_paid(server) {
            return None;
        }
        self.local.answers(server)
    }

    fn unloaded(&self) -> bool {
        self.local.unloaded()
    }

    fn gpu_hold(&self) -> Option<GpuHold> {
        self.local.gpu_hold()
    }

    fn source_pick(&self, source: ChatSource, who: Who) -> Option<(String, Option<String>)> {
        self.local.source_pick(source, who)
    }

    fn small_job_model(&self, may_load: bool) -> Option<(String, String)> {
        self.local.small_job_model(may_load)
    }

    fn can_run(&self, model: &str) -> bool {
        match paid_split(model) {
            Some(m) => self.paid.can_run(m),
            None => self.local.can_run(model),
        }
    }

    fn source_list(&self, source: ChatSource) -> Vec<String> {
        self.local.source_list(source)
    }

    fn automatic_source_models(&self) -> Vec<String> {
        self.local.automatic_source_models()
    }

    fn picture_in_progress(&self) -> bool {
        self.local.picture_in_progress()
    }

    fn make_room_for_pictures(&self, chat: &str, image_model: &str) -> Vec<String> {
        self.local.make_room_for_pictures(chat, image_model)
    }

    fn card_for_pictures(
        &self,
        chat: &str,
        count: u32,
        stop: &AtomicBool,
        note: &dyn Fn(&str),
    ) -> Result<Option<CardHeld>, String> {
        self.local.card_for_pictures(chat, count, stop, note)
    }

    fn card_busy(&self, chat: &str, server: &str) -> Option<CardBusy> {
        if is_paid(server) {
            return None;
        }
        self.local.card_busy(chat, server)
    }

    fn stand_in(&self, server: &str, model: &str, ask: bool) -> Option<String> {
        if is_paid(server) {
            return None;
        }
        self.local.stand_in(server, model, ask)
    }

    fn missing(&self, server: &str, model: &str) -> bool {
        if is_paid(server) {
            return self.paid.catalogue.was_read() && self.paid.model(model).is_none();
        }
        self.local.missing(server, model)
    }

    fn paid_catalogue(&self) -> Vec<PaidModelInfo> {
        self.paid.picker_models(&self.paid.settings())
    }

    fn chats_may_pay(&self) -> bool {
        self.paid.settings().chats_may_use
    }
}
