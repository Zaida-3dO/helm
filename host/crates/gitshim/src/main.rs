//! Helm's git stand-in.
//!
//! Helm installs this as `git.exe` in a folder it puts first on every chat's `PATH`. It hands
//! every command to the real git unchanged, with three exceptions:
//!
//! - `git worktree add` in a repository on the "off" list is refused;
//! - `git worktree add` or `move` to anywhere else than `<root>/<repository>/<name>` is refused,
//!   with the right path to use. A repository that itself lies in the temp folder (a test's) and the
//!   `.claude/worktrees` folders Claude Code makes for its helpers are left alone;
//! - `git worktree remove` in a repository on the "off" list is refused while the worktree still
//!   holds links (junctions or symlinks), because a recursive delete could follow one into a
//!   shared folder. The message says to take the links out as directory entries first.
//!
//! A refusal ends with exit status 128.
//!
//! Helm reaches it two ways: the `PATH` prefix (PowerShell, `cmd`, programs that start `git` by
//! name) and, for bash, an exported `git` function, because Git Bash's login profile puts its own
//! `git.exe` ahead of the inherited `PATH`.
//!
//! Not covered: git aliases and autocorrected spellings of `worktree`, programs that do not use
//! `git.exe` (libgit2 and the like), `command git` in bash, and a git called by its full path. It
//! is a guard against accidents, not a sandbox.
//!
//! Environment (set by Helm when it starts a chat):
//! - `HELM_REAL_GIT`: the real git. Without it the stand-in walks `PATH` itself, skipping its own
//!   folder, and exits 127 when there is none.
//! - `HELM_WORKTREE_OFF_LIST`: the off list file.
//! - `HELM_WORKTREE_ROOT`: the folder worktrees go in; without it any place will do.
//! - `HELM_WORKTREE_ANYWHERE=1`: set by an agent when the user asked for another place.

use helm_worktrees::argv::{self, Command};
use helm_worktrees::git::{find_git_in, Git};
use helm_worktrees::{config, links, offlist, rules};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

fn real_git() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("HELM_REAL_GIT").map(PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
    }
    let me = std::env::current_exe().ok()?;
    let own_dir = me.parent()?.to_path_buf();
    find_git_in(&std::env::var_os("PATH")?, Some(&own_dir))
}

/// Run the real git with this process's arguments and environment and return its status.
fn pass_through(real: &Path, args: &[OsString]) -> ExitCode {
    match std::process::Command::new(real).args(args).status() {
        // A status outside 0..=255 (a crash code) is a failure, never a success.
        Ok(s) => ExitCode::from(s.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(1)),
        Err(e) => {
            eprintln!("helm git: could not start {}: {e}", real.display());
            ExitCode::from(127)
        }
    }
}

fn refuse(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::from(128)
}

/// The folders of the repository a command would act on: its own checkout, then the clone it
/// belongs to. Asked of the real git with the command's own `-C`, `--git-dir` and `-c` options.
fn repo_folders(real: &Path, parsed: &argv::Parsed) -> Vec<String> {
    let Ok(cwd) = std::env::current_dir() else {
        return Vec::new();
    };
    let mut args: Vec<&str> = parsed.globals.iter().map(String::as_str).collect();
    args.extend([
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
        "--show-toplevel",
    ]);
    let Some(o) = Git::new(real.to_path_buf())
        .run(&cwd, &args)
        .filter(|o| o.ok())
    else {
        return Vec::new();
    };
    let mut lines = o.text().lines();
    let (common, top) = (lines.next(), lines.next());
    let main = common
        .map(Path::new)
        .filter(|c| c.file_name().is_some_and(|n| n == ".git"))
        .and_then(Path::parent);
    top.map(Path::new)
        .into_iter()
        .chain(main)
        .map(offlist::plain_canonical)
        .collect()
}

/// The folder a command acts in: the `-C` folders applied to the current one.
fn acting_in(parsed: &argv::Parsed) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_default();
    parsed.dirs.iter().fold(cwd, |at, d| at.join(d))
}

