//! Build files go when their chat is archived.
//!
//! A few minutes after a chat is archived, Helm removes the build output that chat made:
//!
//! - in a linked worktree the chat ran in, or added with `git worktree add`: the folders in
//!   [`BUILD_DIRS`] (and a target folder its commands named) that git ignores and tracks nothing
//!   in. A worktree with changes that are not committed, or commits no remote has, is left whole;
//! - outside any repository: a folder its commands set as Cargo's target, and only one that
//!   carries Cargo's own cache tag.
//!
//! Nothing is taken from a main checkout, and nothing another chat that is not archived runs in,
//! made the same way, or (while it is working) names in a command. A folder a program holds open
//! is left. A chat that rolled over is not finished: its successor's archive covers the whole
//! line. Switched by the `clearBuildFilesOnArchive` preference (on when missing). Only chats
//! archived after this first ran are looked at.

use crate::runtime::{ChatRuntime, Shared};
use crate::types::ContextKind;
use helm_core::{db::Database, prefs};
use helm_worktrees::{argv, config, git::Git, remove};
use rusqlite::{params, OptionalExtension, Transaction};
use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// How long after the archive the folders are looked at, so a stopped turn's own build has ended.
pub const GRACE_MS: i64 = 5 * 60_000;
/// The folder names that hold build output.
const BUILD_DIRS: [&str; 5] = ["target", "node_modules", ".next", "dist", ".turbo"];
/// How far under a worktree's top folder a build folder is looked for.
const DEPTH: usize = 3;
/// The name a folder has while it is being removed.
const CLEARING: &str = ".helm-clearing";

pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_build_sweep (
             chat_id   TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE,
             swept_at  INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS chat_build_sweep_start (
             id            INTEGER PRIMARY KEY CHECK (id = 1),
             first_ran_at  INTEGER NOT NULL
         );",
    )
}

/// What one chat's shell commands say about where it built.
#[derive(Debug, Default, PartialEq, Eq)]
struct Named {
    /// Folders set as Cargo's target.
    targets: BTreeSet<String>,
    /// The paths given to `git worktree add`, as written.
    added: BTreeSet<String>,
    /// Folders the commands went into, where a repository may be.
    dirs: BTreeSet<String>,
}

/// The words of a command line, split into simple commands. Quotes group; a backslash is kept, so
/// Windows paths come through as written.
fn segments(command: &str) -> Vec<Vec<String>> {
    let mut out = vec![Vec::new()];
    let mut word = String::new();
    let mut quote = None;
    for c in command.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, c) if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')') => {
                if !word.is_empty() {
                    out.last_mut()
                        .expect("never empty")
                        .push(std::mem::take(&mut word));
                }
                if c != ' ' && c != '\t' && !out.last().expect("never empty").is_empty() {
                    out.push(Vec::new());
                }
            }
            (None, c) => word.push(c),
        }
    }
    if !word.is_empty() {
        out.last_mut().expect("never empty").push(word);
    }
    out.retain(|s| !s.is_empty());
    out
}

/// Adds what `command` names to `named`.
fn read_command(command: &str, named: &mut Named) {
    for words in segments(command) {
        for (i, w) in words.iter().enumerate() {
            let next = words.get(i + 1);
            if let Some((name, value)) = w.split_once('=') {
                let name = name.trim_start_matches("$env:");
                if matches!(name, "CARGO_TARGET_DIR" | "--target-dir") && !value.is_empty() {
                    named.targets.insert(value.to_owned());
                }
            }
            match w.as_str() {
                // PowerShell allows spaces around the sign.
                "$env:CARGO_TARGET_DIR" if next.is_some_and(|n| n == "=") => {
                    named.targets.extend(words.get(i + 2).cloned());
                }
                "--target-dir" => named.targets.extend(next.cloned()),
                "cd" | "-C" | "Set-Location" => named.dirs.extend(next.cloned()),
                "git" | "git.exe" => {
                    if let argv::Command::WorktreeAdd { path: Some(p) } =
                        argv::parse(&words[i + 1..]).command
                    {
                        named.added.insert(p);
                    }
                }
                _ => {}
            }
        }
    }
}

