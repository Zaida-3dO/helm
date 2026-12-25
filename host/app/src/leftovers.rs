//! Clearing the empty folders that background helpers used to leave behind: they made a new folder
//! in the temp folder for every run, Claude Code made a project folder for each of those, and both
//! stayed. Helpers now all run in one folder, so this finds nothing once it has been through.
//!
//! Only names of exactly the shape Helm's helpers made are looked at, and only empty folders are
//! removed: no file is ever deleted and nothing is walked.

use std::path::Path;

/// What the helpers' folder names started with; six letters or digits followed.
const PREFIXES: [&str; 2] = ["helm-title-", "helm-usage-"];

/// Clear both places. It reads two folder listings, so it belongs on a thread of its own.
pub fn clear() {
    let temp = std::env::temp_dir();
    let mut removed = clear_in(&temp, "");
    if let Some(claude) = helm_mcp::server_change::claude_config_dir() {
        removed += clear_in(&claude.join("projects"), &project_prefix(&temp));
    }
    if removed > 0 {
        log::info!("removed {removed} empty folders that background helpers had left");
    }
}

/// How Claude Code's project folder for a folder in `temp` begins: the full path with everything
/// but letters and digits written as `-`, up to the folder's own name.
fn project_prefix(temp: &Path) -> String {
    let full = std::fs::canonicalize(temp).unwrap_or_else(|_| temp.to_path_buf());
    let full = full.to_string_lossy();
    let full = full.strip_prefix(r"\\?\").unwrap_or(&full);
    let mut out: String = full
        .trim_end_matches(['/', '\\'])
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    out.push('-');
    out
}

/// Remove the helpers' empty folders in `dir`, whose names begin with `before`. A project folder
/// holds an empty `memory` folder, which goes first. How many folders went.
fn clear_in(dir: &Path, before: &str) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let helpers = |name: &str| {
        name.strip_prefix(before).is_some_and(|name| {
            PREFIXES.iter().any(|p| {
                name.strip_prefix(p)
                    .is_some_and(|r| r.len() == 6 && r.bytes().all(|b| b.is_ascii_alphanumeric()))
            })
        })
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(helpers))
        .filter(|e| {
            // Both refuse a folder that holds anything.
            let _ = std::fs::remove_dir(e.path().join("memory"));
            std::fs::remove_dir(e.path()).is_ok()
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_helpers_empty_folders_are_removed() {
        let dir = std::env::temp_dir().join(format!("helm-leftovers-{}", std::process::id()));
        let before = "C--Temp-";
        // (name, what it holds, whether it goes); a name ending in `/` is a folder.
        let table: [(&str, &[&str], bool); 11] = [
            ("C--Temp-helm-title-a1B2c3", &[], true),
            ("C--Temp-helm-usage-Zz0099", &["memory/"], true),
            ("C--Temp-helm-title-file01", &["notes.txt"], false),
            (
                "C--Temp-helm-title-kept01",
                &["memory/", "memory/a.md"],
                false,
            ),
            ("C--Temp-helm-title-deep01", &["other/"], false),
            ("C--Temp-helm-titles-a1B2c3", &[], false),
            ("C--Temp-helm-title-a1B2c", &[], false),
            ("C--Temp-helm-title-a1B2c3d", &[], false),
            ("C--Temp-helm-title-a1-2c3", &[], false),
            ("C--Temp-helm-helper", &[], false),
            ("D--Temp-helm-title-a1B2c3", &[], false),
        ];
        for (name, holds, _) in table {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            for h in holds {
                let path = dir.join(name).join(h);
                if h.ends_with('/') {
                    std::fs::create_dir(path).unwrap();
                } else {
                    std::fs::write(path, "x").unwrap();
                }
            }
        }
        // A file with a matching name is not a folder.
        std::fs::write(dir.join("C--Temp-helm-title-aFile1"), "").unwrap();

        assert_eq!(clear_in(&dir, before), 2);
        for (name, holds, goes) in table {
            assert_eq!(dir.join(name).exists(), !goes, "{name}");
            for h in holds.iter().filter(|_| !goes) {
                assert!(dir.join(name).join(h).exists(), "{name}/{h}");
            }
        }
        assert!(dir.join("C--Temp-helm-title-aFile1").exists());
        assert_eq!(clear_in(&dir, before), 0);
        std::fs::remove_dir_all(&dir).unwrap();

        let temp = Path::new(if cfg!(windows) {
            r"Z:\Some User\Temp\"
        } else {
            "/Some User/Temp/"
        });
        let want = if cfg!(windows) {
            "Z--Some-User-Temp-"
        } else {
            "-Some-User-Temp-"
        };
        assert_eq!(project_prefix(temp), want);
    }
}
