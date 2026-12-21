//! The phone's side of the layer: what the relay line calls to hand over a phone message, a
//! batch of the reader's events, a selection to translate or "the line came up", and the seam
//! ([`PhoneOut`]) the relay implements to carry the answers back.
//!
//! The renderings that travel are the same ones the desktop shows, keyed by the text; the phone
//! gets them only while the layer is on for its person and its own switch is on.

use super::plan::Kind;
use crate::settings::Spanish;
use serde_json::Value;
use std::sync::Arc;

/// Whose words a phone message holds.
pub type PhoneKind = Kind;

/// What the layer sends to the phone. Each method answers whether the frame was handed to a live
/// line (false: nobody to send to; the layer sends the renderings again when the line comes up).
pub trait PhoneOut: Send + Sync {
    /// A rendering for the phone message `phone_id`: `{mode, spanish, words: [{s, l, g, w}],
    /// fixes: [{written, fixed}], version}`.
    fn rendering(&self, hub_person: Option<&str>, phone_id: &str, frame: &Value) -> bool;

    /// Whether the phone should show Spanish now, and until when that holds (epoch ms).
    fn state(&self, hub_person: Option<&str>, active: bool, until: Option<i64>) -> bool;

    /// The answer to a selection the phone asked to translate: `{text}` or `{error}`.
    fn span(&self, hub_person: Option<&str>, request: &str, answer: &Value) -> bool;
}

impl Spanish {
    /// Install the carrier of frames to the phone (the relay does, once).
    pub fn set_phone_out(&self, out: Arc<dyn PhoneOut>) {
        if let Some(r) = self.render.get() {
            r.set_phone_out(out);
        }
    }

    /// A message was shown on the phone: queue its rendering when the layer is on for the person
    /// and the phone is to show it. `chat_id` and `message_id` name the chat row when there is one.
    pub fn note_phone_message(
        &self,
        hub_person: Option<&str>,
        phone_id: &str,
        kind: PhoneKind,
        chat_id: Option<&str>,
        message_id: Option<i64>,
        text: &str,
    ) {
        if let Some(r) = self.render.get() {
            r.note_phone_message(hub_person, phone_id, kind, chat_id, message_id, text);
        }
    }

    /// What the phone reports: `{id, seen, taps: [lemma], spans: [text], at}` for each message.
    pub fn phone_events(&self, hub_person: Option<&str>, events: &[Value]) {
        if let Some(r) = self.render.get() {
            r.phone_events(hub_person, events);
        }
    }

    /// A selection the phone asked to translate; the answer goes out through [`PhoneOut::span`].
    pub fn phone_span(&self, hub_person: Option<&str>, request: &str, text: &str, to: &str) {
        if let Some(r) = self.render.get() {
            r.phone_span(hub_person, request, text, to);
        }
    }

    /// The line to the phone came up: send the current state, and the renderings it missed.
    pub fn phone_state_now(&self, hub_person: Option<&str>) {
        if let Some(r) = self.render.get() {
            r.phone_state_now(hub_person);
        }
    }
}
