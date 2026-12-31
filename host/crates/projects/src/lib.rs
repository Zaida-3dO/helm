//! Helm projects and sidebar.
//!
//! One grouped sidebar: folder projects (made in Helm) and board projects (mirrored read-only from
//! Agent Standup) live in the one core `projects` table, and nest under each other locally.
//! A chat runs in its folder project (`chats.project_id`, untouched here) and is *shown* under its
//! `chat_groups` row when it has one.
//!
//! | Module | Holds |
//! |---|---|
//! | [`types`] | the record shapes and op arguments the UI sees |
//! | [`schema`] | side tables and the archived-project triggers |
//! | [`store`] | project and sidebar reads and writes: names, nesting, order, archive, paging |
//! | [`ops`] | the `api` ops |
//! | [`note`] | the shared project context note and its ops |
//! | [`board`] | the Agent Standup connection, the read-only sync and the mirror; the project gate |
//! | [`boards`] | boards as where chats are shown: the default board, folders filled in on sync, the one-time move of chats onto boards, new board projects |
//! | [`retitle`] | a board project renamed in Helm: the new title is written back to the board, and sent again after the next sync when it could not be |
//! | [`tasks`] | the Tasks view's read-only board reads (`board_read`, `board_cancel`) |
//! | [`folders`] | at start-up: chats moved to their project's folder (once), and folder rows nothing uses cleared |
//! | [`launch`], [`startup`] | the project line in a chat's system prompt, and a project's startup instructions: carried by a chat's first message, reported with `app_startup_done` and held by the Stop hook until then |
//! | [`repos`], [`repo_ops`], [`guard`] | the repository list, its ops and worktree status, and the git stand-in launch contributor |
//! | [`repo_undo`] | the picture of the repository list a chat's edit is filed with, and Undo for it |
//! | [`bindings`] | `ui/src/api/generated/projects/` |

pub mod bindings;
pub mod board;
pub mod boards;
pub mod fields;
pub mod folders;
pub mod guard;
pub mod launch;
pub mod note;
pub mod ops;
pub mod repo_ops;
pub mod repo_undo;
pub mod repos;
pub mod retitle;
pub mod schema;
pub mod settings_keys;
pub mod startup;
pub mod store;
pub mod tasks;
pub mod types;

#[cfg(test)]
mod tests;

pub use board::register_services;
pub use ops::register_ops;

pub fn register_migrations(reg: &mut helm_core::db::MigrationRegistry) {
    schema::register(reg);
}
