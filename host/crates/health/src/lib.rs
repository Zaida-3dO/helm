//! The Health page's rows, made on the PC: what each surface says about itself, in plain words —
//! what is wrong and what to do, never a status code. One place makes them for two readers: the
//! desktop's Health place draws the `health_get` op, and the phone's `app_health` tool answers the
//! same rows (with a source that could not be read saying so in its own row, and a reason that did
//! not come from Helm replaced by a fixed sentence).
//!
//! The honesty rules live in [`rows`] and are unit-tested: a server nobody has asked reads "not
//! checked yet", never "up"; a hub that is not set up is never a green light; a channel row says
//! what this PC does, not that the far end is alive.

pub mod readiness;
pub mod rows;
pub mod schedule_model;
pub mod services_rows;
pub mod snapshot;

pub use snapshot::{register_host_tools, register_ops, snapshot};

use serde::Serialize;

/// One source's fetch: its value, or why it could not be had.
#[derive(Clone, Debug)]
pub enum Look<T> {
    Value(T),
    Why(String),
}

/// Whether a row's reason words go out as they came, or as the fixed sentence: the window's own
/// answer keeps them; a reader outside the window never sees a reason Helm did not write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scrub {
    Keep,
    Fixed,
}

/// The fixed sentence that stands in for a reason that did not come from Helm.
pub const FIXED_REASON: &str = "The reason is kept on this PC.";

/// A source's error words for a row's `sub`: as they came when [`Scrub::Keep`], the fixed
/// sentence when [`Scrub::Fixed`], and nothing when there were no error words.
pub(crate) fn why_text(scrub: Scrub, why: Option<&str>) -> Option<String> {
    let why = why.filter(|w| !w.is_empty())?;
    Some(match scrub {
        Scrub::Keep => why.to_owned(),
        Scrub::Fixed => FIXED_REASON.to_owned(),
    })
}

impl<T> Look<T> {
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Value(v) => Some(v),
            Self::Why(_) => None,
        }
    }
    pub fn why(&self) -> Option<&str> {
        match self {
            Self::Value(_) => None,
            Self::Why(w) => Some(w),
        }
    }
}

/// The state word's colour, as the page's tile reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    Ok,
    Danger,
    Warn,
    Plain,
}

/// What the row's icon is; the pane maps it to a glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Icon {
    Link,
    Plane,
    Mic,
    Speaker,
    Server,
    Bolt,
    Mail,
    Clock,
    Alert,
}

/// One row: a surface's own words about itself.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthRow {
    pub id: String,
    pub icon: Icon,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    /// The state word at the right end.
    pub meta: String,
    pub tone: Tone,
    /// Switched off or on hold: greyed, still readable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off: Option<bool>,
    /// The Settings pane that fixes or checks it, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
}

impl HealthRow {
    fn new(id: &str, icon: Icon, title: &str, meta: &str, tone: Tone, sub: Option<String>) -> Self {
        Self {
            id: id.to_owned(),
            icon,
            title: title.to_owned(),
            sub,
            meta: meta.to_owned(),
            tone,
            off: None,
            pane: None,
        }
    }
}

/// One group of rows, under its heading.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthGroup {
    pub id: String,
    pub label: String,
    pub rows: Vec<HealthRow>,
}

/// The whole Health place: when it was looked at, and the groups in order (the background services
/// first). Times are Unix milliseconds, so a reader writes them in its own clock.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthSnapshot {
    pub checked_at: i64,
    pub groups: Vec<HealthGroup>,
}