/// `/c/x` and `C:/x` as one spelling; `None` for a path that is not absolute or still holds a
/// variable.
fn absolute(written: &str) -> Option<PathBuf> {
    if written.contains(['$', '%', '*']) {
        return None;
    }
    let s = written.replace('\\', "/");
    let b = s.as_bytes();
    let s = if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b'/' {
        format!("{}:/{}", (b[1] as char).to_ascii_uppercase(), &s[3..])
    } else {
        s
    };
    let path = PathBuf::from(s);
    (path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)).then_some(path)
}

/// A path as it is compared: forward slashes, lower case, no trailing slash.
fn key(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

fn key_of(path: &Path) -> String {
    key(&path.to_string_lossy())
}

/// Whether `inner` is `outer` or lies under it (both keys).
fn within(inner: &str, outer: &str) -> bool {
    inner == outer
        || inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether the worktree at `path` is the one a `git worktree add <written>` made.
fn added_as(path: &str, written: &str) -> bool {
    if let Some(abs) = absolute(written) {
        return key_of(&abs) == path;
    }
    let mut tail = key(written);
    while let Some(rest) = tail.strip_prefix("../").or_else(|| tail.strip_prefix("./")) {
        tail = rest.to_owned();
    }
    !tail.is_empty() && !tail.starts_with("..") && path.ends_with(&format!("/{tail}"))
}

/// Whether a command line names the folder, by its path or its own name.
fn mentions(command: &str, folder: &str) -> bool {
    let Some(name) = folder.rsplit('/').next().filter(|n| !n.is_empty()) else {
        return false;
    };
    let text = command.replace('\\', "/").to_lowercase();
    let part = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    text.match_indices(name).any(|(at, _)| {
        !text[..at].chars().next_back().is_some_and(part)
            && !text[at + name.len()..].chars().next().is_some_and(part)
    })
}

/// A chat that is not archived, as far as it can hold a folder.
#[derive(Debug, Default)]
struct Other {
    folder: Option<String>,
    working: bool,
    commands: Vec<String>,
}

/// Everything the database knows that the choice of folders needs.
#[derive(Debug, Default)]
struct Facts {
    /// The folders of the chat and of those it rolled over from.
    folders: Vec<String>,
    commands: Vec<String>,
    others: Vec<Other>,
}

/// The shell commands a chat ran, as stored. A call too long to be stored whole is taken as text.
fn commands_of(tx: &Transaction<'_>, chat: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = tx.prepare(
        "SELECT json_extract(details, '$.toolArgs') FROM messages
         WHERE chat_id = ?1 AND tool_name IN ('Bash', 'PowerShell') AND details IS NOT NULL",
    )?;
    let rows = st.query_map([chat], |r| r.get::<_, Option<String>>(0))?;
    let mut out = Vec::new();
    for row in rows {
        let Some(args) = row? else { continue };
        let command = serde_json::from_str::<serde_json::Value>(&args)
            .ok()
            .and_then(|v| v.get("command")?.as_str().map(str::to_owned));
        out.push(command.unwrap_or(args));
    }
    Ok(out)
}

fn folder_of(tx: &Transaction<'_>, chat: &str) -> rusqlite::Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT p.path FROM chats c JOIN projects p ON p.id = c.project_id WHERE c.id = ?1",
            [chat],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

fn gather(tx: &Transaction<'_>, chat: &str) -> rusqlite::Result<Facts> {
    let mut facts = Facts::default();
    let mut line = vec![chat.to_owned()];
    let mut seen: HashSet<String> = line.iter().cloned().collect();
    let mut at = 0;
    while at < line.len() {
        let id = line[at].clone();
        at += 1;
        facts.folders.extend(folder_of(tx, &id)?);
        facts.commands.extend(commands_of(tx, &id)?);
        let mut st = tx.prepare("SELECT id FROM chats WHERE next_session_id = ?1")?;
        let before = st.query_map([&id], |r| r.get::<_, String>(0))?;
        for b in before {
            let b = b?;
            if seen.insert(b.clone()) {
                line.push(b);
            }
        }
    }
    let mut st = tx.prepare("SELECT id, status FROM chats WHERE archived = 0")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, status) = row?;
        if seen.contains(&id) {
            continue;
        }
        facts.others.push(Other {
            folder: folder_of(tx, &id)?,
            working: matches!(status.as_str(), "starting" | "running" | "stopping"),
            commands: commands_of(tx, &id)?,
        });
    }
    Ok(facts)
}

