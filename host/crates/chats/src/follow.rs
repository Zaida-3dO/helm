//! A chat's folder comes from its project: a chat shown on a project (a board) runs in the folder
//! chosen for that project on this PC. [`Follow::align`] brings one chat there, taking Claude
//! Code's session along so the chat resumes with its context.
//!
//! A chat stays where it is in a git worktree of the project's folder and in one of Helm's own
//! channel folders (what such a chat may do hangs on the folder), as does a chat on no project,
//! or on one whose folder is not chosen or not there.
//!
//! Every change is written to `chat_folder_changes` with the old folder and the old session
//! binding, and the old session files stay where they are, so it can be put back.

use crate::moving::Ties;
use crate::session_log::{self, ClaudeBinding};
use crate::store::{same_path, Boards};
use helm_core::db::Database;
use helm_ipc::{OpCtx, Services};
use rusqlite::{params, OptionalExtension, Transaction};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_folder_changes (
             chat_id         TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
             old_project_id  TEXT NOT NULL,
             old_path        TEXT NOT NULL,
             new_project_id  TEXT NOT NULL,
             new_path        TEXT NOT NULL,
             old_binding     TEXT,
             changed_at      INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS chat_folder_changes_chat ON chat_folder_changes(chat_id);
         CREATE TABLE IF NOT EXISTS chat_channels (
             chat_id     TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE,
             channel     TEXT NOT NULL,
             profile_id  TEXT
         );
         CREATE TABLE IF NOT EXISTS chat_folder_changeover (done_at INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS folder_rows_removed (
             id          TEXT NOT NULL,
             name        TEXT NOT NULL,
             path        TEXT NOT NULL,
             created_at  INTEGER NOT NULL,
             removed_at  INTEGER NOT NULL
         );",
    )
}

/// A path with either kind of slash and without the verbatim prefix or a trailing slash.
fn plain(p: &str) -> String {
    let p = p.replace('\\', "/");
    let p = match p.strip_prefix("//?/UNC/") {
        Some(rest) => format!("//{rest}"),
        None => p.strip_prefix("//?/").map(str::to_owned).unwrap_or(p),
    };
    p.trim_end_matches('/').to_owned()
}

/// The folder names under `dir` that lead to `path` (none: it is `dir`); `None` when it is
/// somewhere else.
pub fn below(dir: &Path, path: &str) -> Option<Vec<String>> {
    let (base, path) = (plain(&dir.to_string_lossy()), plain(path));
    if !path.get(..base.len())?.eq_ignore_ascii_case(&base) {
        return None;
    }
    let rest = &path[base.len()..];
    (rest.is_empty() || rest.starts_with('/')).then(|| {
        rest.split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

/// The main checkout of the linked git worktree `dir` is in; `None` when it is in no worktree.
fn worktree_main(dir: &Path) -> Option<PathBuf> {
    let (at, git) = dir
        .ancestors()
        .map(|a| (a, a.join(".git")))
        .find(|(_, git)| git.exists())?;
    let text = std::fs::read_to_string(git).ok()?;
    let gitdir = at.join(text.strip_prefix("gitdir:")?.trim());
    let trees = gitdir.parent()?;
    let common = trees.parent()?;
    (trees.file_name()? == "worktrees" && common.file_name()? == ".git")
        .then(|| common.parent().map(Path::to_path_buf))?
}

/// Whether `cwd` is in a git worktree, of the repository `folder` is in.
pub fn is_worktree_of(folder: &str, cwd: &str) -> bool {
    let (folder, cwd) = (Path::new(folder), Path::new(cwd));
    let Some(main) = cwd.is_dir().then(|| worktree_main(cwd)).flatten() else {
        return false;
    };
    let of = worktree_main(folder).or_else(|| {
        folder
            .ancestors()
            .find(|a| a.join(".git").is_dir())
            .map(Path::to_path_buf)
    });
    of.is_some_and(|f| {
        same_path(
            &plain(&f.to_string_lossy()),
            &plain(&main.to_string_lossy()),
        )
    })
}

/// Whether a folder row is a git worktree (never a project's own folder by itself).
pub fn is_worktree(dir: &Path) -> bool {
    dir.join(".git").is_file() && worktree_main(dir).is_some()
}

/// Remember that a chat made for, or running in, a person's Telegram folder is a Telegram chat,
/// for when it no longer runs there.
pub fn record_channel(
    tx: &Transaction<'_>,
    profile_dir: &Path,
    chat_id: &str,
    old_cwd: &str,
) -> rusqlite::Result<()> {
    if let Some(person) = below(&profile_dir.join("telegram"), old_cwd) {
        tx.execute(
            "INSERT OR IGNORE INTO chat_channels(chat_id, channel, profile_id)
             VALUES (?1, 'telegram', ?2)",
            params![chat_id, person.first()],
        )?;
    }
    Ok(())
}

/// A roll-over successor and a fork answer on the same channel.
pub fn inherit(tx: &Transaction<'_>, from: &str, to: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO chat_channels(chat_id, channel, profile_id)
         SELECT ?2, channel, profile_id FROM chat_channels WHERE chat_id = ?1",
        [from, to],
    )?;
    Ok(())
}

/// What [`Follow::align`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    pub from: String,
    pub to: String,
    /// Claude Code's session went along, or there was none to take.
    pub resumed: bool,
}

/// Why a chat stays where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stays {
    Gone,
    OtherPc,
    NoProject,
    NoFolder,
    FolderMissing,
    AlreadyThere,
    Worktree,
    OwnFolder,
}

