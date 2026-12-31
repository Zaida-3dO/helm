//! What Helm keeps for web search: the Brave key (sealed in the credential store, never read back
//! by anything but the search call) and a small settings record.

use helm_core::credentials::CredentialStore;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::{json, Value};

pub const CRED_NAME: &str = "brave-search";
pub const CRED_IDENTITY: &str = "brave-search-key";

/// The settings record: the user's, in Settings > Web search.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// Claude chats get the search tool too (local-model chats always do, while a key is set).
    pub offer_in_claude_chats: bool,
}

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS web_search_settings (
             id     INTEGER PRIMARY KEY CHECK (id = 1),
             value  TEXT NOT NULL
         );",
    )
}

/// Read leniently: a missing or odd field is its default.
pub fn load(tx: &Transaction<'_>) -> Settings {
    let raw: Option<String> = tx
        .query_row(
            "SELECT value FROM web_search_settings WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let v: Value = raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    Settings {
        offer_in_claude_chats: v["offerInClaudeChats"].as_bool().unwrap_or(false),
    }
}

pub fn save(tx: &Transaction<'_>, s: &Settings) -> rusqlite::Result<()> {
    let v = json!({"offerInClaudeChats": s.offer_in_claude_chats});
    tx.execute(
        "INSERT INTO web_search_settings (id, value) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET value = excluded.value",
        [v.to_string()],
    )?;
    Ok(())
}

/// Whether `raw` can be a Brave key: 8 to 200 letters, digits and `_ - . ~ + / =`. Narrow on
/// purpose: it also keeps a `${NAME}` placeholder, quotes and spaces out of a request header.
pub fn valid_key(raw: &str) -> bool {
    (8..=200).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.~+/=".contains(&b))
}

const BAD_KEY: &str = "That does not look like a Brave search key: it should be one run of \
                       letters and digits with no spaces.";

/// Seal a typed key. The error is a fixed sentence: it never carries the input.
pub fn set_key(creds: &CredentialStore, raw: &str) -> Result<(), String> {
    let key = raw.trim();
    if !valid_key(key) {
        return Err(BAD_KEY.to_owned());
    }
    creds
        .write(CRED_NAME, CRED_IDENTITY, key.as_bytes())
        .map_err(|_| "The key could not be saved in the credential store.".to_owned())
}

pub fn forget_key(creds: &CredentialStore) -> Result<(), String> {
    creds
        .forget(CRED_NAME)
        .map_err(|_| "The key could not be removed from the credential store.".to_owned())
}

/// The stored key. A store failure reads as no key; it is never turned into plaintext.
pub fn read_key(creds: &CredentialStore) -> Option<String> {
    let bytes = creds.read(CRED_NAME, CRED_IDENTITY).ok()?;
    let key = String::from_utf8(bytes).ok()?;
    valid_key(&key).then_some(key)
}
