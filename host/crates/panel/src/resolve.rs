//! Clickable paths: turn a path an agent wrote in
//! a reply into a file the viewer can open.
//!
//! Accepted forms: `~` and `~/…` (the user's home folder), `X:\…` / `X:/…`, Git Bash's `/c/…`,
//! and relative paths (`name.ext`, `./x`, `../x`, `dir/file.ext`). A relative path is looked for in
//! the chat's project folder first. Failing that, wherever the chat has been: the paths named in the
//! same message (`hints`), then the paths the chat has named or used (`places`), then the folders
//! above all of those. The first of these steps with a hit answers: one match opens, several are
//! offered. The drive letter's colon is part of the path; line suffixes were split off by the renderer. `.` and
//! `..` are resolved lexically, then the result goes through the full read gate (lexical check, no
//! links along the path, private roots) before its existence is checked, so a missing file is
//! explained rather than silently ignored.

use crate::private::PrivateRoots;
use crate::viewer::{admit, ReadError};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const MAX_INPUT: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    File(PathBuf),
    Dir(PathBuf),
    /// Several places hold a relative path, so the user picks.
    Choice(Vec<PathBuf>),
}

/// The most matches offered for one relative path.
const MAX_CHOICES: usize = 20;

/// Lexically joins `rel` onto `base`, resolving `.` and `..` (never above the drive or root).
fn join_lexically(base: &Path, rel: &str) -> PathBuf {
    let base_s = base.to_string_lossy().replace('/', "\\");
    let mut parts: Vec<String> = base_s.split('\\').map(str::to_owned).collect();
    let root = parts.remove(0);
    parts.retain(|p| !p.is_empty());
    for seg in rel.replace('/', "\\").split('\\') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s.to_owned()),
        }
    }
    let mut out = format!("{root}\\");
    out.push_str(&parts.join("\\"));
    PathBuf::from(out)
}

/// Turns the written form into an absolute path, without touching the disk. `home` is the user's
/// profile folder and `folder` the chat's project folder (either may be unknown).
pub fn to_absolute(
    raw: &str,
    home: Option<&Path>,
    folder: Option<&Path>,
) -> Result<PathBuf, String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > MAX_INPUT || s.chars().any(|c| c.is_control()) {
        return Err("This is not a file path Helm can open.".into());
    }
    let n = s.replace('/', "\\");
    if n.starts_with("\\\\") || n.starts_with("\\??\\") {
        return Err(crate::pathgate::PathRefusal::Share.message().into());
    }
    let b = n.as_bytes();
    // `X:\…`: already absolute; normalise `.`/`..` lexically.
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
        return Ok(join_lexically(Path::new(&n[..3]), &n[3..]));
    }
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Err(crate::pathgate::PathRefusal::NotAbsolute.message().into());
    }
    if n == "~" || n.starts_with("~\\") {
        let home = home.ok_or("Your home folder is not known.")?;
        return Ok(join_lexically(home, n.trim_start_matches('~')));
    }
    // Git Bash: `/c/data/x` is `C:\data\x`.
    if b.len() >= 3 && b[0] == b'\\' && b[1].is_ascii_alphabetic() && b[2] == b'\\' {
        let drive = format!("{}:\\", (b[1] as char).to_ascii_uppercase());
        return Ok(join_lexically(Path::new(&drive), &n[3..]));
    }
    if n.starts_with('\\') {
        return Err("Paths starting with / name no drive, so Helm cannot open them.".into());
    }
    let folder = folder.ok_or("This chat has no project folder to resolve the path against.")?;
    Ok(join_lexically(folder, &n))
}

/// A written path is relative when it names no drive and no `~` and does not start at a root.
fn is_relative(raw: &str) -> bool {
    let s = raw.trim();
    !s.starts_with(['/', '\\', '~']) && s.as_bytes().get(1) != Some(&b':')
}

