//! Commits a report says were made, looked up in the repository.
//!
//! An agent that hands its work over names the commits it made, and now and then names one that
//! was never made. Git knows, so no model is asked: the ids a report calls commits are looked up,
//! and the ones that do not exist are said to whoever reads the report and to whoever wrote it.
//!
//! A wrong alarm costs more than a missed one, so every doubt is silence:
//!
//! - only ids the text itself calls commits are looked at ([`named_commits`]), never any other
//!   short hex word, and never on a line about a merge or another machine, whose commits may not
//!   have been fetched here;
//! - the id must be absent from the repositories the text names by path, from the chat's own
//!   folder and from every checkout Helm knows, and at least one of the first two must be a
//!   repository;
//! - a shallow or partial clone, a path that is not there, a slow disk or a git that answers
//!   anything unexpected settles nothing.

use crate::runtime::Shared;
use crate::submit::{host_send, HostSend};
use crate::types::{MessageKind, Subagent, SubagentStatus, SubmissionOrigin};
use helm_core::db::Database;
use rusqlite::OptionalExtension;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long one report's check may take in all; past it nothing is said.
const DEADLINE: Duration = Duration::from_secs(5);
/// The most ids looked at in one report.
const MAX_COMMITS: usize = 30;

/// Commits a report names that do not exist, and the folder of the repository they should be in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub commits: Vec<String>,
    pub folder: String,
}

impl Missing {
    /// "commit a does not exist" / "commits a and b do not exist".
    fn fact(&self) -> String {
        let (last, rest) = self.commits.split_last().expect("never empty");
        let place = &self.folder;
        if rest.is_empty() {
            format!("commit {last} does not exist in {place}")
        } else {
            format!(
                "commits {} and {last} do not exist in {place}",
                rest.join(", ")
            )
        }
    }

    /// Put in front of a chat's report, for the chat that receives it.
    pub fn for_reader(&self) -> String {
        format!(
            "[Helm checked this report: {}. Do not count that work as saved until the sender has corrected it.]",
            self.fact()
        )
    }

    /// The answer to the chat that sent the report.
    pub fn for_writer(&self) -> String {
        format!(
            "Your message was sent, but {}, and Helm told the chat you wrote to. Look with git log, commit what is not saved yet, and send the right ids. If the commits are in another repository, name its folder.",
            self.fact()
        )
    }

    fn for_helper(&self, name: &str) -> String {
        format!(
            "Helm checked the report of your helper \"{name}\": {}. Do not count that work as done: look with git log and git status before you build on it or tell anyone it is finished.",
            self.fact()
        )
    }
}

/// Look up the commits `text`, written by the chat `chat_id`, says exist. `None` when all of them
/// do, when it names none, and whenever the answer is not certain.
pub async fn check(db: Arc<Database>, chat_id: &str, text: &str) -> Option<Missing> {
    let commits = named_commits(text);
    if commits.is_empty() {
        return None;
    }
    let (chat_id, text) = (chat_id.to_owned(), text.to_owned());
    let look = tokio::task::spawn_blocking(move || {
        let (own, known, commits) = places(&db, &chat_id, commits)?;
        look_up(&text, own.as_deref(), &known, commits)
    });
    // A folder on a drive that went away can hold a plain file check far past the deadline.
    tokio::time::timeout(DEADLINE, look).await.ok()?.ok()?
}

/// Check what a helper that has just finished told the chat that started it, and tell that chat
/// when a commit in it does not exist. Runs beside the chat; nothing waits for it.
pub(crate) fn check_helper(sh: &Arc<Shared>, chat_id: &str, s: &Subagent, report: Option<&str>) {
    let Some(report) = report.filter(|_| s.status == SubagentStatus::Completed) else {
        return;
    };
    if named_commits(report).is_empty() {
        return;
    }
    let (sh, chat_id) = (sh.clone(), chat_id.to_owned());
    let (name, report) = (s.name.clone(), report.to_owned());
    sh.handle.clone().spawn(async move {
        let Some(missing) = check(sh.db.clone(), &chat_id, &report).await else {
            return;
        };
        let sent = host_send(
            &crate::runtime::ChatRuntime { sh },
            HostSend {
                chat_id: &chat_id,
                submission_id: &uuid::Uuid::new_v4().to_string(),
                text: &missing.for_helper(&name),
                origin: SubmissionOrigin::App,
                page: None,
                kind: Some(MessageKind::Nudge),
                wait: None,
            },
        );
        if let Err(e) = sent {
            log::debug!("missing-commit note not sent to {chat_id}: {}", e.message);
        }
    });
}

