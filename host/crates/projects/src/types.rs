//! The record shapes and op arguments the renderer sees.
//! Every type here derives `TS` and is exported to `ui/src/api/generated/projects/`
//! by [`crate::bindings`].
//!
//! Integers that are revisions, positions or Unix-millisecond times carry `#[ts(type = "number")]`
//! so ts-rs never emits `bigint` (they stay below 2^53).

use helm_chats::types::ChatStatus;
use serde::{Deserialize, Deserializer, Serialize};
use ts_rs::TS;

/// The longest project description, in characters.
pub const MAX_DESCRIPTION_CHARS: usize = 200;
/// The longest startup instructions text, in characters.
pub const MAX_STARTUP_CHARS: usize = 4_000;
/// Context files a project lists, and servers it names, at most this many each.
pub const MAX_STARTUP_LIST: usize = 20;
/// A context file's path is at most this long.
pub const MAX_STARTUP_PATH_CHARS: usize = 300;

/// A project's kind: a folder project made in Helm, or a board project mirrored read-only from
/// Agent Standup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ProjectKind {
    Folder,
    Board,
}

impl ProjectKind {
    pub fn parse(s: &str) -> Self {
        if s == "board" {
            Self::Board
        } else {
            Self::Folder
        }
    }
}

/// Where a project's parent came from. Agent Standup projects are always top-level on the
/// board, so in this wave every stored parent is `local`; `board` is kept for a later board that
/// does report parents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ParentSource {
    Board,
    Local,
}

/// What the mirror knows about a board project (from `GET /api/projects`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BoardInfo {
    pub board_project_id: String,
    /// The normalised board URL the project was read from.
    pub url: String,
    /// The board's own title (the node's `name` shows a local rename when there is one).
    pub title: String,
    pub headline: Option<String>,
    pub area: Option<String>,
    pub repo: Option<String>,
    pub priority: Option<String>,
    /// ISO 8601, the newest activity in the project's subtree. Stands in for a
    /// verified-at time: an upsert carrying an older value is ignored.
    pub last_activity: Option<String>,
    /// Missing from the latest complete sync: kept, chats stay put, shown with a note.
    pub stale: bool,
    /// The project has work under it on the board and all of that work is finished, as of the
    /// latest sync. The sidebar hides such a project by default.
    pub completed: bool,
    /// A local override (name or icon) is in force.
    pub edited_locally: bool,
    /// A rename made in Helm has not reached the board yet; it is sent again after the next sync.
    pub title_pending: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ProjectNode {
    pub id: String,
    pub kind: ProjectKind,
    /// The name to show: a folder project's name, or a board project's local rename or board title.
    pub name: String,
    /// A folder project's primary folder. `null` for a board project and for a local group that has
    /// no folder of its own.
    pub path: Option<String>,
    pub parent_id: Option<String>,
    pub parent_source: Option<ParentSource>,
    /// An emoji, a library icon name (`lib:<name>`) or `img` (a picture the user chose, read with
    /// `project_icon_image_get`); `null` = the default glyph.
    pub icon: Option<String>,
    /// One plain line telling agents and people what the project is for, at most
    /// [`MAX_DESCRIPTION_CHARS`] characters; `null` when there is none.
    pub description: Option<String>,
    /// What every new chat on this project does first, at most [`MAX_STARTUP_CHARS`] characters
    /// over several lines; `null` when there is none.
    pub startup_instructions: Option<String>,
    /// Files every new chat on this project is told to read first (absolute paths, listed in its
    /// first message, never pasted); at most [`MAX_STARTUP_LIST`].
    #[serde(default)]
    pub startup_files: Vec<String>,
    /// The Helm-proxied MCP servers (their ids) this project's chats get; empty leaves every
    /// server available, as for a project that names none.
    #[serde(default)]
    pub startup_servers: Vec<String>,
    /// The id of the device this project's new chats start on; `null` leaves that to the person's
    /// own setting. Kept on this install, like the project's other details.
    #[serde(default)]
    pub default_device: Option<String>,
    /// A named colour or `#rrggbb`, lowercase.
    pub colour: Option<String>,
    pub pinned: bool,
    pub collapsed: bool,
    #[ts(type = "number | null")]
    pub position: Option<i64>,
    pub archived: bool,
    /// Hidden from listings and pickers, takes nothing new until reopened. Chats already in it
    /// keep working. Only a listing that asks for closed projects returns one.
    pub closed: bool,
    pub board: Option<BoardInfo>,
    /// For a board project or a folderless group: where its new chats start.
    pub primary_folder_project_id: Option<String>,
    /// Non-archived, non-side chats shown under this group.
    #[ts(type = "number")]
    pub chat_count: i64,
    #[ts(type = "number")]
    pub created_at: i64,
    /// Compare-and-set revision for `project_update`.
    #[ts(type = "number")]
    pub revision: i64,
}