struct Target {
    old_project: String,
    old_cwd: String,
    project: String,
    cwd: String,
}

/// What following a project's folder needs to know.
#[derive(Clone, Default)]
pub struct Follow {
    pub boards: Boards,
    pub ties: Option<Arc<Ties>>,
    /// Claude Code's `projects` folder.
    pub claude: Option<PathBuf>,
    /// The profile folder (sessions live under it).
    pub root: PathBuf,
    /// One change at a time: a launch and the start-up change-over may reach the same chat.
    pub lock: Arc<std::sync::Mutex<()>>,
}

impl Follow {
    pub fn of(services: &Services) -> Self {
        Self {
            boards: Boards::of(services),
            ties: services.get::<Ties>(),
            claude: crate::moving::claude_projects(),
            root: services
                .get::<helm_core::profile::Profile>()
                .map(|p| p.dir.clone())
                .unwrap_or_default(),
            lock: Default::default(),
        }
    }

    /// Whether a chat working in `cwd` stays there although its project's folder is `folder`.
    pub fn keeps(&self, folder: &str, cwd: &str) -> Option<Stays> {
        if same_path(folder, cwd) {
            Some(Stays::AlreadyThere)
        } else if is_worktree_of(folder, cwd) {
            Some(Stays::Worktree)
        } else if self.ties.as_ref().is_some_and(|t| t.0.own_folder(cwd)) {
            Some(Stays::OwnFolder)
        } else {
            None
        }
    }

    /// The project a chat is on: its own, or for a side chat its source's.
    pub fn board_of(
        &self,
        tx: &Transaction<'_>,
        chat_id: &str,
    ) -> rusqlite::Result<Option<String>> {
        let source: Option<String> = tx
            .query_row(
                "SELECT side_source_id FROM chats WHERE id = ?1",
                [chat_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        self.boards
            .chat_board(tx, source.as_deref().unwrap_or(chat_id))
    }

    fn target(
        &self,
        tx: &Transaction<'_>,
        chat_id: &str,
    ) -> rusqlite::Result<Result<Target, Stays>> {
        let row: Option<(String, String, bool)> = tx
            .query_row(
                "SELECT c.project_id, COALESCE(p.path, ''), c.host_device_id != ''
                        AND EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'device_self')
                 FROM chats c JOIN projects p ON p.id = c.project_id WHERE c.id = ?1",
                [chat_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((old_project, old_cwd, hosted)) = row else {
            return Ok(Err(Stays::Gone));
        };
        if hosted {
            let elsewhere: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM device_self) AND NOT EXISTS(
                     SELECT 1 FROM device_self s JOIN chats c ON c.host_device_id = s.uid
                     WHERE c.id = ?1)",
                [chat_id],
                |r| r.get(0),
            )?;
            if elsewhere {
                return Ok(Err(Stays::OtherPc));
            }
        }
        let board = match self.board_of(tx, chat_id)? {
            Some(b) => self.boards.board(tx, &b)?,
            None => None,
        };
        let Some(board) = board else {
            return Ok(Err(Stays::NoProject));
        };
        let Some((cwd, project)) = board.folder_path.zip(board.folder_project_id) else {
            return Ok(Err(Stays::NoFolder));
        };
        if !Path::new(&cwd).is_dir() {
            return Ok(Err(Stays::FolderMissing));
        }
        if let Some(why) = self.keeps(&cwd, &old_cwd) {
            return Ok(Err(why));
        }
        if self
            .ties
            .as_ref()
            .is_some_and(|t| t.0.keeps_folder(chat_id).is_some())
        {
            return Ok(Err(Stays::OwnFolder));
        }
        Ok(Ok(Target {
            old_project,
            old_cwd,
            project,
            cwd,
        }))
    }

    /// Bring the chat to its project's folder. Never for a chat with a live worker.
    ///
    /// The session is copied first, then the binding written, then the chat's row: a stop halfway
    /// is put right by the next call.
    pub fn align(&self, db: &Database, chat_id: &str) -> rusqlite::Result<Result<Moved, Stays>> {
        let _one = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let to = match db.snapshot(|tx| self.target(tx, chat_id))? {
            Ok(t) => t,
            Err(why) => return Ok(Err(why)),
        };
        let sessions = self.root.join("sessions");
        let binding = ClaudeBinding::load(&sessions, chat_id);
        let old_binding = binding.as_ref().and_then(|b| serde_json::to_string(b).ok());
        let mut resumed = true;
        if let Some(b) = binding {
            let native = b.native_session_id.clone().or_else(|| b.fork_of.clone());
            // A binding already in the new folder is a change that stopped before the row.
            let fits = same_path(&b.cwd, &to.old_cwd) || same_path(&b.cwd, &to.cwd);
            resumed = native.is_none()
                || (fits && self.take_session(native.as_deref(), &to.old_cwd, &to.cwd));
            if resumed {
                let moved = ClaudeBinding {
                    cwd: to.cwd.clone(),
                    ..b
                };
                if let Err(e) = moved.save(&sessions, chat_id) {
                    log::warn!("chat {chat_id}: its folder stays for now: {e}");
                    return Ok(Err(Stays::Gone));
                }
            } else {
                let _ = std::fs::remove_file(session_log::binding_path(&sessions, chat_id));
            }
        }
        let mut note = format!(
            "This chat now works in {} (it was {}). Files it named in the old folder are still \
             there: use their full paths.",
            to.cwd, to.old_cwd
        );
        if !resumed {
            let log = session_log::log_path(&sessions, chat_id);
            let history = session_log::read(&log)
                .ok()
                .and_then(|l| crate::fork::carry_text(&l.entries));
            if let Some(h) = history {
                note = format!("{note}\n\n{h}");
            }
        }
        db.write(|tx| {
            let now = helm_core::now_ms();
            tx.execute(
                "UPDATE chats SET project_id = ?2 WHERE id = ?1",
                [chat_id, &to.project],
            )?;
            tx.execute(
                "INSERT INTO chat_folder_changes(chat_id, old_project_id, old_path,
                     new_project_id, new_path, old_binding, changed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    chat_id,
                    to.old_project,
                    to.old_cwd,
                    to.project,
                    to.cwd,
                    old_binding,
                    now
                ],
            )?;
            tx.execute(
                "INSERT INTO fork_carry(chat_id, text) VALUES (?1, ?2)
                 ON CONFLICT(chat_id) DO UPDATE SET text = text || char(10, 10) || excluded.text",
                [chat_id, &note],
            )?;
            record_channel(tx, &self.root, chat_id, &to.old_cwd)
        })?;
        Ok(Ok(Moved {
            from: to.old_cwd,
            to: to.cwd,
            resumed,
        }))
    }

