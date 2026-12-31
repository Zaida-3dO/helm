//! A project's folder, looked after: its chats follow it, and folder rows nothing uses any more
//! are cleared.
//!
//! The first start on this build moves every chat of this PC into its project's folder
//! ([`helm_chats::follow`]), after saving the database once as
//! `backups/before-folder-changeover.db`.

use helm_chats::follow::{Follow, Moved, Stays};
use helm_core::db::{Database, DbError};
use helm_ipc::{OpCtx, Services};
use rusqlite::{params, OptionalExtension, Transaction};
use std::path::Path;

/// The folder rows that are some project's folder.
const PROJECT_FOLDERS: &str = "SELECT l.primary_folder_project_id FROM project_local l
    JOIN projects p ON p.id = l.project_id
    WHERE p.kind = 'board' AND l.primary_folder_project_id IS NOT NULL";

/// At start-up, before any worker runs: the database is saved when the change-over is still owed
/// and every launch from here on follows its project. The change-over itself and the clearing of
/// folder rows take a while on a long history, so they run beside the window.
pub fn start(services: &Services) {
    let (Some(db), Some(rt)) = (
        services.get::<Database>(),
        services.get::<helm_chats::ChatRuntime>(),
    ) else {
        return;
    };
    let follow = Follow::of(services);
    if let Err(e) = prepare(&db, &follow) {
        log::error!("chats were not moved to their projects' folders: {e}");
        return;
    }
    rt.set_follow(follow.clone());
    std::thread::spawn(move || {
        match change_over(&db, &follow) {
            Ok(Some(list)) => {
                let moved: Vec<&str> = list
                    .iter()
                    .filter(|(_, r)| r.is_ok())
                    .map(|(id, _)| id.as_str())
                    .collect();
                log::info!(
                    "chats now follow their project's folder: {} moved",
                    moved.len()
                );
                // The window read its chats before they moved.
                rt.announce_open(&moved);
            }
            Ok(None) => {}
            Err(e) => log::error!("chats were not moved to their projects' folders: {e}"),
        }
        match clear_folder_rows(&db, &follow.root) {
            Ok(n) if n > 0 => log::info!("{n} unused folder entries removed"),
            Ok(_) => {}
            Err(e) => log::warn!("unused folder entries were not cleared: {e}"),
        }
    });
}

/// Before the change-over writes anything: save the database once, and bring back the folder rows
/// that are a project's folder. Whether the change-over is still owed.
fn prepare(db: &Database, follow: &Follow) -> Result<bool, DbError> {
    let done: bool = db.snapshot(|tx| {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_folder_changeover)",
            [],
            |r| r.get(0),
        )
    })?;
    if done {
        return Ok(false);
    }
    let backups = follow.root.join("backups");
    let copy = backups.join("before-folder-changeover.db");
    // One left by a try that stopped halfway is the older, and so the better, of the two. It
    // takes its name only once it is whole, so half a copy never passes for one.
    if !copy.exists() {
        helm_core::privfs::create_private_dir_all(&backups)?;
        let part = copy.with_extension("part");
        if part.exists() {
            std::fs::remove_file(&part)?;
        }
        db.copy_to(&part)?;
        std::fs::rename(&part, &copy)?;
    }
    db.write(|tx| {
        tx.execute(
            &format!(
                "UPDATE project_local SET archived = 0, closed = 0
                 WHERE project_id IN ({PROJECT_FOLDERS})"
            ),
            [],
        )
    })?;
    Ok(true)
}

/// Move every chat to its project's folder, once. `None` when it has been done.
#[allow(clippy::type_complexity)]
pub fn change_over(
    db: &Database,
    follow: &Follow,
) -> Result<Option<Vec<(String, Result<Moved, Stays>)>>, DbError> {
    if !prepare(db, follow)? {
        return Ok(None);
    }
    let list = follow.align_all(db)?;
    db.write(|tx| {
        copy_notes(tx)?;
        tx.execute(
            "INSERT INTO chat_folder_changeover(done_at) VALUES (?1)",
            [helm_core::now_ms()],
        )
    })?;
    Ok(Some(list))
}

