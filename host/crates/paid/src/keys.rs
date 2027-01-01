//! The two keys, sealed in the credential store. They are typed in Settings and read only to build
//! a request's `Authorization` header; nothing here or above it answers with one.

use helm_core::credentials::CredentialStore;
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    /// Text models.
    OpenRouter,
    /// Clips and pictures.
    Fal,
}

impl Service {
    pub fn name(self) -> &'static str {
        match self {
            Self::OpenRouter => "OpenRouter",
            Self::Fal => "fal.ai",
        }
    }

    /// How the spend ledger names it.
    pub fn id(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter",
            Self::Fal => "fal",
        }
    }

    fn credential(self) -> (&'static str, &'static str) {
        match self {
            Self::OpenRouter => ("openrouter", "openrouter-key"),
            Self::Fal => ("fal-ai", "fal-ai-key"),
        }
    }
}

/// Whether `raw` can be a key: 8 to 300 letters, digits and `_ - . : ~ + / =`. Narrow on purpose: it
/// keeps a `${NAME}` placeholder, quotes, spaces and line breaks out of a request header.
pub fn valid(raw: &str) -> bool {
    (8..=300).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:~+/=".contains(&b))
}

/// Seal a typed key. The error is a fixed sentence: it never carries the input.
pub fn set(creds: &CredentialStore, service: Service, raw: &str) -> Result<(), String> {
    let key = raw.trim();
    if !valid(key) {
        return Err(format!(
            "That does not look like a {} key: it should be one run of letters, digits and dashes with no spaces.",
            service.name()
        ));
    }
    let (name, identity) = service.credential();
    creds
        .write(name, identity, key.as_bytes())
        .map_err(|_| "The key could not be saved in the credential store.".to_owned())
}

pub fn forget(creds: &CredentialStore, service: Service) -> Result<(), String> {
    creds
        .forget(service.credential().0)
        .map_err(|_| "The key could not be removed from the credential store.".to_owned())
}

/// The stored key. A store failure reads as no key; it is never turned into plaintext.
pub fn read(creds: &CredentialStore, service: Service) -> Option<String> {
    let (name, identity) = service.credential();
    let key = String::from_utf8(creds.read(name, identity).ok()?).ok()?;
    valid(&key).then_some(key)
}