    /// Copy Claude Code's session into the new folder's place. False when it could not be.
    fn take_session(&self, native: Option<&str>, from: &str, to: &str) -> bool {
        let (Some(claude), Some(native)) = (self.claude.as_deref(), native) else {
            return false;
        };
        let folder = crate::moving::claude_folder;
        let (Some(from), Some(to)) = (folder(from), folder(to)) else {
            return false;
        };
        let file = format!("{native}.jsonl");
        // Two paths may share a folder name; a file is never copied onto itself.
        if from.eq_ignore_ascii_case(&to) {
            return claude.join(to).join(file).is_file();
        }
        let (from, to) = (claude.join(from), claude.join(to));
        let done = crate::moving::place_file(&from.join(&file), &to.join(&file))
            .and_then(|()| copy_dir(&from.join(native), &to.join(native)));
        if let Err(e) = &done {
            log::warn!("Claude Code's session was not taken along: {e}");
        }
        done.is_ok()
    }

    /// [`Self::align`] for every chat of this PC: the change-over.
    pub fn align_all(
        &self,
        db: &Database,
    ) -> rusqlite::Result<Vec<(String, Result<Moved, Stays>)>> {
        let ids: Vec<String> = db.snapshot(|tx| {
            tx.prepare("SELECT id FROM chats ORDER BY created_at, id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()
        })?;
        ids.into_iter()
            .map(|id| Ok((id.clone(), self.align(db, &id)?)))
            .collect()
    }
}

/// A session's own folder (subagents, tool results), when it has one.
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    if !from.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else {
            crate::moving::place_file(&entry.path(), &dest)?;
        }
    }
    Ok(())
}

/// Align chats a person or a tool just changed: one without a worker now, one with an idle worker
/// after retiring it (at its next launch), a busy one at its next launch too.
pub fn align_idle(ctx: &OpCtx, chats: &[String]) {
    let Some(db) = ctx.services.get::<Database>() else {
        return;
    };
    let rt = ctx.services.get::<crate::runtime::ChatRuntime>();
    // The one launches use, so the two never move the same chat at once.
    let follow = rt
        .as_ref()
        .and_then(|rt| rt.sh.follow.get().cloned())
        .unwrap_or_else(|| Follow::of(&ctx.services));
    for id in chats {
        if let Some(rt) = &rt {
            if rt.has_worker(id) {
                let moves = db.snapshot(|tx| follow.target(tx, id));
                if matches!(moves, Ok(Ok(_))) && !rt.busy_chats().contains(id) {
                    rt.retire(id);
                }
                continue;
            }
        }
        match follow.align(&db, id) {
            Ok(Ok(_)) => {
                if let Err(e) = crate::manage::changed(ctx, id) {
                    log::warn!("chat {id}: moved folder, but not announced: {}", e.message);
                }
            }
            Ok(Err(_)) => {}
            Err(e) => log::warn!("chat {id}: its folder stays for now: {e}"),
        }
    }
}
