//! A small `pre-push` hook that keeps agents from pushing to a repository's protected branches.
//!
//! Git runs the hook for every push from the clone and from all of its worktrees, whichever
//! program started git. It refuses only when git runs in an agent's shell, which Claude Code marks
//! with `CLAUDECODE`: a push the user makes in a terminal or an editor passes. An agent the user
//! asked to push says so on that one command (`HELM_ALLOW_PUSH=1 git push ...`). It is a guard
//! against accidents, not a lock: `--no-verify`, a merge on the website or through its API are not
//! stopped.
//!
//! The file carries a marker line. Helm writes, rewrites and removes only a file with that line;
//! a repository with a `pre-push` of its own, or with `core.hooksPath` set, is left as it is.

use crate::config::is_clone_root;
use crate::git::Git;
use std::path::{Path, PathBuf};

const MARKER: &str = "# Installed by Helm: Settings, Runtime, Repositories.";

/// What stands in a clone's `pre-push` place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guard {
    On,
    Off,
    /// There is no clone in the folder (any more), so nothing to guard.
    NoClone,
    /// The clone's hooks are its owner's, so the guard cannot be put there; why, for a person.
    Theirs(&'static str),
}

const OWN_HOOK: &str = "It has a pre-push hook of its own, which Helm leaves alone.";
const OWN_FOLDER: &str = "Its git hooks are kept in another folder (core.hooksPath).";

fn file(clone: &Path) -> PathBuf {
    clone.join(".git").join("hooks").join("pre-push")
}

/// The script that guards `branches`. A name that cannot be quoted safely is left out.
fn script(branches: &[String]) -> String {
    let refs: Vec<String> = branches
        .iter()
        .filter(|b| !b.is_empty() && !b.contains(|c: char| c == '\'' || c.is_control()))
        .map(|b| format!("'refs/heads/{b}'"))
        .collect();
    format!(
        r#"#!/bin/sh
{MARKER}
# An agent's push to a protected branch is refused; your own pushes pass. Switch it off there, or
# delete this file: nothing else needs it.
[ -n "$CLAUDECODE" ] && [ "$HELM_ALLOW_PUSH" != 1 ] || exit 0
while read -r _ _ ref _; do
  case "$ref" in
    {})
      echo "Helm: agents do not push to ${{ref#refs/heads/}} here. Push a branch of your own and open a pull request." >&2
      echo "If the user asked for this push, run it again with HELM_ALLOW_PUSH=1 in front (in PowerShell: \$env:HELM_ALLOW_PUSH=1; git push ...)." >&2
      exit 1 ;;
  esac
done
exit 0
"#,
        refs.join("|")
    )
}

/// What the clone has now, from its hook file alone.
pub fn guard(clone: &Path) -> Guard {
    if !is_clone_root(clone) {
        return Guard::NoClone;
    }
    match std::fs::read(file(clone)) {
        Ok(b) if String::from_utf8_lossy(&b).contains(MARKER) => Guard::On,
        Ok(_) => Guard::Theirs(OWN_HOOK),
        Err(_) => Guard::Off,
    }
}

