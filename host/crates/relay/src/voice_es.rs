//! The Spanish view of the phone's messages, carried up the line.
//!
//! The Spanish layer makes the renderings and decides when the phone should show them; this part
//! only carries them. [`LineEs`] is the layer's way out ([`helm_spanish::PhoneOut`]): a rendering
//! of one phone message goes up as `voice_es`, whether the phone should show Spanish now as
//! `voice_es_state`, and the answer to a selection the phone asked to translate as
//! `voice_es_span`. The hub keeps them in the person's outbox for the phone. What comes back down
//! (`voice_es_events`, `voice_es_translate`) is handled by the voice sink.
//!
//! Each method answers whether the frame was handed to a live line; the layer sends the
//! renderings again when the line comes up.

use crate::client::LineHandle;
use helm_spanish::PhoneOut;
use serde_json::Value;
use std::sync::Arc;

/// The hub drops a `voice_es` frame over this many bytes; a rendering is trimmed to fit.
const MAX_FRAME_BYTES: usize = 60 * 1024;

/// The layer's way to the phone: the relay line.
pub struct LineEs(pub Arc<LineHandle>);

/// `frame` with its glossed words cut from the end until it fits the hub's limit, measured as
/// it is sent (escaped). Words are underlined and glossed for the reader; the text goes whole or
/// not at all: a Spanish text too long for one frame even without its words goes as an empty
/// one marked `tooLong`, which the phone reads as "no Spanish for this message" and keeps the
/// English. Otherwise the hub would drop the frame after it was counted as delivered, and it
/// would never be sent again.
fn fitted(frame: &Value) -> Value {
    let mut frame = frame.clone();
    while frame.to_string().len() > MAX_FRAME_BYTES {
        match frame.get_mut("words").and_then(Value::as_array_mut) {
            Some(words) if !words.is_empty() => {
                let keep = words.len() / 2;
                words.truncate(keep);
            }
            _ => break,
        }
    }
    if frame.to_string().len() > MAX_FRAME_BYTES {
        if let Some(o) = frame.as_object_mut() {
            o.insert("spanish".into(), Value::String(String::new()));
            o.insert("words".into(), Value::Array(Vec::new()));
            o.insert("fixes".into(), Value::Array(Vec::new()));
            o.insert("tooLong".into(), Value::Bool(true));
        }
    }
    frame
}

impl PhoneOut for LineEs {
    fn rendering(&self, hub_person: Option<&str>, phone_id: &str, frame: &Value) -> bool {
        self.0
            .voice_es(hub_person.unwrap_or(""), phone_id, &fitted(frame))
    }

    fn state(&self, hub_person: Option<&str>, active: bool, until: Option<i64>) -> bool {
        self.0
            .voice_es_state(hub_person.unwrap_or(""), active, until)
    }

    fn span(&self, hub_person: Option<&str>, request: &str, answer: &Value) -> bool {
        self.0
            .voice_es_span(hub_person.unwrap_or(""), request, answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nothing_is_queued_while_the_line_is_down_and_the_frames_name_the_person() {
        let (handle, mut rx) = LineHandle::detached_for_tests();
        let out = LineEs(handle.clone());
        let rendering = json!({"mode": "full", "spanish": "Hola."});
        let ask = json!({"text": "the house"});
        // Down: every call says so, so the layer sends again when the line comes up.
        assert!(!out.rendering(Some("7"), "reply-0001", &rendering));
        assert!(!out.state(Some("7"), true, Some(5)));
        assert!(!out.span(None, "q1", &ask));
        assert!(rx.try_recv().is_err());

        handle.set_online_for_tests();
        assert!(out.rendering(Some("7"), "reply-0001", &rendering));
        assert!(out.state(None, false, None));
        assert!(out.span(Some("7"), "q1", &json!({"error": "No local model."})));
        let sent: Vec<Value> = std::iter::from_fn(|| rx.try_recv().ok().map(|(_, v)| v)).collect();
        assert_eq!(
            sent,
            [
                json!({"type": "voice_es", "id": "reply-0001", "rendering": rendering,
                       "personId": "7"}),
                json!({"type": "voice_es_state", "active": false, "until": null}),
                json!({"type": "voice_es_span", "request": "q1", "error": "No local model.",
                       "personId": "7"}),
            ]
        );
    }

    #[test]
    fn a_rendering_too_big_for_the_hub_loses_words_before_it_loses_text() {
        let small = json!({"mode": "full", "spanish": "Hola.", "words": [{"s": "hola"}]});
        assert_eq!(fitted(&small), small);

        let words: Vec<Value> = (0..400)
            .map(|n| json!({"s": format!("palabra{n}"), "l": "x", "g": "y".repeat(100), "w": 20}))
            .collect();
        let text = "a".repeat(30_000);
        let big = json!({"mode": "full", "spanish": text, "words": words, "version": 3});
        let cut = fitted(&big);
        assert!(cut.to_string().len() <= MAX_FRAME_BYTES);
        assert_eq!(cut["spanish"], big["spanish"]);
        assert_eq!(cut["version"], 3);
        assert!(!cut["words"].as_array().unwrap().is_empty());
        assert!(cut["words"].as_array().unwrap().len() < 400);
        assert!(cut.get("tooLong").is_none());

        // Text that is too long on its own (escaping counts: quotes double in size) goes as no
        // Spanish at all, marked, never cut or dropped.
        let huge =
            json!({"mode": "full", "spanish": "\"".repeat(40_000), "words": [], "version": 4});
        let none = fitted(&huge);
        assert!(none.to_string().len() <= MAX_FRAME_BYTES);
        assert_eq!(
            (&none["spanish"], &none["tooLong"], &none["version"]),
            (&json!(""), &json!(true), &json!(4))
        );
    }
}
