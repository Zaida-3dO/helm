//! The word card's speaker: the voice service on this computer and nothing else. The address is
//! the loopback one the voice service listens on, held to the same rule as every other local
//! server: plain http on this machine, never sent anywhere, never logged. The page never talks to
//! it: the host fetches the sound and hands it over, so the browser sees no address of its own.
//!
//! The house speaker's voice is never touched: the voice is always named here, and the Latin
//! American voice when the reader's Spanish is and one is installed.

use serde_json::{json, Value};
use std::time::Duration;

/// Where the voice service listens.
pub const VOICE_URL: &str = "http://127.0.0.1:18960";
/// The installed Spanish voice (Piper, CC0).
pub const DEFAULT_VOICE: &str = "es_ES-davefx-medium";
/// The most characters one call speaks.
pub const MAX_SPEECH_CHARS: usize = 1_000;

/// What the card needs to know before it draws the speaker button.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct EsSpeechState {
    /// Whether a voice service answered here.
    pub available: bool,
    /// The voice the card will ask for.
    pub voice: String,
}

/// How long the service has to say what it can do: it is asked while a card draws.
const LIST_TIMEOUT: Duration = Duration::from_millis(1_500);
/// How long it has to speak: a long sentence takes seconds to make.
const SPEAK_TIMEOUT: Duration = Duration::from_secs(60);

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(LIST_TIMEOUT))
        .timeout_global(Some(timeout))
        .user_agent("helm-spanish")
        .build()
        .new_agent()
}

/// The voices the service lists, empty when it does not answer.
fn voices() -> Vec<String> {
    let Ok(mut resp) = agent(LIST_TIMEOUT)
        .get(&format!("{VOICE_URL}/v1/voices"))
        .call()
    else {
        return Vec::new();
    };
    let text = resp
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .unwrap_or_default();
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    v.get("voices")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A voice for the reader's Spanish: a Latin American one when the layer is set to it and one is
/// installed, else the installed Spain voice. Never the house speaker's voice, which is named
/// nowhere here.
pub fn voice_for(voices: &[String], dialect: Option<&str>) -> String {
    if dialect == Some("es-419") {
        if let Some(v) = voices.iter().find(|v| {
            v.starts_with("es_419")
                || v.starts_with("es_MX")
                || v.starts_with("es_AR")
                || v.starts_with("es_US")
        }) {
            return v.clone();
        }
    }
    if voices.iter().any(|v| v == DEFAULT_VOICE) {
        return DEFAULT_VOICE.to_owned();
    }
    voices.first().cloned().unwrap_or_default()
}

/// Whether there is a voice service here, and the voice the card would use.
pub fn state(dialect: Option<&str>) -> EsSpeechState {
    let voices = voices();
    let voice = voice_for(&voices, dialect);
    EsSpeechState {
        available: !voices.is_empty() && !voice.is_empty(),
        voice,
    }
}

/// Speak `text` with the voice service; the wav bytes, or a plain sentence for the card.
pub fn speak(text: &str, voice: &str) -> Result<Vec<u8>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("There is nothing to speak.".into());
    }
    if text.chars().count() > MAX_SPEECH_CHARS {
        return Err(format!("At most {MAX_SPEECH_CHARS} characters at a time."));
    }
    let body = json!({ "input": text, "voice": voice, "response_format": "wav" });
    let mut resp = agent(SPEAK_TIMEOUT)
        .post(&format!("{VOICE_URL}/v1/audio/speech"))
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(|e| format!("The voice service could not be reached: {e}."))?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!(
            "The voice service answered {status}; the Spanish cannot be spoken here."
        ));
    }
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(8 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| format!("The voice service's answer could not be read: {e}."))?;
    if bytes.is_empty() {
        return Err("The voice service had nothing to say.".into());
    }
    Ok(bytes)
}