/// Each project without a note takes the newest one kept for its folder.
fn copy_notes(tx: &Transaction<'_>) -> rusqlite::Result<usize> {
    tx.execute(
        "INSERT OR IGNORE INTO project_notes(project_id, text, revision, updated_at)
         SELECT l.project_id, n.text, 1, n.updated_at
         FROM project_local l
         JOIN projects p ON p.id = l.project_id AND p.kind = 'board'
         JOIN projects f ON f.id = l.primary_folder_project_id
         JOIN projects o ON o.kind = 'folder' AND lower(o.path) = lower(f.path)
         JOIN project_notes n ON n.project_id = o.id AND trim(n.text) != ''
         ORDER BY n.updated_at DESC",
        [],
    )
}

/// The idle chats of a project whose folder was just chosen follow it.
pub(crate) fn follow_board(ctx: &OpCtx, db: &Database, board: &str) {
    let ids: Vec<String> = db
        .snapshot(|tx| {
            tx.prepare(
                "SELECT c.id FROM chats c
                 JOIN chat_groups g ON g.chat_id = COALESCE(c.side_source_id, c.id)
                 WHERE g.project_id = ?1",
            )?
            .query_map([board], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()
        })
        .unwrap_or_default();
    helm_chats::follow::align_idle(ctx, &ids);
}

/// Delete the folder rows whose folder is gone, or is a git worktree, and that nothing refers to.
/// What was deleted is kept in `folder_rows_removed`.
pub fn clear_folder_rows(db: &Database, profile_dir: &Path) -> rusqlite::Result<usize> {
    let rows: Vec<(String, String)> = db.snapshot(|tx| {
        tx.prepare("SELECT id, path FROM projects WHERE kind = 'folder' AND path != ''")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()
    })?;
    // Looked at outside any transaction: a slow disk holds nothing up.
    let spare: Vec<String> = rows
        .into_iter()
        .filter(|(_, path)| {
            let p = Path::new(path);
            // A drive that is not there says nothing about its folders.
            let gone = matches!(p.try_exists(), Ok(false))
                && p.is_absolute()
                && p.ancestors().last().is_some_and(Path::exists);
            gone || helm_chats::follow::is_worktree(p)
        })
        .map(|(id, _)| id)
        .collect();
    if spare.is_empty() {
        return Ok(0);
    }
    let sources =
        std::fs::read_to_string(profile_dir.join(helm_skills::sources::FILE)).unwrap_or_default();
    db.write(|tx| {
        let columns = referring_columns(tx)?;
        let mut removed = 0;
        for id in &spare {
            if sources.contains(id.as_str()) || referred(tx, &columns, id)? {
                continue;
            }
            tx.execute(
                "INSERT INTO folder_rows_removed(id, name, path, created_at, removed_at)
                 SELECT id, name, path, created_at, ?2 FROM projects WHERE id = ?1",
                params![id, helm_core::now_ms()],
            )?;
            removed += tx.execute("DELETE FROM projects WHERE id = ?1", [id])?;
        }
        Ok(removed)
    })
}

/// Every `(table, column, is_json)` that may name a project, but for a row's own bookkeeping.
fn referring_columns(tx: &Transaction<'_>) -> rusqlite::Result<Vec<(String, String, bool)>> {
    tx.prepare(
        "SELECT m.name, c.name,
                c.name IN ('definition', 'buttons', 'value')
         FROM sqlite_master m JOIN pragma_table_info(m.name) c
         WHERE m.type = 'table'
           AND m.name NOT IN ('projects', 'chat_folder_changes', 'folder_rows_removed',
                              'project_top_level')
           AND NOT (c.name = 'project_id'
                    AND m.name IN ('project_local', 'project_pins', 'project_parents'))
           AND (c.name LIKE '%project%' OR c.name LIKE '%folder%'
                OR (m.name = 'project_parents' AND c.name = 'parent_id')
                OR (m.name = 'schedules' AND c.name = 'definition')
                OR (m.name = 'action_sets' AND c.name = 'buttons')
                OR (m.name = 'preferences' AND c.name = 'value'))",
    )?
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
    .collect()
}

fn referred(
    tx: &Transaction<'_>,
    columns: &[(String, String, bool)],
    id: &str,
) -> rusqlite::Result<bool> {
    for (table, column, json) in columns {
        let test = if *json {
            format!("instr(\"{column}\", ?1) > 0")
        } else {
            format!("\"{column}\" = ?1")
        };
        let sql = format!("SELECT EXISTS(SELECT 1 FROM \"{table}\" WHERE {test})");
        if tx.query_row(&sql, [id], |r| r.get(0))? {
            return Ok(true);
        }
    }
    // Its own rows count only when they hold something a person set.
    let own: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM projects p
             LEFT JOIN project_local l ON l.project_id = p.id
             WHERE p.id = ?1 AND (
                 COALESCE(l.startup_instructions, l.startup_files, l.startup_servers) IS NOT NULL
                 OR EXISTS(SELECT 1 FROM project_pins x WHERE x.project_id = p.id))",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(own.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::tests::temp_db;
    use helm_chats::seams::ProjectGates;
    use helm_chats::session_log::ClaudeBinding;
    use helm_chats::store::Boards;
    use std::sync::Arc;

    struct Ties(String);
    impl helm_chats::moving::PcTies for Ties {
        fn stays(&self, _: &[String]) -> Option<String> {
            None
        }
        fn keeps_folder(&self, _: &str) -> Option<String> {
            None
        }
        fn own_folder(&self, cwd: &str) -> bool {
            cwd == self.0
        }
    }

    fn text(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn chats_move_to_their_projects_folder_once_with_their_session() {
        let (_d, db) = temp_db();
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("profile");
        let claude = base.path().join("claude");
        let [work, old, voice, tree] =
            ["work", "old", "voice", "tree"].map(|n| base.path().join(n));
        let telegram = root.join("telegram").join("p1");
        // A linked worktree of the project's folder, as git writes one.
        let admin = work.join(".git/worktrees/tree");
        for d in [
            &admin,
            &old,
            &voice,
            &tree,
            &telegram,
            &root.join("sessions"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(tree.join(".git"), format!("gitdir: {}", text(&admin))).unwrap();

        let chats = db
            .write(|tx| {
                let folder = helm_chats::store::upsert_folder_project(tx, &text(&work), 1)?;
                tx.execute_batch(&format!(
                    "INSERT INTO projects(id, kind, name, created_at) VALUES ('b', 'board', 'B', 1);
                     INSERT INTO project_local(project_id, primary_folder_project_id)
                         VALUES ('b', '{folder}');"
                ))?;
                let chats = [&old, &tree, &voice, &telegram, &old].map(|cwd| {
                    helm_chats::store::create_chat(tx, &text(cwd), None, None, 1).unwrap()
                });
                // All but the last are on the project.
                for c in &chats[..4] {
                    tx.execute("INSERT INTO chat_groups VALUES (?1, 'b')", [c])?;
                }
                let old_row = helm_chats::store::folder_project(tx, &text(&old))?.unwrap();
                tx.execute(
                    "INSERT INTO project_notes VALUES (?1, 'for old', 3, 1), (?2, 'for work', 2, 1)",
                    [&old_row, &folder],
                )?;
                Ok::<_, rusqlite::Error>(chats)
            })
            .unwrap();
        let binding = |cwd: &Path, native: &str| ClaudeBinding {
            native_session_id: Some(native.into()),
            cwd: text(cwd),
            last_leaf_id: None,
            harness_switch_id: None,
            updated_at: 1,
            fork_of: None,
        };
        let sessions = root.join("sessions");
        binding(&old, "s1").save(&sessions, &chats[0]).unwrap();
        // Its session file is nowhere to be found.
        binding(&telegram, "gone")
            .save(&sessions, &chats[3])
            .unwrap();
        let claude_dir = |cwd: &Path| {
            claude.join(
                text(cwd)
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .collect::<String>(),
            )
        };
        std::fs::create_dir_all(claude_dir(&old).join("s1/subagents")).unwrap();
        std::fs::write(claude_dir(&old).join("s1.jsonl"), "one").unwrap();
        std::fs::write(claude_dir(&old).join("s1/subagents/a.jsonl"), "two").unwrap();

        let follow = Follow {
            boards: Boards::from_gates(Some(Arc::new(ProjectGates(Arc::new(crate::board::Gate))))),
            ties: Some(Arc::new(helm_chats::moving::Ties(Arc::new(Ties(text(
                &voice,
            )))))),
            claude: Some(claude.clone()),
            root: root.clone(),
            lock: Default::default(),
        };
        let list = change_over(&db, &follow).unwrap().unwrap();
        let got = |chat: &str| list.iter().find(|(c, _)| c == chat).unwrap().1.clone();
        let moved = |from: &Path, resumed| {
            Ok(Moved {
                from: text(from),
                to: text(&work),
                resumed,
            })
        };
        for (chat, want) in [
            (&chats[0], moved(&old, true)),
            (&chats[1], Err(Stays::Worktree)),
            (&chats[2], Err(Stays::OwnFolder)),
            (&chats[3], moved(&telegram, false)),
            (&chats[4], Err(Stays::NoProject)),
        ] {
            assert_eq!(got(chat), want);
        }
        // Copied, not moved, and resumed from the new folder.
        for dir in [claude_dir(&old), claude_dir(&work)] {
            assert!(dir.join("s1.jsonl").is_file());
            assert!(dir.join("s1/subagents/a.jsonl").is_file());
        }
        assert_eq!(
            ClaudeBinding::load(&sessions, &chats[0]).unwrap().cwd,
            text(&work)
        );
        assert!(ClaudeBinding::load(&sessions, &chats[3]).is_none());
        let (changes, carry, channel, note): (i64, String, String, String) = db
            .snapshot(|tx| {
                tx.query_row(
                    "SELECT (SELECT count(*) FROM chat_folder_changes WHERE old_binding IS NOT NULL),
                            (SELECT text FROM fork_carry WHERE chat_id = ?1),
                            (SELECT profile_id FROM chat_channels WHERE chat_id = ?2),
                            (SELECT text FROM project_notes WHERE project_id = 'b')",
                    [&chats[0], &chats[3]],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            })
            .unwrap();
        assert_eq!(changes, 2);
        assert!(carry.starts_with("This chat now works in "), "{carry}");
        assert_eq!((channel.as_str(), note.as_str()), ("p1", "for work"));
        assert!(root.join("backups/before-folder-changeover.db").is_file());
        assert_eq!(change_over(&db, &follow).unwrap(), None);
    }

    #[test]
    fn only_folder_rows_nothing_refers_to_are_cleared() {
        let (_d, db) = temp_db();
        let base = tempfile::tempdir().unwrap();
        db.write(|tx| {
            tx.execute_batch(
                "CREATE TABLE schedules (definition TEXT);
                 CREATE TABLE action_sets (buttons TEXT);
                 INSERT INTO projects(id, kind, name, created_at) VALUES ('b', 'board', 'B', 1);",
            )
        })
        .unwrap();
        // (folder row, what refers to it)
        let cases = [
            ("free", ""),
            (
                "own-rows",
                "INSERT INTO project_local(project_id) VALUES ('own-rows')",
            ),
            (
                "chat",
                "INSERT INTO chats(id, project_id, title, status, harness, created_at, updated_at)
                      VALUES ('c', 'chat', 't', 'idle', 'claude', 1, 1)",
            ),
            (
                "mapped",
                "INSERT INTO project_local(project_id, primary_folder_project_id)
                        VALUES ('b', 'mapped')",
            ),
            (
                "note",
                "INSERT INTO project_notes VALUES ('note', 'x', 1, 1)",
            ),
            ("pin", "INSERT INTO project_pins VALUES ('pin', 'p', 0, 1)"),
            (
                "startup",
                "INSERT INTO project_local(project_id, startup_instructions)
                         VALUES ('startup', 'go')",
            ),
            (
                "schedule",
                "INSERT INTO schedules VALUES ('{\"projectId\":\"schedule\"}')",
            ),
            (
                "button",
                "INSERT INTO action_sets VALUES ('[{\"projectId\":\"button\"}]')",
            ),
        ];
        db.write(|tx| {
            for (id, refer) in cases {
                tx.execute(
                    "INSERT INTO projects(id, kind, name, path, created_at)
                     VALUES (?1, 'folder', ?1, ?2, 1)",
                    params![id, text(&base.path().join(id))],
                )?;
                tx.execute_batch(refer)?;
            }
            // A folder that is there stays, referred to or not.
            tx.execute(
                "INSERT INTO projects(id, kind, name, path, created_at)
                 VALUES ('there', 'folder', 'there', ?1, 1)",
                [text(base.path())],
            )
        })
        .unwrap();
        assert_eq!(clear_folder_rows(&db, base.path()).unwrap(), 2);
        let gone: Vec<String> = db
            .snapshot(|tx| {
                tx.prepare("SELECT id FROM folder_rows_removed ORDER BY id")?
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()
            })
            .unwrap();
        assert_eq!(gone, ["free", "own-rows"]);
    }
}