/// Put the guard for `branches` in the clone, or bring it up to date.
pub fn install(git: &Git, clone: &Path, branches: &[String]) -> std::io::Result<Guard> {
    let have = guard(clone);
    if matches!(have, Guard::Theirs(_) | Guard::NoClone) {
        return Ok(have);
    }
    if git
        .run(clone, &["config", "--get", "core.hooksPath"])
        .is_some_and(|o| o.ok() && !o.text().is_empty())
    {
        remove(clone)?;
        return Ok(Guard::Theirs(OWN_FOLDER));
    }
    let (path, text) = (file(clone), script(branches));
    if std::fs::read(&path).is_ok_and(|b| b == text.as_bytes()) {
        return Ok(Guard::On);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(Guard::On)
}

/// Take the guard out of the clone. Any other hook stays. Whether there was one.
pub fn remove(clone: &Path) -> std::io::Result<bool> {
    if guard(clone) != Guard::On {
        return Ok(false);
    }
    std::fs::remove_file(file(clone))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Run git in `dir` with the two variables the hook reads set as given.
    fn push(git: &Git, dir: &Path, agent: bool, allow: bool, refspec: &str) -> (bool, String) {
        let mut c = Command::new(git.exe());
        c.current_dir(dir).args(["push", "origin", refspec]);
        c.env_remove("CLAUDECODE").env_remove("HELM_ALLOW_PUSH");
        if agent {
            c.env("CLAUDECODE", "1");
        }
        if allow {
            c.env("HELM_ALLOW_PUSH", "1");
        }
        let o = c.output().unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    }

    #[test]
    fn an_agents_push_to_a_protected_branch_is_refused_and_a_users_own_hook_is_kept() {
        let git = Git::locate().expect("git on PATH");
        let d = tempfile::tempdir().unwrap();
        let (remote, clone, tree) = (
            d.path().join("remote"),
            d.path().join("clone"),
            d.path().join("tree"),
        );
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&clone).unwrap();
        let run = |dir: &Path, args: &[&str]| {
            let o = git.run(dir, args).unwrap();
            assert!(o.ok(), "git {args:?}: {}", o.stderr);
        };
        run(&remote, &["init", "-q", "--bare"]);
        run(&clone, &["init", "-q", "-b", "main"]);
        run(&clone, &["config", "user.name", "Ana"]);
        run(&clone, &["config", "user.email", "ana@example.com"]);
        run(
            &clone,
            &["remote", "add", "origin", &remote.to_string_lossy()],
        );
        run(&clone, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let tree_path = tree.to_string_lossy().into_owned();
        run(&clone, &["worktree", "add", "-q", "-b", "work", &tree_path]);

        let bases = ["main".to_owned(), "release/1".to_owned(), "a'b".to_owned()];
        // Nothing is made where a clone used to be: git could not clone there again.
        let gone = d.path().join("gone");
        assert_eq!(install(&git, &gone, &bases).unwrap(), Guard::NoClone);
        assert!(!gone.exists());
        assert_eq!(guard(&clone), Guard::Off);
        assert_eq!(install(&git, &clone, &bases).unwrap(), Guard::On);
        assert_eq!(guard(&clone), Guard::On);

        // (folder, an agent's shell, allowed on the command, what is pushed, whether it goes out)
        for (dir, agent, allow, refspec, goes) in [
            (&clone, true, false, "main", false),
            (&tree, true, false, "HEAD:refs/heads/release/1", false),
            (&tree, true, false, "work", true),
            (&tree, true, false, "HEAD:refs/heads/main-2", true),
            (&clone, true, true, "main", true),
            (&clone, false, false, "HEAD:refs/heads/release/1", true),
        ] {
            let (went, said) = push(&git, dir, agent, allow, refspec);
            assert_eq!(went, goes, "{refspec} agent {agent} allow {allow}: {said}");
            for how in [
                "with HELM_ALLOW_PUSH=1 in front",
                "$env:HELM_ALLOW_PUSH=1; git push",
            ] {
                assert_eq!(said.contains(how), !goes, "{said}");
            }
        }

        // Brought up to date in place, then taken out.
        install(&git, &clone, &["trunk".to_owned()]).unwrap();
        run(&clone, &["commit", "-q", "--allow-empty", "-m", "two"]);
        assert!(push(&git, &clone, true, false, "main").0);
        assert!(remove(&clone).unwrap());
        assert!(!remove(&clone).unwrap());
        assert_eq!(guard(&clone), Guard::Off);

        // The owner's own hook, or hooks kept elsewhere, are never touched.
        std::fs::write(file(&clone), "#!/bin/sh\nexit 0\n").unwrap();
        assert_eq!(
            install(&git, &clone, &bases).unwrap(),
            Guard::Theirs(OWN_HOOK)
        );
        assert!(!remove(&clone).unwrap());
        assert_eq!(
            std::fs::read_to_string(file(&clone)).unwrap(),
            "#!/bin/sh\nexit 0\n"
        );
        std::fs::remove_file(file(&clone)).unwrap();
        run(&clone, &["config", "core.hooksPath", "my-hooks"]);
        assert_eq!(
            install(&git, &clone, &bases).unwrap(),
            Guard::Theirs(OWN_FOLDER)
        );
        assert!(!file(&clone).exists());
    }
}