/// The one row-level mark a chat row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum RowAttention {
    Running,
    Unread,
    Lingering,
    Interrupted,
    Pinned,
}

/// Running > unread > lingering > interrupted > pinned. Pure; the UI has the same rule
/// in `ui/src/sidebar/status.ts` and folds in the attention summary's unread marks.
pub fn row_attention(
    status: ChatStatus,
    unread: bool,
    lingering: bool,
    pinned: bool,
) -> Option<RowAttention> {
    if status.is_busy() {
        Some(RowAttention::Running)
    } else if unread {
        Some(RowAttention::Unread)
    } else if lingering {
        Some(RowAttention::Lingering)
    } else if status == ChatStatus::Interrupted {
        Some(RowAttention::Interrupted)
    } else if pinned {
        Some(RowAttention::Pinned)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SidebarRow {
    pub chat_id: String,
    pub title: String,
    /// The group the chat is shown under: its `chat_groups` row, else its folder project.
    pub group_project_id: String,
    /// Where the chat runs (`chats.project_id`, untouched by grouping).
    pub folder_project_id: String,
    pub folder_path: String,
    /// Stored nesting depth, 0–4. The sidebar recomputes the drawn depth from the rows it holds.
    pub depth: u8,
    pub parent_chat_id: Option<String>,
    pub has_children: bool,
    /// The chat's own open-item state says its row is expanded (its children are shown).
    /// Read from the chat record, so the row is expanded on every PC that views the chat;
    /// the chevron writes it through `chat_set_sidebar_state`. Left out when folded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub expanded: Option<bool>,
    pub status: ChatStatus,
    pub attention: Option<RowAttention>,
    pub pinned: bool,
    /// A manual unread mark or an unread completion (the chat's `unread`).
    pub unread: bool,
    /// Muted: drawn as a quiet bell-off mark.
    pub muted: bool,
    /// Running with no worker output for a while.
    pub stalled: bool,
    /// The chat runs on a local model server (a `local/…` model id).
    pub local: bool,
    /// The local server answers one request at a time and this chat's turn is open and silent
    /// behind other work: how many of Helm's own chats would be answered first, or 0 when the
    /// server is busy but the count is not known; `null` when the chat is not waiting. Only ever
    /// set for a local chat.
    #[ts(type = "number | null")]
    pub local_ahead: Option<i64>,
    /// What a busy chat is doing right now, as the maintenance tick last saw it; `null` while
    /// no turn is open. The row's state chip reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub state: Option<helm_chats::types::ChatState>,
    /// The chat holds an unsent draft: drawn as a small pencil before the age.
    pub has_draft: bool,
    /// The chat's tags; left out when it has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(optional, as = "Option<Vec<String>>")]
    pub tags: Vec<String>,
    /// The profile the chat belongs to; left out when the chat has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub profile_id: Option<String>,
    /// Profile ids, besides its own, that the chat is shown to; left out with `profile_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub shared_with: Option<Vec<String>>,
    #[ts(type = "number")]
    pub last_activity_at: i64,
    pub archived: bool,
    #[ts(type = "number | null")]
    pub position: Option<i64>,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
    #[ts(type = "number")]
    pub revision: i64,
    /// The hover preview. Filled by `sidebar_rows`, which the sidebar calls for one
    /// row on hover; pages leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub preview: Option<RowPreview>,
    /// The hover card's two-sentence summary (the chats crate makes it on demand, from a chat
    /// row hovered a second; see their hover-summary notes). The row carries it so a chat
    /// watched from another PC shows the one made where it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub summary: Option<String>,
    /// When that summary was made, Unix ms; left out with it. The card calls it stale once
    /// `lastActivityAt` passes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub summary_at: Option<i64>,
}

/// What a chat's hover preview shows besides its title and state: the opening of the last reply
/// and, while the chat works, what it is doing now.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct RowPreview {
    /// The last reply's text with whitespace folded, cut to about 280 characters.
    pub excerpt: Option<String>,
    /// While starting, running or stopping: "Running <tool>", "Thinking…", "Writing a reply" or
    /// "Working". `None` when the chat is not busy.
    pub step: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum SidebarView {
    Projects,
    Activity,
    Archived,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SidebarPage {
    pub rows: Vec<SidebarRow>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BoardSyncState {
    pub configured: bool,
    pub syncing: bool,
    #[ts(type = "number | null")]
    pub last_sync_at: Option<i64>,
    pub error: Option<String>,
    #[ts(type = "number")]
    pub project_count: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BoardConnection {
    pub url: String,
    /// The token itself never leaves the host; the UI only learns whether one is set.
    pub has_token: bool,
}

// ---- op arguments -------------------------------------------------------------------------

/// Distinguishes "absent" (`None`) from an explicit `null` (`Some(None)`).
fn double_option<'de, T, D>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectListArgs {
    #[serde(default)]
    #[ts(optional)]
    pub include_archived: Option<bool>,
    /// Closed projects are left out unless this is true.
    #[serde(default)]
    #[ts(optional)]
    pub include_closed: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectCreateArgs {
    pub name: String,
    #[serde(default)]
    #[ts(optional)]
    pub path: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub parent_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectUpdateArgs {
    pub project_id: String,
    #[ts(type = "number")]
    pub revision: i64,
    #[serde(default)]
    #[ts(optional)]
    pub name: Option<String>,
    /// `null` clears.
    #[serde(default, deserialize_with = "double_option")]
    #[ts(optional, type = "string | null")]
    pub icon: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    #[ts(optional, type = "string | null")]
    pub colour: Option<Option<String>>,
    /// One line, at most [`MAX_DESCRIPTION_CHARS`] characters; `null` or blank clears.
    #[serde(default, deserialize_with = "double_option")]
    #[ts(optional, type = "string | null")]
    pub description: Option<Option<String>>,
    /// Several lines, at most [`MAX_STARTUP_CHARS`] characters; `null` or blank clears.
    #[serde(default, deserialize_with = "double_option")]
    #[ts(optional, type = "string | null")]
    pub startup_instructions: Option<Option<String>>,
    /// The device new chats in the project start on, by its id; `null` or blank clears.
    #[serde(default, deserialize_with = "double_option")]
    #[ts(optional, type = "string | null")]
    pub default_device: Option<Option<String>>,
    /// Replaces the context files; an empty list clears them.
    #[serde(default)]
    #[ts(optional)]
    pub startup_files: Option<Vec<String>>,
    /// Replaces the MCP servers the project's chats get; an empty list clears them.
    #[serde(default)]
    #[ts(optional)]
    pub startup_servers: Option<Vec<String>>,
    #[serde(default)]
    #[ts(optional)]
    pub pinned: Option<bool>,
    /// The profile `pinned` and the reorder are for, when another PC's person pins here; the
    /// profile the sidebar shows when left out.
    #[serde(default)]
    #[ts(optional)]
    pub pin_profile_id: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub collapsed: Option<bool>,
    /// Reorder within the sibling pin group: place before this project (`null` = last). Rewrites the
    /// group's positions 0..n atomically; a no-op move writes nothing.
    #[serde(default, deserialize_with = "double_option")]
    #[ts(optional, type = "string | null")]
    pub before_project_id: Option<Option<String>>,
    /// Nest under another project (`null` = top level). Depth index ≤ 2, no cycles.
    #[serde(default, deserialize_with = "double_option")]
    #[ts(optional, type = "string | null")]
    pub parent_id: Option<Option<String>>,
    /// A folder project's primary folder. Every chat in it must be idle.
    #[serde(default, deserialize_with = "double_option")]
    #[ts(optional, type = "string | null")]
    pub path: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    #[ts(optional, type = "string | null")]
    pub primary_folder_project_id: Option<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectIdArgs {
    pub project_id: String,
}

/// `project_icon_image_set`: the picture the user chose, already cut square and drawn at 64 by 64.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectIconImageSetArgs {
    pub project_id: String,
    /// The PNG's bytes in base64, at most 64 KB once decoded.
    pub png_base64: String,
}

/// `project_icon_image_get`: the stored picture, or `null` when the project has none.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ProjectIconImage {
    pub png_base64: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SidebarPageArgs {
    pub view: SidebarView,
    #[serde(default)]
    #[ts(optional)]
    pub group_id: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SidebarRowsArgs {
    pub chat_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatOrganizeArgs {
    pub chat_id: String,
    #[serde(default)]
    #[ts(optional)]
    pub pinned: Option<bool>,
    /// Reorder within the chat's group and pin state: before this chat.
    #[serde(default)]
    #[ts(optional)]
    pub before_chat_id: Option<String>,
    /// Reorder to the end of the chat's group and pin state.
    #[serde(default)]
    #[ts(optional)]
    pub to_end: Option<bool>,
    /// Show the chat under this group (writes `chat_groups`; where it runs is unchanged).
    #[serde(default)]
    #[ts(optional)]
    pub group_project_id: Option<String>,
    /// Nest under another chat (`null` = top level).
    #[serde(default, deserialize_with = "double_option")]
    #[ts(optional, type = "string | null")]
    pub parent_chat_id: Option<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoardConnectionSaveArgs {
    pub url: String,
    /// Write-only. Absent keeps the stored token; an empty string clears it.
    #[serde(default)]
    #[ts(optional)]
    pub token: Option<String>,
}