/// What stands at a candidate path, if the gate lets it through and it exists.
fn existing(candidate: &str, home: Option<&Path>, roots: &PrivateRoots) -> Option<Resolved> {
    let abs = to_absolute(candidate, home, None).ok()?;
    let path = admit(&abs.to_string_lossy(), roots).ok()?;
    let m = std::fs::symlink_metadata(&path).ok()?;
    Some(if m.is_dir() {
        Resolved::Dir(path)
    } else {
        Resolved::File(path)
    })
}

/// One step of the search: what exists among `candidates`, each spelling tried once.
fn found_among(
    candidates: impl Iterator<Item = String>,
    home: Option<&Path>,
    roots: &PrivateRoots,
) -> Option<Resolved> {
    let mut tried = HashSet::new();
    let mut found: Vec<Resolved> = Vec::new();
    for c in candidates {
        let Ok(abs) = to_absolute(&c, home, None) else {
            continue;
        };
        let abs = abs.to_string_lossy().into_owned();
        if !tried.insert(abs.to_lowercase()) {
            continue;
        }
        if let Some(hit) = existing(&abs, home, roots) {
            found.push(hit);
            if found.len() == MAX_CHOICES {
                break;
            }
        }
    }
    if found.len() < 2 {
        return found.pop();
    }
    Some(Resolved::Choice(
        found
            .into_iter()
            .filter_map(|r| match r {
                Resolved::File(p) | Resolved::Dir(p) => Some(p),
                Resolved::Choice(_) => None,
            })
            .collect(),
    ))
}

/// Looks for the relative `raw` where the chat has been (see the module notes).
fn search(
    raw: &str,
    home: Option<&Path>,
    hints: &[String],
    places: &[String],
    roots: &PrivateRoots,
) -> Option<Resolved> {
    let rel = raw.trim().replace('/', "\\");
    let rel = rel.trim_start_matches(".\\");
    // A known path that already ends the way the written one does is the file itself.
    let tail = (!rel.split('\\').any(|s| s == "..")).then(|| format!("\\{}", rel.to_lowercase()));
    let near = |p: &String| {
        let p = p.replace('/', "\\");
        let p = p.trim_end_matches('\\');
        let mut out = Vec::new();
        if tail
            .as_ref()
            .is_some_and(|t| p.to_lowercase().ends_with(t.as_str()))
        {
            out.push(p.to_owned());
        }
        out.push(format!("{p}\\{rel}"));
        if let Some((parent, _)) = p.rsplit_once('\\') {
            out.push(format!("{parent}\\{rel}"));
        }
        out
    };
    let above = |p: &String| {
        let p = p.replace('/', "\\");
        let mut parts: Vec<&str> = p.split('\\').filter(|s| !s.is_empty()).collect();
        let mut out = Vec::new();
        parts.pop();
        // Never the drive itself: a name found there says nothing about this chat.
        while parts.len() > 2 {
            parts.pop();
            out.push(format!("{}\\{rel}", parts.join("\\")));
        }
        out
    };
    found_among(hints.iter().flat_map(near), home, roots)
        .or_else(|| found_among(places.iter().flat_map(near), home, roots))
        .or_else(|| found_among(hints.iter().chain(places).flat_map(above), home, roots))
}

/// The words for a relative path found nowhere: what was asked for and where Helm looked.
fn looked_in(raw: &str, folder: Option<&Path>, known: &[&String]) -> String {
    let mut dirs: Vec<String> = Vec::new();
    let chat = folder.map(|f| f.to_string_lossy().replace('/', "\\"));
    let used = known.iter().map(|p| {
        let p = p.replace('/', "\\");
        // A path that names a file stands for its folder.
        match p.rsplit_once('\\') {
            Some((parent, name)) if name.contains('.') => parent.to_owned(),
            _ => p,
        }
    });
    for d in chat.into_iter().chain(used) {
        if !dirs.iter().any(|o| o.eq_ignore_ascii_case(&d)) {
            dirs.push(d);
        }
    }
    let more = dirs.len().saturating_sub(3);
    dirs.truncate(3);
    let rest = match more {
        0 => String::new(),
        n => format!(" and {n} other folders this chat has used"),
    };
    format!(
        "Not found: {}. Looked in {}{rest}.",
        raw.trim(),
        dirs.join(", ")
    )
}