/// The writer's own folder, every checkout Helm knows, and the ids that are not one of Helm's own
/// chats or projects under a short name.
#[allow(clippy::type_complexity)]
fn places(
    db: &Database,
    chat_id: &str,
    commits: Vec<String>,
) -> Option<(Option<PathBuf>, Vec<PathBuf>, Vec<String>)> {
    db.snapshot(|tx| {
        let own: Option<String> = tx
            .query_row(
                "SELECT p.path FROM chats c JOIN projects p ON p.id = c.project_id WHERE c.id = ?1",
                [chat_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        // The table of checkouts belongs to the projects crate; a host without it knows none.
        let has: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'repo_checkouts')",
            [],
            |r| r.get(0),
        )?;
        let known = if has {
            tx.prepare("SELECT path FROM repo_checkouts")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        let mut ids = tx.prepare(
            "SELECT EXISTS(SELECT 1 FROM chats WHERE id LIKE ?1 || '%')
                 OR EXISTS(SELECT 1 FROM projects WHERE id LIKE ?1 || '%')",
        )?;
        let mut kept = Vec::new();
        for c in commits {
            if !ids.query_row([&c], |r| r.get::<_, bool>(0))? {
                kept.push(c);
            }
        }
        Ok::<_, rusqlite::Error>((
            own.filter(|p| !p.is_empty()).map(PathBuf::from),
            known.into_iter().map(PathBuf::from).collect(),
            kept,
        ))
    })
    .ok()
}

/// Which of `commits` exist nowhere, looking in the folders `text` names, then the writer's own,
/// then the other checkouts.
fn look_up(
    text: &str,
    own: Option<&Path>,
    known: &[PathBuf],
    commits: Vec<String>,
) -> Option<Missing> {
    if commits.is_empty() {
        return None;
    }
    let until = Instant::now() + DEADLINE;
    let git = find_git()?;
    // A path that is not there may be the very repository the commits are in.
    let named = named_folders(text)?;
    let mut home: Option<&Path> = None;
    let mut left = commits;
    for dir in named.iter().map(PathBuf::as_path).chain(own) {
        match absent(&git, dir, &left, until)? {
            Found::NoRepository => continue,
            Found::Absent(a) => left = a,
        }
        if left.is_empty() {
            return None;
        }
        if !whole(&git, dir, until)? {
            return None;
        }
        home = home.or(Some(dir));
    }
    let home = home?;
    for dir in known {
        // A checkout that cannot be read is no help either way.
        let Some(Found::Absent(a)) = absent(&git, dir, &left, until) else {
            if Instant::now() >= until {
                return None;
            }
            continue;
        };
        left = a;
        if left.is_empty() {
            return None;
        }
    }
    Some(Missing {
        commits: left,
        folder: home.to_string_lossy().into_owned(),
    })
}

enum Found {
    NoRepository,
    Absent(Vec<String>),
}

/// The ids of `commits` the repository around `dir` does not have, or `None` when git's answer is
/// not one of the plain ones. An id that is short for several objects counts as there.
fn absent(git: &Path, dir: &Path, commits: &[String], until: Instant) -> Option<Found> {
    let asked: String = commits
        .iter()
        .map(|c| format!("{c}^{{commit}}\n"))
        .collect();
    let (ok, out, err) = run(git, dir, &["cat-file", "--batch-check"], &asked, until)?;
    if !ok {
        return err
            .contains("not a git repository")
            .then_some(Found::NoRepository);
    }
    let lines: Vec<&str> = out.lines().collect();
    if lines.len() != commits.len() {
        return None;
    }
    Some(Found::Absent(
        commits
            .iter()
            .zip(lines)
            .filter(|(_, l)| l.ends_with(" missing"))
            .map(|(c, _)| c.clone())
            .collect(),
    ))
}

/// Whether the repository holds its whole history: not a shallow clone, nor one that fetches
/// objects only when they are needed.
fn whole(git: &Path, dir: &Path, until: Instant) -> Option<bool> {
    let (ok, out, _) = run(
        git,
        dir,
        &["rev-parse", "--is-shallow-repository"],
        "",
        until,
    )?;
    if !ok || out.trim() != "false" {
        return Some(false);
    }
    let partial = [
        "config",
        "--get-regexp",
        r"^(extensions\.partialclone|remote\..*\.promisor)$",
    ];
    let (found, _, _) = run(git, dir, &partial, "", until)?;
    Some(!found)
}

/// The first real `git` on `PATH`.
fn find_git() -> Option<PathBuf> {
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// Run git without a window, killed at `until`: whether it succeeded, and what it wrote.
fn run(
    git: &Path,
    dir: &Path,
    args: &[&str],
    input: &str,
    until: Instant,
) -> Option<(bool, String, String)> {
    if Instant::now() >= until || !dir.is_dir() {
        return None;
    }
    let mut cmd = Command::new(git);
    cmd.current_dir(dir).arg("--no-pager").args(args);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().to_ascii_uppercase().starts_with("GIT_") {
            cmd.env_remove(&k);
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(helm_workers::priority::creation_flags(true));
    }
    let mut child = cmd.spawn().ok()?;
    // Both answers are a few short lines, well inside a pipe, so they can be read at the end.
    let mut stdin = child.stdin.take()?;
    let _ = stdin.write_all(input.as_bytes());
    drop(stdin);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let (mut out, mut err) = (String::new(), String::new());
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    child.stderr.take()?.read_to_string(&mut err).ok()?;
    Some((status.success(), out, err))
}

/// The folders `text` names by full path (a file's own folder for a file), or `None` when it
/// names one that is not there.
fn named_folders(text: &str) -> Option<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = Vec::new();
    // Places this PC may not see, or not under that name: another machine's folders, a share.
    const AWAY: &[&str] = &["~", "\\\\", "/home/", "/mnt/", "/root/", "/srv/", "/opt/"];
    for word in text.split(|c: char| c.is_whitespace() || "`\"'<>()[]{}|*,;".contains(c)) {
        let mut word = word.trim_end_matches(['.', ':', '!', '?']).to_owned();
        // Git Bash's own spelling of a drive.
        let b = word.as_bytes();
        if cfg!(windows)
            && b.len() > 3
            && (b[0], b[2]) == (b'/', b'/')
            && b[1].is_ascii_alphabetic()
        {
            word = format!("{}:{}", &word[1..2], &word[2..]);
        }
        let b = word.as_bytes();
        let drive = b.len() > 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/')
            && !word.contains("://");
        let rooted = cfg!(unix) && b.len() > 1 && b[0] == b'/' && b[1] != b'/';
        if !drive && !rooted {
            if word.len() > 1 && AWAY.iter().any(|a| word.starts_with(a)) {
                return None;
            }
            continue;
        }
        let path = PathBuf::from(&word);
        let dir = if path.is_dir() {
            path
        } else if path.is_file() {
            path.parent()?.to_path_buf()
        } else {
            return None;
        };
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    Some(out)
}

/// Lines about commits that may be somewhere else, or that already say they are not there.
const ELSEWHERE: &[&str] = &[
    "merged",
    "squash",
    "github",
    "gitlab",
    "pull request",
    "upstream",
    "ssh ",
    "not found",
    "not exist",
    "n't exist",
    "no such",
    "missing",
    "invented",
];
/// Words that make a hex word something other than a commit wherever they stand before it.
const OTHER_IDS: &[&str] = &[
    "task", "item", "chat", "id", "row", "board", "issue", "ticket", "project", "page", "message",
];
/// Words that may stand between "commit" and the id it introduces.
const FILLERS: &[&str] = &[
    "is",
    "as",
    "are",
    "was",
    "were",
    "made",
    "at",
    "in",
    "with",
    "the",
    "my",
    "new",
    "hash",
    "hashes",
    "sha",
    "id",
    "ids",
    "and",
    "tip",
    "commit",
    "commits",
    "committed",
];

fn is_commit_word(w: &str) -> bool {
    matches!(w, "commit" | "commits" | "committed" | "tip")
}

fn is_comma(c: char) -> bool {
    matches!(c, ',' | ';' | '&' | '+')
}

/// A shortened or full commit id: 7 to 40 lower-case hex characters holding both a digit and a
/// letter, so that neither a number nor a plain word is taken for one.
fn is_commit_id(w: &str) -> bool {
    (7..=40).contains(&w.len())
        && w.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && w.bytes().any(|b| b.is_ascii_digit())
        && w.bytes().any(|b| b.is_ascii_alphabetic())
}

/// The ids `text` calls commits: right after the word ("commit 1a2b3c4", "committed as ..."), in
/// a run after it ("commits a, b and c"), after the commas of a line that begins its list with a
/// colon ("Commits: a adds X; b fixes Y"), or at the start of the lines under a "Commits" line.
pub fn named_commits(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut other: Vec<String> = Vec::new();
    let mut under = false;
    for line in text.lines() {
        let lower = line.to_lowercase();
        let away = ELSEWHERE.iter().any(|w| lower.contains(w));
        // Words, and the marks that split a list. A word glued to more (`a-b`, `x/y`, `a.b`)
        // stays whole, so an id inside a path, an address or a longer id is never cut out of it.
        let spaced = line.replace(['`', '*', '"', '\'', '|'], " ");
        let mut words: Vec<&str> = Vec::new();
        for w in spaced.split_whitespace() {
            let (mut core, mut tail) = (w, "");
            if let Some(i) = w.find(|c: char| !matches!(c, '(' | '[')) {
                if i > 0 {
                    words.push(&w[..i]);
                    core = &w[i..];
                }
            }
            if let Some(i) = core.rfind(|c: char| !matches!(c, ',' | ';' | ':' | '.' | ')' | ']')) {
                let end = i + core[i..].chars().next().map_or(0, char::len_utf8);
                (core, tail) = core.split_at(end);
            }
            words.push(core);
            if !tail.is_empty() {
                words.push(tail);
            }
        }
        let head = words.iter().position(|w| is_commit_word(&w.to_lowercase()));
        // A list's own marker: "-", "1." or "2)".
        let first = words.iter().position(|w| {
            w.chars().any(char::is_alphanumeric) && !w.bytes().all(|b| b.is_ascii_digit())
        });
        let colon = head.is_some_and(|h| {
            words[h + 1..]
                .iter()
                .take(4)
                .take_while(|w| !is_commit_id(w))
                .any(|w| *w == ":")
        });
        // `run`: the commit word, or an id it introduced, still speaks for what comes next.
        let mut run = false;
        let mut in_line = 0;
        // A list item's own second line speaks about the item, it does not start one.
        let wrapped =
            line.starts_with([' ', '\t']) && line.trim_start().starts_with(char::is_alphanumeric);
        for (i, w) in words.iter().enumerate() {
            let before = words[..i].last().map(|b| b.to_lowercase());
            let before = before.as_deref().unwrap_or("");
            let mark = !w.chars().any(char::is_alphanumeric);
            if is_commit_id(w) {
                let listed = colon && !before.is_empty() && before.chars().all(is_comma);
                if !run && OTHER_IDS.contains(&before.trim_end_matches('s')) {
                    other.push((*w).to_owned());
                } else if !away && (run || listed || (under && !wrapped && Some(i) == first)) {
                    found.push((*w).to_owned());
                    in_line += 1;
                    run = true;
                }
            } else if mark {
                run = run && !w.contains('.') && (in_line == 0 || w.chars().all(is_comma));
            } else {
                let l = w.to_lowercase();
                run = is_commit_word(&l)
                    || (run && FILLERS.contains(&l.as_str()) && (in_line == 0 || l == "and"));
            }
        }
        // An empty line, a code fence or a table's rule.
        let blank = first.is_none() || line.trim_start().starts_with("```");
        if head.is_some() && in_line == 0 {
            // "Commits:", "## Commits", "Three commits on the branch:", "| Commit | What |".
            under = line.trim_start().starts_with('#')
                || words.last() == Some(&":")
                || words.len() == 1
                || (line.trim_start().starts_with('|') && head == first);
        } else if !blank && in_line == 0 && !line.starts_with([' ', '\t']) {
            under = false;
        }
    }
    let mut out: Vec<String> = Vec::new();
    for c in found {
        if !other.contains(&c) && !out.contains(&c) && out.len() < MAX_COMMITS {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn only_ids_the_text_calls_commits_are_taken() {
        let rows: &[(&str, &[&str])] = &[
            ("Done. Commit 1a2b3c4 adds the list.", &["1a2b3c4"]),
            ("Committed as `1a2b3c4d`.", &["1a2b3c4d"]),
            ("The commit id is 1a2b3c4d (task 9f8e7d6c).", &["1a2b3c4d"]),
            ("Commits 1a2b3c4, 2b3c4d5 and 3c4d5e6 are pushed.", &["1a2b3c4", "2b3c4d5", "3c4d5e6"]),
            ("**Commits:** `1a2b3c4` adds X; `2b3c4d5` fixes Y", &["1a2b3c4", "2b3c4d5"]),
            ("## Commits\n\n- `1a2b3c4` Commit the list\n  9f8e7d6c is its row\n1. 2b3c4d5: Y\n\nNext:\n- 9f8e7d6c", &["1a2b3c4", "2b3c4d5"]),
            ("| Commit | What |\n|---|---|\n| 1a2b3c4 | X |", &["1a2b3c4"]),
            ("| Task | Commit |\n|---|---|\n| 9f8e7d6c | none |", &[]),
            // Another kind of id, whatever else the line says.
            ("I will commit task 9f8e7d6c next. 9f8e7d6 is open.", &[]),
            ("Commit 1a2b3c4 closes it, 9f8e7d6c is next", &["1a2b3c4"]),
            ("Commit 1a2b3c4 (9f8e7d6c)", &["1a2b3c4"]),
            ("Commit 9f8e7d6c. The board row 9f8e7d6c is closed.", &[]),
            // Not an id at all, or part of something longer.
            ("commit 1234567, commit defaced, commit 1a2b3c", &[]),
            ("commit https://example.com/c/1a2b3c4 or 1a2b3c4d-1111-2222", &[]),
            // Maybe elsewhere, or already said to be missing.
            ("Merged on the site as commit 1a2b3c4", &[]),
            ("Commit 1a2b3c4 does not exist.", &[]),
        ];
        for (text, want) in rows {
            assert_eq!(named_commits(text), *want, "{text}");
        }
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let id = ["-c", "user.name=A", "-c", "user.email=a@example.com"];
        let o = Command::new("git")
            .current_dir(dir)
            .args(id)
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "git {args:?}");
        String::from_utf8(o.stdout).unwrap().trim().to_owned()
    }

    /// A repository with two commits in `d`; the newest one's id.
    pub(crate) fn make_repository(d: &Path, words: &str) -> String {
        git(d, &["init", "-q"]);
        git(d, &["commit", "-q", "--allow-empty", "-m", words]);
        git(d, &["commit", "-q", "--allow-empty", "-m", "second"]);
        git(d, &["rev-parse", "HEAD"])
    }

    #[test]
    fn a_commit_is_missing_only_when_no_repository_in_sight_has_it() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |n: &str| {
            let d = tmp.path().join(n);
            std::fs::create_dir(&d).unwrap();
            d
        };
        let (own, other, plain) = (at("own"), at("other"), at("plain"));
        let (mine, theirs) = (make_repository(&own, "one"), make_repository(&other, "two"));
        let shallow = tmp.path().join("shallow");
        let from = format!("file://{}", own.to_string_lossy().replace('\\', "/"));
        let to = shallow.to_string_lossy().into_owned();
        git(tmp.path(), &["clone", "-q", "--depth", "1", &from, &to]);

        let ghost = "0123456789abcdef0123456789abcdef01234567".to_owned();
        let names = |d: &Path| format!("Work in {}.", d.display());
        let gone = tmp.path().join("gone");
        // (why, the text around the ids, the writer's folder, other checkouts, the folder named)
        type Row<'a> = (
            &'a str,
            String,
            Option<&'a Path>,
            Vec<PathBuf>,
            Option<&'a Path>,
        );
        let rows: Vec<Row> = vec![
            (
                "the writer's own repository",
                String::new(),
                Some(&own),
                vec![],
                Some(&own),
            ),
            (
                "a folder the text names",
                names(&own),
                Some(&plain),
                vec![],
                Some(&own),
            ),
            (
                "no repository in sight",
                String::new(),
                Some(&plain),
                vec![own.clone()],
                None,
            ),
            ("no folder at all", String::new(), None, vec![], None),
            (
                "a named folder that is not there",
                names(&gone),
                Some(&own),
                vec![],
                None,
            ),
            (
                "a clone without its history",
                String::new(),
                Some(&shallow),
                vec![],
                None,
            ),
            (
                "a folder on another machine",
                "In ~/work".into(),
                Some(&own),
                vec![],
                None,
            ),
        ];
        for (why, text, dir, known, want) in rows {
            let got = look_up(
                &text,
                dir,
                &known,
                vec![mine[..8].to_owned(), ghost.clone()],
            );
            let want = want.map(|f| Missing {
                commits: vec![ghost.clone()],
                folder: f.to_string_lossy().into_owned(),
            });
            assert_eq!(got, want, "{why}");
        }
        // Another checkout has it: not missing, wherever the writer runs.
        let asked = vec![theirs[..10].to_owned()];
        assert!(look_up("", Some(&own), &[], asked.clone()).is_some());
        assert_eq!(look_up("", Some(&own), &[gone, other], asked), None);
    }
}
