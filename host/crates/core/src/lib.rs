//! Helm host core: the durable profile and everything stored in it.
//!
//! | Module | What |
//! |---|---|
//! | [`profile`] | the profile directory and `app.lock` |
//! | [`privfs`] | owner-only atomic writes, no-follow reads |
//! | [`db`] | WAL, single writer, snapshot readers, migrations |
//! | [`revisions`] | CAS and keyed revisions |
//! | [`drafts`] | `draft_revision` compare-and-set |
//! | [`hidden`] | invisible and direction-changing characters, screened out of labels and shortcuts |
//! | [`secrets`] | the check for text that looks like a credential |
//! | [`share_link`] | a password share link caught in text, before anything else reads it |
//! | [`hostlog`] | the host's own log in a rolling file, for release builds without a console |
//! | [`prefs`] | the preference registry and its classes |
//! | [`credentials`] | AES-256-GCM envelopes; key in Credential Manager |
//! | [`recovery`] | startup recovery of interrupted work |
//! | [`lifecycle`] | quit |
//! | [`trail`] | run record, heartbeat and unclean-start note, so a silent end can be read later |
//! | [`plan_limits`] | the rules on Claude's plan limits: may this turn start now, and if not, when |
//! | [`ops`] | the `api` ops this crate serves |

pub mod chat_token;
pub mod credentials;
pub mod db;
pub mod drafts;
pub mod hidden;
pub mod hostlog;
pub mod lifecycle;
pub mod ops;
pub mod plan_limits;
pub mod prefs;
pub mod privfs;
pub mod profile;
pub mod recovery;
pub mod revisions;
pub mod scope;
pub mod secrets;
pub mod share_link;
pub mod shown_files;
pub mod trail;

/// Milliseconds since the Unix epoch.
#[cfg(feature = "test-clock")]
pub fn now_ms() -> i64 {
    // The clock a test's runtime keeps, which it may stop and move: stored times and timers then
    // agree. Off a paused runtime this is the real time. A test's clock may have stopped before
    // another test in the process first asked for the time, so it counts from there both ways.
    static START: std::sync::LazyLock<(std::time::Instant, i64)> =
        std::sync::LazyLock::new(|| (std::time::Instant::now(), wall_ms()));
    let (start, wall) = *START;
    let now = tokio::time::Instant::now().into_std();
    match now.checked_duration_since(start) {
        Some(after) => wall + after.as_millis() as i64,
        None => wall - start.duration_since(now).as_millis() as i64,
    }
}

/// Milliseconds since the Unix epoch.
#[cfg(not(feature = "test-clock"))]
pub fn now_ms() -> i64 {
    wall_ms()
}

fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Lowercase hex SHA-256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}