/// `p` with its `.` and `..` parts worked out; the folder need not exist.
fn folded(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// Why `git worktree <verb>` may not put a worktree at `target`, when that is not where they go.
/// `clone` is the repository's own folder.
fn misplaced(verb: &str, clone: &str, target: &Path) -> Option<String> {
    if std::env::var_os("HELM_WORKTREE_ANYWHERE").is_some_and(|v| v == "1") {
        return None;
    }
    let root = std::env::var_os("HELM_WORKTREE_ROOT").filter(|r| !r.is_empty())?;
    let root = PathBuf::from(root);
    let target = folded(target);
    let key = rules::path_key(target.to_string_lossy());
    let below_root = key.strip_prefix(&format!("{}/", rules::path_key(root.to_string_lossy())));
    let temp = offlist::plain_canonical(&std::env::temp_dir());
    if below_root.is_some_and(|r| r.split('/').count() == 2)
        || key.contains("/.claude/worktrees/")
        || rules::is_within(clone, &temp)
    {
        return None;
    }
    let repo = config::origin_url(Path::new(clone))
        .and_then(|u| config::parse_remote(&u))
        .map_or_else(|| clone.to_owned(), |r| r.name);
    let name = target
        .file_name()
        .map(|n| rules::slug(&n.to_string_lossy()));
    let name = name
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "<name>".into());
    let right = root.join(rules::repo_short(&repo)).join(name);
    Some(format!(
        "Git worktrees go in {}, and {} is not there. Use {} instead. If the user asked for this other place, run your command again with HELM_WORKTREE_ANYWHERE=1 set: `HELM_WORKTREE_ANYWHERE=1 git worktree {verb} ...` in bash, `$env:HELM_WORKTREE_ANYWHERE=1; git worktree {verb} ...` in PowerShell.",
        root.join("<repository>").join("<name>").display(),
        target.display(),
        right.display()
    ))
}

fn main() -> ExitCode {
    // The arguments reach the real git byte for byte; only the reading below uses a lossy copy.
    let raw: Vec<OsString> = std::env::args_os().skip(1).collect();
    let args: Vec<String> = raw
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let Some(real) = real_git() else {
        eprintln!("helm git: no git found on PATH");
        return ExitCode::from(127);
    };
    let parsed = argv::parse(&args);
    if parsed.command == Command::Other {
        return pass_through(&real, &raw);
    }
    let folders = repo_folders(&real, &parsed);
    let list = std::env::var_os("HELM_WORKTREE_OFF_LIST")
        .map(|p| offlist::read(Path::new(&p)))
        .unwrap_or_default();
    let off = offlist::find(&list, &folders);
    match &parsed.command {
        Command::WorktreeAdd { path } => {
            if let Some(line) = off {
                return refuse(&format!(
                    "Worktrees are switched off for {0} in Helm. Work in the existing checkout, or turn them on with app_update_settings (changes {{\"worktrees\": {{\"repos\": {{\"{0}\": true}}}}}}) if you need one.",
                    line.repo_id
                ));
            }
            // The clone's folder comes last; outside a repository git says so itself.
            let why = path
                .as_ref()
                .zip(folders.last())
                .and_then(|(path, clone)| misplaced("add", clone, &acting_in(&parsed).join(path)));
            if let Some(why) = why {
                return refuse(&why);
            }
        }
        Command::WorktreeMove {
            from: Some(from),
            to: Some(to),
        } => {
            let mut target = acting_in(&parsed).join(to);
            // Into a folder that exists, git puts it under its own name.
            if target.is_dir() {
                target.extend(Path::new(from).file_name());
            }
            let why = folders
                .last()
                .and_then(|clone| misplaced("move", clone, &target));
            if let Some(why) = why {
                return refuse(&why);
            }
        }
        Command::WorktreeRemove { path: Some(path) } if off.is_some() => {
            let target = acting_in(&parsed).join(path);
            // A folder that cannot be read passes through: git will say what is wrong.
            if let Some(link) = links::link_entries(&target)
                .ok()
                .and_then(|l| l.into_iter().next())
            {
                return refuse(&format!(
                    "Not removing {}: it still holds links, for example {}. Take each link out on its own first (rmdir on a junction, never rm -rf), then run this again.",
                    target.display(),
                    link.display()
                ));
            }
        }
        _ => {}
    }
    pass_through(&real, &raw)
}
