//! What Settings > Pay as you go and the card of a media run see. None of it carries a key.

use helm_chats::types::PaidModelInfo;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Settings > Pay as you go.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PaidView {
    /// An OpenRouter key is saved: text models.
    pub has_text_key: bool,
    /// A fal.ai key is saved: clips and pictures.
    pub has_media_key: bool,
    pub monthly_limit_usd: f64,
    /// Spent since the first of this month, by this PC's clock.
    pub spent_usd: f64,
    /// Held for answers, clips and pictures under way.
    pub reserved_usd: f64,
    pub chats_may_use: bool,
    /// The text models the picker lists.
    pub models: Vec<PaidModelInfo>,
    /// Where clips and pictures go; empty is the two defaults below.
    pub output_folder: String,
    pub default_video_folder: String,
    pub default_picture_folder: String,
    /// The last 20 spends, newest first. A chat's answers of one day are one row.
    pub recent: Vec<PaidSpend>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PaidSpend {
    #[ts(type = "number")]
    pub at: i64,
    /// The model, and for a clip or picture what was made.
    pub what: String,
    pub usd: f64,
    /// Worked out by Helm from list prices, not told by the service.
    pub estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub chat_title: Option<String>,
}

/// What a Test button says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PaidTest {
    pub ok: bool,
    pub message: String,
}

/// The answer to a search of OpenRouter's models.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PaidModelsFound {
    pub models: Vec<PaidModelInfo>,
}

/// One approved (or waiting) set of clips and pictures.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PaidRun {
    pub run_id: String,
    pub title: String,
    pub state: PaidRunState,
    pub price_usd: f64,
    pub items: Vec<PaidItem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum PaidRunState {
    /// The person has not answered the card yet.
    Waiting,
    /// They said no, or the card ran out.
    Declined,
    Making,
    Done,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Video,
    Image,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum PaidItemState {
    Waiting,
    Uploading,
    /// The request is on its way: from here on it may be charged.
    Submitting,
    Queued,
    Making,
    Ready,
    Failed,
    Stopped,
}

impl PaidItemState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Uploading => "uploading",
            Self::Submitting => "submitting",
            Self::Queued => "queued",
            Self::Making => "making",
            Self::Ready => "ready",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }

    /// A state read back from the table; an unknown word is an ended item, which nothing sends.
    pub fn parse(s: &str) -> Self {
        match s {
            "waiting" => Self::Waiting,
            "uploading" => Self::Uploading,
            "submitting" => Self::Submitting,
            "queued" => Self::Queued,
            "making" => Self::Making,
            "ready" => Self::Ready,
            "stopped" => Self::Stopped,
            _ => Self::Failed,
        }
    }

    pub fn ended(self) -> bool {
        matches!(self, Self::Ready | Self::Failed | Self::Stopped)
    }
}

/// One clip or picture of a run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PaidItem {
    pub index: u32,
    pub kind: MediaKind,
    pub model_name: String,
    pub prompt: String,
    /// The clip's length; absent for a picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub seconds: Option<u32>,
    pub resolution: String,
    pub price_usd: f64,
    pub state: PaidItemState,
    /// The finished file on this PC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub ended_at: Option<i64>,
}