/// Whether a chat that is not archived has a claim on `folder`: it runs inside it, or its own
/// commands made it.
fn claimed(folder: &Path, others: &[Other]) -> bool {
    let want = key_of(folder);
    others.iter().any(|o| {
        if o.folder.as_deref().is_some_and(|f| within(&key(f), &want)) {
            return true;
        }
        let mut named = Named::default();
        o.commands.iter().for_each(|c| read_command(c, &mut named));
        named.added.iter().any(|a| added_as(&want, a))
            || named
                .targets
                .iter()
                .filter_map(|t| absolute(t))
                .any(|t| key_of(&t) == want)
    })
}

/// [`claimed`], or a working chat names it: for a worktree or a target folder, whose own names
/// say which is meant (a build folder inside one is just "target").
fn held(folder: &Path, others: &[Other]) -> bool {
    let want = key_of(folder);
    claimed(folder, others)
        || others
            .iter()
            .any(|o| o.working && o.commands.iter().any(|c| mentions(c, &want)))
}

/// The worktree or repository a folder stands in: the nearest one up that holds a `.git`.
fn repository_of(dir: &Path) -> Option<&Path> {
    dir.ancestors()
        .find(|d| std::fs::symlink_metadata(d.join(".git")).is_ok())
}

/// The top folders of a repository's worktrees, its main checkout among them.
fn worktrees_of(git: &Git, repo: &Path) -> Vec<PathBuf> {
    git.run(repo, &["worktree", "list", "--porcelain"])
        .filter(|o| o.ok())
        .map(|o| {
            o.text()
                .lines()
                .filter_map(|l| l.strip_prefix("worktree "))
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

fn linked_worktree(git: &Git, dir: &Path) -> bool {
    !config::is_clone_root(dir)
        && remove::main_checkout(git, dir).is_some_and(|m| key_of(&m) != key_of(dir))
}

/// Whether nothing in the worktree exists only here: no change is uncommitted, and a remote has
/// its HEAD. Anything that cannot be read says no.
fn work_is_pushed(git: &Git, worktree: &Path) -> bool {
    let said = |args: &[&str]| {
        git.run(worktree, args)
            .filter(|o| o.ok())
            .map(|o| o.text().to_owned())
    };
    said(&["status", "--porcelain", "--untracked-files=all"]).is_some_and(|s| s.is_empty())
        && said(&["branch", "--remotes", "--contains", "HEAD"]).is_some_and(|s| !s.is_empty())
}

/// Whether git ignores the folder and tracks nothing in it.
fn only_output(git: &Git, worktree: &Path, dir: &Path) -> bool {
    let Ok(rel) = dir.strip_prefix(worktree) else {
        return false;
    };
    let rel = format!("{}/", rel.to_string_lossy().replace('\\', "/"));
    git.run(worktree, &["ls-files", "--", &rel])
        .is_some_and(|o| o.ok() && o.text().is_empty())
        && git
            .run(worktree, &["check-ignore", "--quiet", "--", &rel])
            .is_some_and(|o| o.ok())
}

/// A folder of its own, not a link or junction to one.
fn real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

fn find_build_dirs(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" || !real_dir(&path) {
            continue;
        }
        if BUILD_DIRS.contains(&name.as_str()) {
            out.push(path);
        } else if depth > 1 {
            find_build_dirs(&path, depth - 1, out);
        }
    }
}

/// Cargo tags the target folders it creates.
fn cargo_made(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("CACHEDIR.TAG")).is_ok_and(|t| t.contains("created by cargo"))
        && !dir.join("Cargo.toml").exists()
}