/// Resolves and checks a written path. `hints` are the absolute paths named in the same message and
/// `places` gives those the chat has named or used, newest first; both matter only to a relative
/// path its own folder does not hold. A candidate the gate refuses (a share, a device path) is
/// skipped. Errors are sentences for the user.
pub fn resolve(
    raw: &str,
    home: Option<&Path>,
    folder: Option<&Path>,
    hints: &[String],
    places: impl FnOnce() -> Vec<String>,
    roots: &PrivateRoots,
) -> Result<Resolved, String> {
    if is_relative(raw) {
        if folder.is_some() {
            let abs = to_absolute(raw, home, folder)?;
            match admit(&abs.to_string_lossy(), roots) {
                Ok(path) => match std::fs::symlink_metadata(&path) {
                    Ok(m) if m.is_dir() => return Ok(Resolved::Dir(path)),
                    Ok(_) => return Ok(Resolved::File(path)),
                    Err(_) => {}
                },
                Err(ReadError::NotFound) => {}
                Err(other) => return Err(other.message()),
            }
        }
        let places = places();
        if let Some(found) = search(raw, home, hints, &places, roots) {
            return Ok(found);
        }
        let known: Vec<&String> = hints.iter().chain(&places).collect();
        if folder.is_some() || !known.is_empty() {
            return Err(looked_in(raw, folder, &known));
        }
    }
    let abs = to_absolute(raw, home, folder)?;
    let shown = abs.to_string_lossy().into_owned();
    let path = admit(&shown, roots).map_err(|e| match e {
        ReadError::NotFound => format!("Not found: {shown}"),
        other => other.message(),
    })?;
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.is_dir() => Ok(Resolved::Dir(path)),
        Ok(_) => Ok(Resolved::File(path)),
        Err(_) => Err(format!("Not found: {shown}")),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn written_forms_become_absolute_paths_without_touching_the_disk() {
        let home = Path::new(r"C:\home\someone");
        let folder = Path::new(r"D:\work\proj");
        let abs = |s: &str| to_absolute(s, Some(home), Some(folder));
        assert_eq!(abs("~").unwrap(), PathBuf::from(r"C:\home\someone"));
        assert_eq!(
            abs("~/notes/a.md").unwrap(),
            PathBuf::from(r"C:\home\someone\notes\a.md")
        );
        assert_eq!(abs("C:/x/../y/z.ts").unwrap(), PathBuf::from(r"C:\y\z.ts"));
        assert_eq!(abs(r"C:\x\y.ts").unwrap(), PathBuf::from(r"C:\x\y.ts"));
        assert_eq!(
            abs("/c/data/x.txt").unwrap(),
            PathBuf::from(r"C:\data\x.txt")
        );
        assert_eq!(
            abs("src/app.ts").unwrap(),
            PathBuf::from(r"D:\work\proj\src\app.ts")
        );
        assert_eq!(
            abs("./src/app.ts").unwrap(),
            PathBuf::from(r"D:\work\proj\src\app.ts")
        );
        assert_eq!(
            abs("../other/x.rs").unwrap(),
            PathBuf::from(r"D:\work\other\x.rs")
        );
        assert_eq!(
            abs("../../../../x").unwrap(),
            PathBuf::from(r"D:\x"),
            "never above the drive"
        );
    }

    #[test]
    fn shares_device_paths_and_incomplete_forms_are_refused_before_anything_else() {
        let home = Path::new(r"C:\home\someone");
        for s in [
            r"\\host\share\x",
            "//host/share/x",
            r"\\?\C:\x",
            r"\??\C:\x",
            "C:x",
            "/rooted",
            "",
            "a\u{7}b",
        ] {
            assert!(to_absolute(s, Some(home), Some(home)).is_err(), "{s:?}");
        }
        assert!(
            to_absolute("src/a.ts", Some(home), None).is_err(),
            "no folder for a relative path"
        );
        assert!(to_absolute("~/a", None, None).is_err(), "no home for ~");
    }

    #[test]
    fn resolution_checks_the_gate_private_roots_and_existence() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src").join("a.ts"), "x").unwrap();
        std::fs::create_dir_all(dir.path().join("Helm")).unwrap();
        std::fs::write(dir.path().join("Helm").join("db"), "x").unwrap();
        let roots = PrivateRoots::new(&[dir.path().join("Helm")]);
        let f = Some(dir.path());
        assert_eq!(
            resolve("src/a.ts", None, f, &[], Vec::new, &roots).unwrap(),
            Resolved::File(dir.path().join("src").join("a.ts"))
        );
        assert_eq!(
            resolve("./src", None, f, &[], Vec::new, &roots).unwrap(),
            Resolved::Dir(dir.path().join("src"))
        );
        let missing = resolve("src/nope.ts", None, f, &[], Vec::new, &roots).unwrap_err();
        assert!(missing.starts_with("Not found: "), "{missing}");
        assert_eq!(
            resolve("Helm/db", None, f, &[], Vec::new, &roots).unwrap_err(),
            crate::viewer::PRIVATE_MESSAGE
        );
        assert!(resolve("src/NUL", None, f, &[], Vec::new, &roots).is_err());
    }

    #[test]
    fn a_relative_path_is_looked_for_in_the_chat_folder_then_where_the_chat_has_been() {
        let dir = tempfile::tempdir().unwrap();
        let at = |p: &str| dir.path().join(p.replace('/', "\\"));
        let text = |p: &str| at(p).to_string_lossy().into_owned();
        for f in [
            "chat/both.ts",
            "work/index.html",
            "work/data/fixes.md",
            "named/income.ts",
            "named/both.ts",
            "tree/ui/src/links.ts",
            "one/twin.md",
            "two/twin.md",
        ] {
            std::fs::create_dir_all(at(f).parent().unwrap()).unwrap();
            std::fs::write(at(f), "x").unwrap();
        }
        let roots = PrivateRoots::new(&[]);
        let f = at("chat");
        let file = |p: &str| Resolved::File(at(p));
        let hints = [text("named")];
        let places = [
            text("work/data/fixes.md"),
            text("tree/ui/src/links.ts"),
            text("one"),
            text("two/twin.md"),
        ];
        for (raw, want) in [
            // The chat's own folder wins over everywhere else.
            ("both.ts", file("chat/both.ts")),
            ("income.ts", file("named/income.ts")),
            // Beside a file the chat named, and one folder above it.
            ("fixes.md", file("work/data/fixes.md")),
            ("index.html", file("work/index.html")),
            ("./data/fixes.md", file("work/data/fixes.md")),
            // The end of a known path, and a path from the root of another checkout.
            ("src/links.ts", file("tree/ui/src/links.ts")),
            ("ui/src/links.ts", file("tree/ui/src/links.ts")),
            (
                "twin.md",
                Resolved::Choice(vec![at("one/twin.md"), at("two/twin.md")]),
            ),
        ] {
            let got = resolve(raw, None, Some(&f), &hints, || places.to_vec(), &roots);
            assert_eq!(got.unwrap(), want, "{raw}");
        }

        // Found nowhere: the name and where Helm looked, the chat's folder first.
        let missing = resolve(
            "gone.ts",
            None,
            Some(&f),
            &hints,
            || places.to_vec(),
            &roots,
        )
        .unwrap_err();
        assert!(
            missing.starts_with(&format!("Not found: gone.ts. Looked in {}, ", text("chat"))),
            "{missing}"
        );
        assert!(
            missing.ends_with("other folders this chat has used."),
            "{missing}"
        );

        // A hint the gate refuses is skipped, and a chat with no folder still finds by name.
        let with_share = [r"\\host\share".to_string(), text("named")];
        assert_eq!(
            resolve("income.ts", None, None, &with_share, Vec::new, &roots).unwrap(),
            file("named/income.ts")
        );
        assert!(resolve("gone.ts", None, None, &[], Vec::new, &roots).is_err());
    }
}
