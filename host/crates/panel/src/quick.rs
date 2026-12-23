//! Quick-open: `quick_open {chatId?, query}`.
//!
//! - A query that looks like a path (`~`, a drive, `/`, `./`, `../`, or anything with a slash)
//!   completes the folder it names: the entries whose name starts with the last segment (then
//!   those that contain it), folders first, at most 50.
//! - Any other query ranks the chat's project files: whole names and name starts first, then the
//!   query at a word start, then inside a word, then its letters scattered in order. The index is a
//!   bounded walk of the project folder: it never follows links, skips dot-folders and build noise,
//!   stops at 100,000 names or 3 seconds (the result says when it was partial), and is cached for
//!   60 s for up to 3 projects.

use crate::private::PrivateRoots;
use crate::resolve::to_absolute;
use crate::viewer::{admit, list_dir};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use ts_rs::TS;

pub const MAX_RESULTS: usize = 50;
pub const INDEX_LIMIT: usize = 100_000;
pub const INDEX_DEADLINE: Duration = Duration::from_secs(3);
pub const INDEX_TTL: Duration = Duration::from_secs(60);
const CACHE_PROJECTS: usize = 3;
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "bin",
    "obj",
    "__pycache__",
    "vendor",
];

#[derive(Debug, Clone, Serialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
pub struct QuickItem {
    pub path: String,
    /// Shown text: relative to the project in fuzzy mode, the entry name in path mode.
    pub label: String,
    #[ts(type = "'dir' | 'file' | 'link'")]
    pub kind: &'static str,
    #[ts(type = "number")]
    pub score: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
pub struct QuickResult {
    #[ts(type = "'path' | 'files'")]
    pub mode: &'static str,
    pub items: Vec<QuickItem>,
    pub partial: bool,
}

pub fn looks_like_path(q: &str) -> bool {
    let b = q.as_bytes();
    q.starts_with('~')
        || q.starts_with('.')
        || q.contains('/')
        || q.contains('\\')
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// Path mode: complete the folder the query names.
pub fn complete(
    q: &str,
    home: Option<&Path>,
    folder: Option<&Path>,
    roots: &PrivateRoots,
) -> Result<QuickResult, String> {
    let n = q.replace('/', "\\");
    let (dir_part, prefix) = match n.rfind('\\') {
        Some(i) => (&n[..=i], &n[i + 1..]),
        None if n == "~" => ("~", ""),
        None => (".", n.as_str()),
    };
    let dir = to_absolute(dir_part, home, folder)?;
    let dir = admit(&dir.to_string_lossy(), roots).map_err(|e| e.message())?;
    let (entries, truncated) = list_dir(&dir, roots).map_err(|e| e.message())?;
    let p = prefix.to_lowercase();
    let mut items: Vec<QuickItem> = entries
        .into_iter()
        .filter_map(|e| {
            let name = e.name.to_lowercase();
            let score = if name.starts_with(&p) {
                2
            } else if !p.is_empty() && name.contains(&p) {
                1
            } else {
                return None;
            };
            Some(QuickItem {
                path: dir.join(&e.name).to_string_lossy().into_owned(),
                label: e.name,
                kind: e.kind,
                score: score * 10 + i64::from(e.kind == "dir"),
            })
        })
        .collect();
    items.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    items.truncate(MAX_RESULTS);
    Ok(QuickResult {
        mode: "path",
        items,
        partial: truncated,
    })
}

/// How far apart two tiers of [`fuzzy_score`] are: more than any score inside one tier.
const TIER: i64 = 1_000_000;

/// How closely `q` (lowercase) matches the path `cand`, or None when it does not match at all.
/// Tiers, best first: the file's name, or its name without the extension, is the query; the name
/// starts with it; it starts a word inside the name (after `_`, `-`, `.` or a space, or where
/// lower case turns to upper); it starts a folder name or a word in one; it sits inside the name
/// mid-word; its letters appear in order in the name; in order anywhere in the path. So "ming"
/// puts `ming.rs`, `MingClient.ts` and `useMing.ts` above `timing.rs`, and that above
/// `MemindexSettings.ts`. Within a tier word starts and contiguous runs score higher, and a
/// shorter path wins ties.
pub fn fuzzy_score(q: &str, cand: &str) -> Option<i64> {
    if q.is_empty() {
        return None;
    }
    let orig: Vec<char> = cand.chars().collect();
    // One char for one char, so a position in `low` is the same position in `orig`.
    let low: Vec<char> = orig
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let q: Vec<char> = q.chars().collect();
    let word_start = |i: usize| {
        i == 0
            || matches!(orig[i - 1], '\\' | '/' | '_' | '-' | '.' | ' ')
            || (orig[i - 1].is_lowercase() && orig[i].is_uppercase())
    };
    // Where `q` sits whole inside `low[from..to]`.
    let (hay, needle) = (&low[..], &q[..]);
    let found = move |from: usize, to: usize| {
        (from..(to + 1).saturating_sub(needle.len()))
            .filter(move |&i| hay[i..i + needle.len()] == *needle)
    };
    let run = |from: usize| -> Option<i64> {
        let mut score = 0i64;
        let mut hi = from;
        let mut prev: Option<usize> = None;
        for qc in &q {
            let at = (hi..low.len()).find(|&i| low[i] == *qc)?;
            score += 1;
            if word_start(at) {
                score += 8;
            }
            if prev == Some(at.wrapping_sub(1)) {
                score += 5;
            }
            prev = Some(at);
            hi = at + 1;
        }
        Some(score)
    };
    let name_at = low
        .iter()
        .rposition(|c| matches!(c, '\\' | '/'))
        .map_or(0, |i| i + 1);
    let name = &low[name_at..];
    // The name up to its extension; a leading dot (`.gitignore`) is part of the name.
    let stem_end = name
        .iter()
        .skip(1)
        .position(|&c| c == '.')
        .map_or(name.len(), |p| p + 1);
    let tier = if name == &q[..] || name[..stem_end] == q[..] {
        6
    } else if name.starts_with(&q) {
        5
    } else if found(name_at, low.len()).any(word_start) {
        4
    } else if found(0, name_at).any(word_start) {
        3
    } else if found(name_at, low.len()).next().is_some() {
        2
    } else if run(name_at).is_some() {
        1
    } else if run(0).is_some() {
        0
    } else {
        return None;
    };
    let from = if matches!(tier, 0 | 3) { 0 } else { name_at };
    let s = run(from).unwrap_or(0);
    Some(tier * TIER + s * 10 - orig.len() as i64)
}

struct Index {
    root: PathBuf,
    built: Instant,
    names: Arc<Vec<String>>,
    partial: bool,
}

fn cache() -> &'static Mutex<Vec<Index>> {
    static C: OnceLock<Mutex<Vec<Index>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Vec::new()))
}

