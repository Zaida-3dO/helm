//! Password share links, taken out of everything on its way into a chat
//! ([`helm_core::share_link`]). The window's ops pass through [`Scrub`], which the dispatcher runs
//! before any handler or interceptor; the sends that are no op (another chat's, a phone's, a
//! schedule's, a recorded exchange) call [`ChatRuntime::catch_links`] themselves.
//!
//! The link is taken out whether or not anything can keep it.

use crate::ChatRuntime;
use base64::Engine as _;
use helm_core::share_link::{self, LinkKeeper};
use helm_ipc::{ArgScrubber, OpCtx};
use serde_json::Value;
use std::sync::Arc;

/// Ops whose text is left as it is: the one that hands a link to be kept, and keystrokes for a
/// terminal, which are no message.
const AS_TYPED: &[&str] = &["login_link_keep", "terminal_write"];

impl ChatRuntime {
    /// Install whoever keeps caught links.
    pub fn set_link_keeper(&self, keeper: Arc<dyn LinkKeeper>) {
        let _ = self.sh.links.set(keeper);
    }

    /// Take every share link out of `text`, keeping each for `chat_id` (empty: not known yet).
    /// Answers the ids they are kept under.
    pub fn catch_links(&self, chat_id: &str, text: &mut String) -> Vec<String> {
        let Some((clean, links)) = share_link::redact(text) else {
            return Vec::new();
        };
        *text = clean;
        let Some(keeper) = self.sh.links.get() else {
            log::warn!("chats: a login link was taken out and nothing here keeps it");
            return Vec::new();
        };
        links
            .into_iter()
            .filter_map(|link| keeper.keep(chat_id, &link))
            .collect()
    }

    /// Name the chat of links caught before it was known.
    pub fn assign_links(&self, ids: &[String], chat_id: &str) {
        if let Some(keeper) = self.sh.links.get() {
            for id in ids {
                keeper.assign(id, chat_id);
            }
        }
    }

    /// A text file without its share links; `None` when it holds none.
    pub fn catch_file_links(&self, chat_id: &str, bytes: &[u8]) -> Option<Vec<u8>> {
        let mut text = std::str::from_utf8(bytes).ok()?.to_owned();
        if !share_link::contains(&text) {
            return None;
        }
        self.catch_links(chat_id, &mut text);
        Some(text.into_bytes())
    }
}

fn holds_link(v: &Value) -> bool {
    match v {
        Value::String(s) => share_link::contains(s),
        Value::Array(a) => a.iter().any(holds_link),
        Value::Object(o) => o.values().any(holds_link),
        _ => false,
    }
}

fn clean(rt: &ChatRuntime, chat_id: &str, v: &mut Value) {
    match v {
        Value::String(s) => {
            rt.catch_links(chat_id, s);
        }
        Value::Array(a) => a.iter_mut().for_each(|v| clean(rt, chat_id, v)),
        Value::Object(o) => o.values_mut().for_each(|v| clean(rt, chat_id, v)),
        _ => {}
    }
}

/// The dispatcher's [`helm_ipc::ScrubArgs`] service.
pub struct Scrub;

impl ArgScrubber for Scrub {
    fn scrub(&self, ctx: &OpCtx, op: &str, args: &mut Value) {
        if AS_TYPED.contains(&op) {
            return;
        }
        let Some(rt) = ctx.services.get::<ChatRuntime>() else {
            return;
        };
        let chat = args
            .get("chatId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if holds_link(args) {
            clean(&rt, &chat, args);
        }
        // A file handed over as bytes: a text file can hold a link too.
        if op.starts_with("attachment_") {
            let b64 = base64::engine::general_purpose::STANDARD;
            let file = args
                .get("bytes")
                .and_then(Value::as_str)
                .and_then(|s| b64.decode(s).ok())
                .and_then(|bytes| rt.catch_file_links(&chat, &bytes));
            if let Some(bytes) = file {
                args["bytes"] = Value::String(b64.encode(bytes));
            }
        }
    }
}
