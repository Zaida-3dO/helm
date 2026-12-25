//! The git stand-in against a real git: it refuses worktree commands for repositories on the off
//! list and worktrees outside the folder they go in, and everything else behaves like git.

use helm_worktrees::{links, offlist};
use std::path::Path;
use std::process::{Command, Output};

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git on PATH");
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    git(dir, &["add", "a.txt"]);
    git(dir, &["commit", "-q", "-m", "one"]);
}

/// The stand-in as a command, free of what a chat running these tests has set.
fn stand_in(dir: &Path, real: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_helm-git"));
    c.current_dir(dir)
        .env("HELM_REAL_GIT", real)
        .env_remove("HELM_WORKTREE_OFF_LIST")
        .env_remove("HELM_WORKTREE_ROOT")
        .env_remove("HELM_WORKTREE_ANYWHERE");
    c
}

fn shim(dir: &Path, list: &Path, real: &Path, args: &[&str]) -> Output {
    stand_in(dir, real)
        .env("HELM_WORKTREE_OFF_LIST", list)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn worktree_commands_are_refused_only_in_repositories_that_are_off() {
    let real = helm_worktrees::git::find_git(None).expect("git on PATH");
    let d = tempfile::tempdir().unwrap();
    let (off, on) = (d.path().join("off"), d.path().join("on"));
    repo(&off);
    repo(&on);
    let list = d.path().join("worktrees-off.tsv");
    let line = offlist::Line {
        repo_id: "github.com/o/off".into(),
        path: offlist::plain_canonical(&off),
    };
    offlist::write(&list, &[line]).unwrap();
    let wt = |name: &str| d.path().join(name).to_string_lossy().into_owned();

    // Off: add is refused (status 128, nothing created), through -C as well; reads pass.
    let o = shim(&off, &list, &real, &["worktree", "add", &wt("w1")]);
    assert_eq!(o.status.code(), Some(128));
    assert!(String::from_utf8_lossy(&o.stderr).contains("github.com/o/off"));
    assert!(!d.path().join("w1").exists());
    let o = shim(
        d.path(),
        &list,
        &real,
        &["-C", off.to_str().unwrap(), "worktree", "add", &wt("w1")],
    );
    assert_eq!(o.status.code(), Some(128));
    assert!(shim(&off, &list, &real, &["status", "--short"])
        .status
        .success());
    assert!(shim(&off, &list, &real, &["worktree", "list"])
        .status
        .success());

    // On: the same command goes through to git.
    assert!(shim(
        &on,
        &list,
        &real,
        &["worktree", "add", "-q", "-b", "w2", &wt("w2")]
    )
    .status
    .success());
    assert!(d.path().join("w2").join("a.txt").exists());

    // A linked worktree of an off repository is still that repository.
    git(&off, &["worktree", "add", "-q", "-b", "w3", &wt("w3")]);
    let o = shim(
        &d.path().join("w3"),
        &list,
        &real,
        &["worktree", "add", &wt("w4")],
    );
    assert_eq!(o.status.code(), Some(128));

    // Removal in an off repository: refused while the worktree holds a link, allowed after.
    let shared = d.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    std::fs::write(shared.join("keep.txt"), "k").unwrap();
    links::make_dir_link(&d.path().join("w3").join("node_modules"), &shared).unwrap();
    std::fs::write(off.join(".git/info/exclude"), "node_modules\n").unwrap();
    let o = shim(&off, &list, &real, &["worktree", "remove", &wt("w3")]);
    assert_eq!(o.status.code(), Some(128));
    assert!(String::from_utf8_lossy(&o.stderr).contains("links"));
    assert!(d.path().join("w3").exists());
    std::fs::remove_dir(d.path().join("w3").join("node_modules")).unwrap();
    assert!(shim(&off, &list, &real, &["worktree", "remove", &wt("w3")])
        .status
        .success());
    assert!(shared.join("keep.txt").exists());

    // With an empty list the stand-in is git.
    let none = d.path().join("none.tsv");
    assert!(shim(
        &off,
        &none,
        &real,
        &["worktree", "add", "-q", "-b", "w5", &wt("w5")]
    )
    .status
    .success());
}

#[test]
fn a_worktree_goes_in_the_folder_for_worktrees() {
    let real = helm_worktrees::git::find_git(None).expect("git on PATH");
    let d = tempfile::tempdir().unwrap();
    let base = Path::new(&offlist::plain_canonical(d.path())).to_path_buf();
    let (clone, root, temp) = (base.join("Some_Clone"), base.join("w"), base.join("tmp"));
    repo(&clone);
    std::fs::create_dir(&temp).unwrap();
    let at = |p: &str| base.join(p).to_string_lossy().replace('\\', "/");
    // (branch, folder to add, run from outside with -C, root set, override, temp folder, let through)
    let in_place = at("w/some-clone/a");
    let short = at("w/b");
    let deep = at("w/some-clone/x/c");
    let beside = at("Beside It");
    let helper = at("Some_Clone/.claude/worktrees/h");
    let table: [(&str, &str, bool, bool, bool, &Path, bool); 10] = [
        ("a", &in_place, false, true, false, &temp, true),
        ("b", &short, false, true, false, &temp, false),
        ("c", &deep, false, true, false, &temp, false),
        ("d", "../w/some-clone/d", true, true, false, &temp, true),
        ("e", "../e", true, true, false, &temp, false),
        ("f", &beside, false, true, false, &temp, false),
        ("g", &beside, false, true, true, &temp, true),
        ("h", &helper, false, true, false, &temp, true),
        // A repository in the temp folder is a throwaway one.
        ("i", "../i", false, true, false, &base, true),
        ("j", "../j", false, false, false, &temp, true),
    ];
    for (branch, folder, from_outside, rooted, anywhere, temp, through) in table {
        let mut c = stand_in(if from_outside { &base } else { &clone }, &real);
        for var in ["TMP", "TEMP", "TMPDIR"] {
            c.env(var, temp);
        }
        if rooted {
            c.env("HELM_WORKTREE_ROOT", &root);
        }
        if anywhere {
            c.env("HELM_WORKTREE_ANYWHERE", "1");
        }
        if from_outside {
            c.args(["-C", "Some_Clone"]);
        }
        let o = c
            .args(["worktree", "add", "-q", "-b", branch, folder])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&o.stderr);
        let want = if through { 0 } else { 128 };
        assert_eq!(o.status.code(), Some(want), "{branch}: {said}");
        // The path to use instead keeps the name that was asked for.
        if branch == "f" {
            let right = root.join("some-clone").join("beside-it");
            assert!(said.contains(&*right.to_string_lossy()), "{said}");
            assert!(said.contains("HELM_WORKTREE_ANYWHERE=1 git"), "{said}");
        }
    }
    // Moving one is held to the same place. (folder to move to, let through)
    let (moved, group, outside) = (at("w/some-clone/m"), at("w/some-clone"), at("."));
    let mut from = in_place.clone();
    for (to, through) in [
        (&beside, false),
        (&outside, false),
        (&moved, true),
        // Into a folder that exists it keeps its name, so this is where it already is.
        (&group, true),
    ] {
        let o = stand_in(&clone, &real)
            .env("TMP", &temp)
            .env("TEMP", &temp)
            .env("TMPDIR", &temp)
            .env("HELM_WORKTREE_ROOT", &root)
            .args(["worktree", "move", &from, to])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&o.stderr);
        assert_eq!(
            said.contains("Git worktrees go in"),
            !through,
            "{to}: {said}"
        );
        if to == &moved {
            assert!(o.status.success(), "{said}");
            from = moved.clone();
        }
        assert!(Path::new(&from).is_dir(), "{to}: {said}");
    }
}