/// The folders to remove for one archived chat.
fn choose(git: &Git, facts: &Facts) -> Vec<PathBuf> {
    let mut named = Named::default();
    facts
        .commands
        .iter()
        .for_each(|c| read_command(c, &mut named));

    // The linked worktrees the chat ran in or added.
    let mut worktrees: Vec<PathBuf> = Vec::new();
    let places: Vec<PathBuf> = facts
        .folders
        .iter()
        .chain(&named.dirs)
        .filter_map(|d| absolute(d))
        .collect();
    let repos: BTreeSet<&Path> = places.iter().filter_map(|p| repository_of(p)).collect();
    let mine: Vec<String> = facts.folders.iter().map(|f| key(f)).collect();
    for repo in repos {
        for wt in worktrees_of(git, repo) {
            let k = key_of(&wt);
            if (mine.iter().any(|f| within(f, &k)) || named.added.iter().any(|a| added_as(&k, a)))
                && linked_worktree(git, &wt)
                && !worktrees.iter().any(|w| key_of(w) == k)
            {
                worktrees.push(wt);
            }
        }
    }
    let targets: Vec<PathBuf> = named.targets.iter().filter_map(|t| absolute(t)).collect();

    let mut out: Vec<PathBuf> = Vec::new();
    let mut unpushed = false;
    for wt in &worktrees {
        if !work_is_pushed(git, wt) {
            unpushed = true;
            continue;
        }
        if held(wt, &facts.others) {
            continue;
        }
        let mut dirs = Vec::new();
        find_build_dirs(wt, DEPTH, &mut dirs);
        dirs.extend(
            targets
                .iter()
                .filter(|t| key_of(t) != key_of(wt) && within(&key_of(t), &key_of(wt)))
                .filter(|t| real_dir(t) && cargo_made(t))
                .cloned(),
        );
        out.extend(dirs.into_iter().filter(|d| only_output(git, wt, d)));
    }
    // A target folder beside the repositories may be what an unfinished worktree builds into.
    if !unpushed {
        out.extend(
            targets
                .into_iter()
                .filter(|t| repository_of(t).is_none() && real_dir(t) && cargo_made(t))
                .filter(|t| !held(t, &facts.others)),
        );
    }
    out.retain(|d| !claimed(d, &facts.others));
    out.sort();
    out.dedup();
    out
}

