//! The shapes shared with the UI (generated into `ui/src/api/generated/schedules/`).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// When a schedule fires. Times are Unix milliseconds; weekdays count from Monday = 0 and days of
/// the month from 1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Timing {
    /// Once, at an instant.
    Once {
        #[ts(type = "number")]
        at: i64,
    },
    /// Every `seconds` (60 to a year), starting at `startAt` or one period from creation.
    #[serde(rename_all = "camelCase")]
    Interval {
        #[ts(type = "number")]
        seconds: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number | null", optional)]
        start_at: Option<i64>,
    },
    /// At a local time of day on chosen weekdays.
    Weekly { hour: u8, minute: u8, days: Vec<u8> },
    /// At a local time of day on chosen days of the month (1 to 31). In a month too short for a
    /// chosen day, that day is the month's last day.
    Monthly { hour: u8, minute: u8, days: Vec<u8> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ScheduleState {
    Active,
    Paused,
    Completed,
    Cancelled,
}

impl ScheduleState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "paused" => Self::Paused,
            "completed" => Self::Completed,
            "cancelled" => Self::Cancelled,
            _ => Self::Active,
        }
    }
}

/// What a run does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ScheduleKind {
    /// Sends the message as a prompt to a chat.
    #[default]
    Prompt,
    /// Shows the message to the user as a note; no prompt is sent and no chat is touched.
    Reminder,
    /// Runs a program, with no model involved. Its exit code says whether there is anything to
    /// send the message for (see [`crate::script`]).
    Script,
}

/// One model of a schedule's list: a Claude model id or `local/<server>/<model>`, and the effort
/// it runs at when the list gives one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelChoice {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub effort: Option<String>,
}

/// Where a prompt goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum Destination {
    /// One existing chat.
    #[default]
    Chat,
    /// A fresh chat in a project, started for each run.
    NewChat,
}

/// What a schedule says; stored as one JSON document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct Definition {
    pub title: String,
    /// What to send or show. Only a [`ScheduleKind::Script`] schedule may leave it empty: its
    /// program is then all it does.
    pub message: String,
    /// What the schedule does and why, in one or two sentences. Every schedule made from now on
    /// carries one; one made before this field keeps working without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub description: Option<String>,
    pub timing: Timing,
    #[serde(default)]
    pub kind: ScheduleKind,
    #[serde(default)]
    pub destination: Destination,
    /// The existing chat a prompt is sent into. For a reminder it is the chat to open from the
    /// note (empty for none); empty for a new-chat destination.
    #[serde(default)]
    pub chat_id: String,
    /// The folder project a new-chat destination starts its chats in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub project_id: Option<String>,
    /// The board a new-chat destination shows its chats on. Missing, or no longer open when a run
    /// is due: the board over the folder, else the default board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub board_id: Option<String>,
    /// The chat whose agent made this schedule, when it is not the one it sends into, so the
    /// receiving chat can see the prompt came from another chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub created_by_chat: Option<String>,
    /// A chat made this, or changed what it sends, with no person asking: what its runs send is
    /// nobody's request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub unasked: bool,
    /// The models a new-chat destination opens its chats on, first choice first: a run takes the
    /// first one that can run then. Empty: the models listed for schedules in Settings, then the
    /// new-chat default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<ModelChoice>>", optional)]
    pub models: Vec<ModelChoice>,
    /// The chats a new-chat destination opens start muted: they notify nobody.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub muted: bool,
    /// The program of a [`ScheduleKind::Script`] schedule. Without one it waits: a program a chat
    /// asked for is here only once the user approved it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub script: Option<String>,
    /// The ready-made template this was enabled from, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub template: Option<String>,
    /// When the schedule finishes by itself (Unix ms). A run that comes due after it does not happen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number", optional)]
    pub end_at: Option<i64>,
    /// How many runs the schedule makes before it finishes. Only runs that started count: a run
    /// that was skipped, blocked or refused does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub max_runs: Option<u32>,
    /// A program Helm runs before each due run and after each run; when it exits with 0 the
    /// schedule finishes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub end_script: Option<String>,
    /// A condition in plain words that the chat receiving a run judges at the end of its turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub end_words: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    pub id: String,
    pub definition: Definition,
    pub state: ScheduleState,
    /// The next run (Unix ms); null when paused with nothing pending, completed or cancelled.
    #[ts(type = "number | null")]
    pub next_run_at: Option<i64>,
    /// Bumps on every write; an update must quote the one it read.
    #[ts(type = "number")]
    pub revision: i64,
    #[ts(type = "number")]
    pub created_at: i64,
    /// The destination's name for the list: the chat's title, or the project's name for a new-chat
    /// destination (empty when it is gone or there is none).
    pub chat_title: String,
    /// Why a finished schedule finished, in plain words ("reached its end time"); null for one
    /// that is still going or that simply ran out of times.
    #[serde(default)]
    pub ended_reason: Option<String>,
    /// How many runs have started since the schedule was made.
    #[serde(default)]
    pub run_count: u32,
}

/// `schedule_reopen` answer: the schedule, and a sentence about an ending that was dropped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct Reopened {
    pub schedule: Schedule,
    pub note: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum RunStatus {
    /// Claimed; the send is being made.
    Dispatching,
    /// The schedule's program is running; what it says decides whether anything is sent.
    Checking,
    /// The program ran and there was nothing to send.
    NothingToDo,
    /// Handed to the chat, which has not finished with it.
    Started,
    /// The chat's turn failed, and Helm is trying it again.
    Retrying,
    /// The chat finished it.
    Done,
    /// It was not sent, the chat did not finish it, or the program of a schedule with no message
    /// did not work: the error says why.
    Failed,
    /// The chat was gone or archived; the schedule paused itself.
    Blocked,
    /// Nobody can tell: Helm closed during the send (never replayed), or the chat was deleted.
    Uncertain,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dispatching => "dispatching",
            Self::Checking => "checking",
            Self::NothingToDo => "nothingToDo",
            Self::Started => "started",
            Self::Retrying => "retrying",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
            Self::Uncertain => "uncertain",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "checking" => Self::Checking,
            "nothingToDo" => Self::NothingToDo,
            "started" => Self::Started,
            "retrying" => Self::Retrying,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "blocked" => Self::Blocked,
            "uncertain" => Self::Uncertain,
            _ => Self::Dispatching,
        }
    }
}

/// One claimed occurrence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub schedule_id: String,
    /// The slot that was due (Unix ms); unique per schedule.
    #[ts(type = "number")]
    pub scheduled_at: i64,
    #[ts(type = "number")]
    pub started_at: i64,
    pub status: RunStatus,
    pub chat_id: String,
    /// What went wrong. A run that was sent has one when its program did not work.
    pub error: Option<String>,
}

/// A ready-made schedule, off until the user enables it for a chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub message: String,
    pub timing: Timing,
}

/// `schedule_list` answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleList {
    pub schedules: Vec<Schedule>,
    pub templates: Vec<Template>,
    /// The host's clock, so the pane counts down against the same time the scheduler uses.
    #[ts(type = "number")]
    pub now: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct RunList {
    pub runs: Vec<Run>,
}

/// A reminder that came due and has not been dismissed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct Reminder {
    pub id: String,
    pub schedule_id: String,
    pub title: String,
    pub message: String,
    /// The chat to open from the note, when the reminder has one.
    pub chat_id: Option<String>,
    /// The chat's title (empty when the chat is gone).
    pub chat_title: String,
    #[ts(type = "number")]
    pub created_at: i64,
}

/// `reminder_list` answer: the pending reminders, newest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ReminderList {
    pub reminders: Vec<Reminder>,
}