/// A bounded walk: relative file paths under `root`, never through links.
pub fn walk(root: &Path, limit: usize, deadline: Duration) -> (Vec<String>, bool) {
    let start = Instant::now();
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        if start.elapsed() > deadline || out.len() >= limit {
            return (out, true);
        }
        let Ok(rd) = std::fs::read_dir(root.join(&rel)) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(meta) = entry.metadata() else { continue };
            if helm_platform::fs::is_link_like(&meta) || name.chars().any(char::is_control) {
                continue;
            }
            let child = rel.join(&name);
            if meta.is_dir() {
                if name.starts_with('.') || SKIP_DIRS.contains(&name.to_lowercase().as_str()) {
                    continue;
                }
                stack.push(child);
            } else if meta.is_file() {
                out.push(child.to_string_lossy().into_owned());
                if out.len() >= limit {
                    return (out, true);
                }
            }
        }
    }
    (out, false)
}

/// A cached listing older than this is read again when a query finds nothing in it: the file
/// asked for may have been made since. A listing that was cut short (a very large folder) is not.
const RECHECK_AFTER: Duration = Duration::from_millis(250);

/// The folder's listing, whether it was cut short, and whether it came from the cache.
fn index_for(root: &Path, rebuild: bool) -> (Arc<Vec<String>>, bool, Option<Duration>) {
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    c.retain(|i| i.built.elapsed() < INDEX_TTL);
    if !rebuild {
        if let Some(i) = c.iter().find(|i| i.root == root) {
            return (i.names.clone(), i.partial, Some(i.built.elapsed()));
        }
    }
    let (names, partial) = walk(root, INDEX_LIMIT, INDEX_DEADLINE);
    let names = Arc::new(names);
    c.retain(|i| i.root != root);
    c.push(Index {
        root: root.to_path_buf(),
        built: Instant::now(),
        names: names.clone(),
        partial,
    });
    while c.len() > CACHE_PROJECTS {
        c.remove(0);
    }
    (names, partial, None)
}