/// The bytes under a folder, without following links.
fn size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match std::fs::symlink_metadata(e.path()) {
            Ok(m) if m.file_type().is_symlink() => 0,
            Ok(m) if m.is_dir() => size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Removes one folder and says how much it held. It is renamed first: Windows refuses that while
/// a program holds anything inside, which leaves the folder whole. Links inside are removed, never
/// followed.
fn clear(dir: &Path) -> Option<u64> {
    if !real_dir(dir) {
        return None;
    }
    let bytes = size(dir);
    let mut name = dir.file_name()?.to_os_string();
    name.push(CLEARING);
    let doomed = dir.with_file_name(name);
    std::fs::rename(dir, &doomed).ok()?;
    if let Err(e) = std::fs::remove_dir_all(&doomed) {
        log::warn!("build files in {} were not all removed: {e}", dir.display());
        let _ = std::fs::rename(&doomed, dir);
        return None;
    }
    Some(bytes)
}

/// What one pass removed.
#[derive(Debug, Default)]
pub(crate) struct Cleared {
    pub chat_id: String,
    pub folders: Vec<PathBuf>,
    pub bytes: u64,
}

impl Cleared {
    /// The line the chat keeps.
    pub(crate) fn note(&self) -> String {
        let gb = self.bytes as f64 / 1e9;
        let size = if gb >= 1.0 {
            format!("{gb:.1} GB")
        } else {
            format!("{} MB", self.bytes / 1_000_000)
        };
        let folders: Vec<String> = self
            .folders
            .iter()
            .map(|f| f.display().to_string())
            .collect();
        format!(
            "Helm cleared {size} of build files after this chat was archived: {}.",
            folders.join(", ")
        )
    }
}

/// The longest-archived chat that has not been looked at, if one is due.
fn due(tx: &Transaction<'_>, now: i64) -> rusqlite::Result<Option<(String, bool)>> {
    tx.execute(
        "INSERT OR IGNORE INTO chat_build_sweep_start(id, first_ran_at) VALUES (1, ?1)",
        [now],
    )?;
    tx.query_row(
        "SELECT c.id, c.next_session_id IS NOT NULL FROM chats c
         LEFT JOIN chat_build_sweep s ON s.chat_id = c.id
         WHERE c.archived = 1 AND c.status NOT IN ('starting', 'running', 'stopping')
           AND c.updated_at >= (SELECT first_ran_at FROM chat_build_sweep_start WHERE id = 1)
           AND c.updated_at <= ?1
           AND (s.swept_at IS NULL OR s.swept_at < c.updated_at)
         ORDER BY c.updated_at LIMIT 1",
        params![now - GRACE_MS],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// One pass: look at the next chat that is due and remove its build files.
pub(crate) fn run(db: &Database, git: &Git, now: i64) -> Option<Cleared> {
    let picked = db.write(|tx| {
        if !prefs::get_or(tx, prefs::CLEAR_BUILD_FILES, true) {
            return Ok(None);
        }
        let Some((chat, rolled_over)) = due(tx, now)? else {
            return Ok(None);
        };
        // Claimed before the folders are touched, so a pass that dies does not repeat for ever.
        tx.execute(
            "INSERT INTO chat_build_sweep(chat_id, swept_at) VALUES (?1, ?2)
             ON CONFLICT(chat_id) DO UPDATE SET swept_at = ?2",
            params![chat, now],
        )?;
        Ok::<_, rusqlite::Error>((!rolled_over).then_some(chat))
    });
    let chat_id = picked.ok().flatten()?;
    let facts = db.snapshot(|tx| gather(tx, &chat_id)).ok()?;
    let mut done = Cleared {
        chat_id,
        ..Cleared::default()
    };
    for dir in choose(git, &facts) {
        if let Some(bytes) = clear(&dir) {
            done.bytes += bytes;
            done.folders.push(dir);
        }
    }
    (!done.folders.is_empty()).then_some(done)
}

/// The maintenance tick's part: one pass off the tick's own thread, one at a time.
pub(crate) fn pass(sh: &Arc<Shared>) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let sh = sh.clone();
    tokio::task::spawn_blocking(move || {
        if let Some(done) = Git::locate().and_then(|git| run(&sh.db, &git, helm_core::now_ms())) {
            log::info!("chat {}: {}", done.chat_id, done.note());
            ChatRuntime { sh }.add_context_row(&done.chat_id, ContextKind::Notice, &done.note());
        }
        BUSY.store(false, Ordering::SeqCst);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::tests::temp_db;
    use crate::store;

    #[test]
    fn commands_name_target_folders_worktrees_and_places() {
        type Words = &'static [&'static str];
        let rows: [(&str, Words, Words, Words); 5] = [
            (
                r#"export CARGO_TARGET_DIR="C:/w/a b-target"; cargo test"#,
                &["C:/w/a b-target"],
                &[],
                &[],
            ),
            (
                r#"$env:CARGO_TARGET_DIR = 'D:\t\x'; cargo build --target-dir=E:\y"#,
                &[r"D:\t\x", r"E:\y"],
                &[],
                &[],
            ),
            (
                "cd /c/code/app && git worktree add -b fix ../fix origin/main 2>&1 | tail -3",
                &[],
                &["../fix"],
                &["/c/code/app"],
            ),
            (
                "git -C C:/code/app worktree add C:/w/app/two",
                &[],
                &["C:/w/app/two"],
                &["C:/code/app"],
            ),
            (
                "echo 'git worktree add nothing' && git status",
                &[],
                &[],
                &[],
            ),
        ];
        let set = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<BTreeSet<_>>();
        for (command, targets, added, dirs) in rows {
            let mut named = Named::default();
            read_command(command, &mut named);
            let want = Named {
                targets: set(targets),
                added: set(added),
                dirs: set(dirs),
            };
            assert_eq!(named, want, "{command}");
        }
    }

    #[test]
    fn an_archived_chats_build_files_go_and_nothing_else_does() {
        let git = Git::locate().expect("git is installed");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
        let sh = |at: &Path, args: &[&str]| {
            let out = git.run(at, args).expect("git runs");
            assert!(out.ok(), "git {args:?} in {}", at.display());
        };
        let write = |path: PathBuf, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };

        // A repository with its remote, a finished worktree and one with work that is only here.
        let origin = root.join("origin.git");
        let main = root.join("app");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::create_dir_all(&main).unwrap();
        sh(&origin, &["init", "--quiet", "--bare"]);
        sh(&main, &["init", "--quiet"]);
        for (k, v) in [("user.name", "t"), ("user.email", "t@example.com")] {
            sh(&main, &["config", k, v]);
        }
        write(main.join(".gitignore"), "target/\nnode_modules/\ndist/\n");
        write(main.join("src/a.rs"), "a");
        write(main.join("web/dist/kept.js"), "tracked");
        sh(&main, &["add", ".gitignore", "src"]);
        sh(&main, &["add", "--force", "web/dist/kept.js"]);
        sh(&main, &["commit", "--quiet", "-m", "one"]);
        sh(
            &main,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        sh(&main, &["push", "--quiet", "origin", "HEAD:main"]);
        sh(&main, &["fetch", "--quiet", "origin"]);
        for name in ["done", "wip", "shared"] {
            let at = format!("../{name}");
            sh(&main, &["worktree", "add", "--quiet", "-b", name, &at]);
        }
        let (done, wip, shared) = (root.join("done"), root.join("wip"), root.join("shared"));
        write(wip.join("src/b.rs"), "not committed");
        for wt in [&main, &done, &wip, &shared] {
            write(wt.join("target/debug/x.bin"), "xxxx");
        }
        write(done.join("web/node_modules/m/i.js"), "m");
        write(done.join("web/dist/kept.js"), "tracked");
        let tag = "Signature: x\n# This file is a cache directory tag created by cargo.\n";
        write(root.join("done-target/CACHEDIR.TAG"), tag);
        write(root.join("notes/CACHEDIR.TAG"), "something else");

        let (_d, db) = temp_db();
        db.write(init).unwrap();
        let chat = |folder: &Path| {
            db.write(|tx| store::create_chat(tx, &folder.to_string_lossy(), None, None, 1))
                .unwrap()
        };
        let ran = |id: &str, n: i64, command: String| {
            let args = serde_json::json!({ "command": command }).to_string();
            let details = serde_json::json!({ "toolArgs": args }).to_string();
            db.write(|tx| {
                tx.execute(
                    "INSERT INTO messages(chat_id, source_key, role, tool_name, timestamp, sequence, details)
                     VALUES (?1, ?2, 'toolResult', 'Bash', 1, ?3, ?4)",
                    params![id, format!("m{n}"), n, details],
                )
            })
            .unwrap();
        };
        let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let crew = chat(&main);
        ran(
            &crew,
            1,
            format!(
                "cd {m} && git worktree add -b done ../done && git worktree add ../wip && git worktree add ../shared",
                m = slash(&main)
            ),
        );
        ran(
            &crew,
            2,
            format!(
                "CARGO_TARGET_DIR={}/done-target cargo test; cargo build --target-dir {}/notes",
                slash(&root),
                slash(&root)
            ),
        );
        // Another chat that is not archived runs in one of the worktrees.
        chat(&shared);

        let t = 10 * GRACE_MS;
        assert!(run(&db, &git, t).is_none(), "nothing is archived yet");
        db.write(|tx| crate::archive::archive_in_tx(tx, &crew, t + 1))
            .unwrap()
            .unwrap();
        assert!(run(&db, &git, t + 2).is_none(), "not before the grace ends");

        // The unpushed worktree keeps the target beside the repositories too.
        let got = run(&db, &git, t + GRACE_MS + 2).expect("something to clear");
        let names: Vec<String> = got
            .folders
            .iter()
            .map(|f| key_of(f).replace(&key_of(&root), ""))
            .collect();
        assert_eq!(names, ["/done/target", "/done/web/node_modules"]);
        assert!(done.join("web/dist/kept.js").exists(), "tracked files stay");
        for kept in [&main, &wip, &shared] {
            assert!(kept.join("target/debug/x.bin").exists(), "{kept:?}");
        }
        assert!(root.join("done-target").exists());
        assert!(
            run(&db, &git, t + 2 * GRACE_MS).is_none(),
            "once per archive"
        );

        // Once that work is pushed, a later archive takes the outside target; the folder without
        // Cargo's tag is never taken.
        std::fs::remove_file(wip.join("src/b.rs")).unwrap();
        db.write(|tx| {
            crate::archive::restore_in_tx(tx, &crew, t + 3 * GRACE_MS)?.ok();
            crate::archive::archive_in_tx(tx, &crew, t + 3 * GRACE_MS)
        })
        .unwrap()
        .unwrap();
        let got = run(&db, &git, t + 5 * GRACE_MS).expect("the rest");
        assert_eq!(got.folders.len(), 2, "{:?}", got.folders);
        assert!(!root.join("done-target").exists() && !wip.join("target").exists());
        assert!(root.join("notes").exists() && main.join("target").exists());
    }
}
