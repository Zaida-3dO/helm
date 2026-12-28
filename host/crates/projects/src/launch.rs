//! The project and worktree lines of a chat's system prompt, and the switch for the startup Stop
//! hook.
//!
//! Every chat is told where it sits: the board it is shown under (with its description) and the
//! folder it runs in. A chat on no board is told its folder project instead. A part that is
//! missing is left out, and a chat Helm cannot find gets no line at all.
//!
//! Every launch is also told where git worktrees go; the git stand-in ([`crate::guard`]) refuses
//! one put elsewhere.
//!
//! The same contributor sets [`STARTUP_GATE_ENV`] on the launch of a chat that was told its
//! project's startup and has not reported it, which makes the worker ask the host before every
//! turn ends ([`crate::startup::owes_startup`]). It also hands [`END_CHECK_ENV`] — the command
//! the chat's job declares as its own check — to the worker, which runs it at the end of every
//! turn and sends the turn back once when it fails.

use crate::{repos, startup};
use helm_core::db::Database;
use helm_workers::contrib::{LaunchContributor, LaunchCtx, LaunchExtras};
use rusqlite::{OptionalExtension, Transaction};
use std::path::Path;
use std::sync::Arc;

/// The launch variable that switches the worker's startup check on.
pub const STARTUP_GATE_ENV: &str = "HELM_STARTUP_GATE";

/// The launch variable that carries the chat's end-of-turn check command.
pub const END_CHECK_ENV: &str = "HELM_END_CHECK";

pub struct ProjectLaunch {
    pub db: Arc<Database>,
}

impl LaunchContributor for ProjectLaunch {
    fn contribute(&self, ctx: &LaunchCtx<'_>) -> LaunchExtras {
        let read = self.db.snapshot(|tx| {
            Ok::<_, rusqlite::Error>((
                project_line(tx, ctx.chat_id, ctx.cwd)?,
                startup::owes_startup(tx, ctx.chat_id)?,
                repos::root(tx)?,
                end_check(tx, ctx.chat_id)?,
            ))
        });
        let (line, owes, root, end_check) = match read {
            Ok(v) => v,
            Err(e) => {
                log::warn!("the project line could not be read: {e}");
                return LaunchExtras::default();
            }
        };
        let mut e = LaunchExtras {
            system_prompt: line.into_iter().chain([worktree_line(&root)]).collect(),
            ..Default::default()
        };
        if owes {
            e.env.push((STARTUP_GATE_ENV.to_owned(), "1".to_owned()));
        }
        if let Some(cmd) = end_check
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty())
        {
            e.env.push((END_CHECK_ENV.to_owned(), cmd));
        }
        e
    }
}

/// The check command the chat's job declares, if any: the worker runs it at the end of every
/// turn and sends the turn back once when it fails.
fn end_check(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT end_check FROM chats WHERE id = ?1",
            [chat_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

/// Where git worktrees go, for a chat's instructions.
pub fn worktree_line(root: &Path) -> String {
    let place = root.join("<repository>").join("<name>");
    format!("Git worktrees go in {}, nowhere else.", place.display())
}

/// What a project is called and what it says about itself.
struct Named {
    name: String,
    description: Option<String>,
}

fn named(tx: &Transaction<'_>, project_id: &str) -> rusqlite::Result<Option<Named>> {
    tx.query_row(
        "SELECT COALESCE(l.title_override, b.title, p.name), l.description
         FROM projects p
         LEFT JOIN project_local l ON l.project_id = p.id
         LEFT JOIN board_projects b ON b.project_id = p.id
         WHERE p.id = ?1",
        [project_id],
        |r| {
            Ok(Named {
                name: r.get(0)?,
                description: r
                    .get::<_, Option<String>>(1)?
                    .filter(|d| !d.trim().is_empty()),
            })
        },
    )
    .optional()
}

/// The longest board or project name put into a chat's instructions (the description is already
/// short).
const MAX_NAME: usize = 80;

/// Text a chat can rename, for a line of instructions: one line, no quote marks to close the
/// frame early, and cut short. It is a label to read, not something to follow.
fn quoted(text: &str, max: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| match c {
            '"' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        let cut: String = flat.chars().take(max).collect();
        format!("{}…", cut.trim_end())
    } else {
        flat
    }
}

/// The line for a chat: its board and that board's description, else its folder project; and the
/// folder it runs in. `None` for a chat Helm does not know.
pub fn project_line(
    tx: &Transaction<'_>,
    chat_id: &str,
    cwd: &str,
) -> rusqlite::Result<Option<String>> {
    let folder: Option<String> = tx
        .query_row(
            "SELECT project_id FROM chats WHERE id = ?1",
            [chat_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(folder) = folder else {
        return Ok(None);
    };
    let folder = named(tx, &folder)?;
    let board = match crate::boards::chat_board(tx, chat_id)? {
        Some(b) => named(tx, &b)?,
        None => None,
    };
    let (kind, project) = match (board, folder) {
        (Some(b), f) => {
            let description = b.description.clone().or(f.and_then(|f| f.description));
            ("the board", Named { description, ..b })
        }
        (None, Some(f)) => ("the project", f),
        (None, None) => return Ok(None),
    };
    let mut line = format!(
        "This chat is on {kind} \"{}\"",
        quoted(&project.name, MAX_NAME)
    );
    if let Some(d) = &project.description {
        line.push_str(&format!(
            " (described as \"{}\")",
            quoted(d, crate::types::MAX_DESCRIPTION_CHARS)
        ));
    }
    if !cwd.trim().is_empty() {
        line.push_str(&format!(" and runs in {}", cwd.trim()));
    }
    line.push('.');
    Ok(Some(line))
}