/// Fuzzy mode over the chat's project files.
pub fn fuzzy(
    q: &str,
    folder: &Path,
    roots: &PrivateRoots,
    rebuild: bool,
) -> Result<QuickResult, String> {
    let folder = admit(&folder.to_string_lossy(), roots).map_err(|e| e.message())?;
    let (names, partial, age) = index_for(&folder, rebuild);
    let ql = q.to_lowercase();
    // Nothing in a listing that is not brand new: read the folder again once.
    if age.is_some_and(|a| a >= RECHECK_AFTER)
        && !partial
        && !names.iter().any(|rel| fuzzy_score(&ql, rel).is_some())
    {
        return fuzzy(q, &folder, roots, true);
    }
    let mut items: Vec<QuickItem> = names
        .iter()
        .filter_map(|rel| {
            fuzzy_score(&ql, rel).map(|score| QuickItem {
                path: folder.join(rel).to_string_lossy().into_owned(),
                label: rel.clone(),
                kind: "file",
                score,
            })
        })
        .collect();
    items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.label.cmp(&b.label)));
    items.truncate(MAX_RESULTS);
    Ok(QuickResult {
        mode: "files",
        items,
        partial,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_prefers_name_matches_word_starts_and_runs() {
        let a = fuzzy_score("app", r"src\app.ts").unwrap();
        let b = fuzzy_score("app", r"app\src\main.ts").unwrap();
        assert!(a > b, "a match in the file name beats one in a folder name");
        let c = fuzzy_score("mt", r"src\main_test.rs").unwrap();
        let d = fuzzy_score("mt", r"src\format.rs").unwrap();
        assert!(c > d, "word starts beat mid-word letters");
        assert!(fuzzy_score("xyz", r"src\app.ts").is_none());
        assert!(fuzzy_score("", "a").is_none());
        // Closer matches always lead, whatever the lengths: the whole name, a name start, a word
        // start inside the name, a folder, the letters mid-word, then scattered through the name,
        // then scattered through the path.
        let best_first = [
            r"lib\ming.rs",
            r"src\MingClient.ts",
            r"src\hooks\useMing.ts",
            r"ming\readme.md",
            r"src\timing.rs",
            r"src\settings\MemindexSettingsChanges.ts",
            r"m\i\n\g.txt",
        ];
        let mut ranked = best_first.to_vec();
        ranked.reverse();
        ranked.sort_by_key(|c| std::cmp::Reverse(fuzzy_score("ming", c).unwrap()));
        assert_eq!(ranked, best_first);
    }

    #[test]
    fn the_walk_skips_noise_and_links_and_stops_at_its_limit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules").join("x")).unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join("src").join("a.ts"), "").unwrap();
        std::fs::write(dir.path().join("node_modules").join("x").join("b.js"), "").unwrap();
        std::fs::write(dir.path().join(".git").join("HEAD"), "").unwrap();
        std::fs::write(dir.path().join("README.md"), "").unwrap();
        let (mut names, partial) = walk(dir.path(), 100, INDEX_DEADLINE);
        names.sort();
        assert_eq!(
            names,
            ["README.md", r"src\a.ts"].map(|s| s.replace('\\', std::path::MAIN_SEPARATOR_STR))
        );
        assert!(!partial);
        let (names, partial) = walk(dir.path(), 1, INDEX_DEADLINE);
        assert_eq!(names.len(), 1);
        assert!(partial);
    }

    #[cfg(windows)]
    #[test]
    fn path_queries_complete_the_named_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src").join("components")).unwrap();
        std::fs::write(dir.path().join("src").join("app.ts"), "").unwrap();
        std::fs::write(dir.path().join("src").join("map.ts"), "").unwrap();
        let roots = PrivateRoots::default();
        let r = complete("src/", None, Some(dir.path()), &roots).unwrap();
        let labels: Vec<_> = r.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["components", "app.ts", "map.ts"]);
        let r = complete("./src/ap", None, Some(dir.path()), &roots).unwrap();
        let labels: Vec<_> = r.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(
            labels,
            ["app.ts", "map.ts"],
            "prefix matches first, then contains"
        );
        assert!(complete(r"\\host\share\", None, Some(dir.path()), &roots).is_err());
        assert!(
            looks_like_path("~/x")
                && looks_like_path("C:")
                && looks_like_path("a/b")
                && !looks_like_path("app")
        );
    }

    #[test]
    fn fuzzy_mode_ranks_project_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src").join("app.ts"), "").unwrap();
        std::fs::write(dir.path().join("happy.txt"), "").unwrap();
        let r = fuzzy("app", dir.path(), &PrivateRoots::default(), true).unwrap();
        assert_eq!(
            r.items[0].label,
            format!("src{}app.ts", std::path::MAIN_SEPARATOR)
        );
        assert_eq!(r.items.len(), 2);
        // A file made after the listing was cached is found once a query finds nothing.
        std::thread::sleep(RECHECK_AFTER);
        std::fs::create_dir_all(dir.path().join("pages")).unwrap();
        std::fs::write(dir.path().join("pages").join("other-page.html"), "").unwrap();
        let r = fuzzy("other-page", dir.path(), &PrivateRoots::default(), false).unwrap();
        assert_eq!(r.items.len(), 1, "{:?}", r.items);
    }
}
