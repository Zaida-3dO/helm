//! The example agents, skills and rules Helm offers.
//!
//! The files sit beside this crate in `examples/` and are compiled in. Each is copied into the
//! Everyone layer once, the first time Helm sees it, and is the user's from then on: edit it, replace
//! it or remove it, and it stays that way. A small record in the profile lists what has already
//! been offered, so a removed example does not come back, while an example added by a later
//! version is offered once. A file of the same name that is already there is never overwritten,
//! with one exception: a copy that is still, letter for letter, what an earlier Helm shipped
//! ([`SHIPPED_BEFORE`]) becomes the current text, so nobody is left with instructions for tools
//! that are gone.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io;
use std::path::Path;

/// Agent files: the name (also the file name) and the text.
pub const AGENTS: &[(&str, &str)] = &[
    ("planner", include_str!("../examples/agents/planner.md")),
    (
        "plan-reviewer",
        include_str!("../examples/agents/plan-reviewer.md"),
    ),
    ("coder", include_str!("../examples/agents/coder.md")),
    ("reviewer", include_str!("../examples/agents/reviewer.md")),
    (
        "pr-cleanup",
        include_str!("../examples/agents/pr-cleanup.md"),
    ),
    (
        "smoketester",
        include_str!("../examples/agents/smoketester.md"),
    ),
];

/// Skills: the folder name and the text of its `SKILL.md`.
pub const SKILLS: &[(&str, &str)] = &[
    (
        "orchestrate",
        include_str!("../examples/skills/orchestrate/SKILL.md"),
    ),
    (
        "run-lessons",
        include_str!("../examples/skills/run-lessons/SKILL.md"),
    ),
    (
        "learn-from-pr",
        include_str!("../examples/skills/learn-from-pr/SKILL.md"),
    ),
    // The requests that used to be seeded as top-bar action buttons; the skills layer is their
    // entry now. Each does what its button's message asked.
    (
        "report-progress",
        include_str!("../examples/skills/report-progress/SKILL.md"),
    ),
    (
        "needs-me",
        include_str!("../examples/skills/needs-me/SKILL.md"),
    ),
    (
        "ship-it",
        include_str!("../examples/skills/ship-it/SKILL.md"),
    ),
    (
        "close-session",
        include_str!("../examples/skills/close-session/SKILL.md"),
    ),
    (
        "git-sync",
        include_str!("../examples/skills/git-sync/SKILL.md"),
    ),
];

/// Rules: the name (also the file name) and the text.
pub const RULES: &[(&str, &str)] = &[
    (
        "stage-only-your-own-files",
        include_str!("../examples/rules/stage-only-your-own-files.md"),
    ),
    (
        "keep-secrets-out-of-output",
        include_str!("../examples/rules/keep-secrets-out-of-output.md"),
    ),
    (
        "leave-live-databases-alone",
        include_str!("../examples/rules/leave-live-databases-alone.md"),
    ),
];

/// The texts earlier versions shipped (SHA-256, with `\n` line ends), by path inside a layer. A
/// change to an example adds the hash of the text it replaces.
const SHIPPED_BEFORE: &[(&str, &str)] = &[
    (
        "agents/plan-reviewer.md",
        "ae585191cbcdb8849309a9af045fce24cc1dd05c40334e7fd5633a92fa50a312",
    ),
    (
        "agents/pr-cleanup.md",
        "fb8cc8a8dce8e118f2abd5c4f88992719cda7e086b66095dd464757cba4b13df",
    ),
    (
        "agents/reviewer.md",
        "8ccc82b8630199949f053cf4fbb6071d74ca8615550d08cf9495325c1f565cf6",
    ),
    (
        "agents/smoketester.md",
        "01cb3717ec376ca17a77a02d0252d20c22d1559f6fba8274551164f148746f38",
    ),
];

/// Every example: its path inside a layer and its text.
fn all() -> impl Iterator<Item = (String, &'static str)> {
    let agents = AGENTS.iter().map(|(n, t)| (format!("agents/{n}.md"), *t));
    let skills = SKILLS
        .iter()
        .map(|(n, t)| (format!("skills/{n}/SKILL.md"), *t));
    let rules = RULES.iter().map(|(n, t)| (format!("rules/{n}.md"), *t));
    agents.chain(skills).chain(rules)
}

/// Bring copies nobody edited up to the current text. A removed example stays removed.
fn refresh(root: &Path, before: &[(&str, &str)]) -> io::Result<()> {
    for (rel, text) in all() {
        let path = root.join(&rel);
        let Ok(have) = std::fs::read(&path) else {
            continue;
        };
        if have != text.as_bytes() && is_one_of(before, &rel, &have) {
            helm_core::privfs::write_atomic(&path, text.as_bytes())?;
            crate::launch::forget_rules(root);
        }
    }
    Ok(())
}

/// Whether `bytes` is one of the recorded texts of `rel`, whatever its line ends.
fn is_one_of(before: &[(&str, &str)], rel: &str, bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
    let hash = hex::encode(Sha256::digest(text.as_bytes()));
    before.iter().any(|(r, h)| *r == rel && *h == hash)
}

/// Whether `rel` (a path inside a layer, like `agents/coder.md`) holds exactly the text Helm ships
/// for that example: a copy nobody has changed, which the household's own copy may replace.
pub fn is_shipped(rel: &str, bytes: &[u8]) -> bool {
    all().any(|(r, t)| r == rel && t.as_bytes() == bytes)
}

fn record_path(profile: &Path) -> std::path::PathBuf {
    profile.join("examples-offered.json")
}

fn offered(record: &Value, key: &str) -> BTreeSet<String> {
    record
        .get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Bring the earlier skills and agents folders into the Everyone layer ([`crate::layers::migrate`]),
/// then copy in every example not offered before. Never fails the caller: a problem is logged and
/// the example is tried again next time.
pub fn seed(profile: &Path) {
    crate::layers::migrate(profile);
    if let Err(e) = try_seed(profile) {
        log::warn!("skills: could not offer the example agents and skills: {e}");
    }
}

fn try_seed(profile: &Path) -> io::Result<()> {
    let path = record_path(profile);
    let record: Value = helm_core::privfs::read_capped(&path, 64 * 1024)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| json!({}));
    let root = crate::layers::Layer::Everyone.root(profile);
    let mut agents = offered(&record, "agents");
    let mut skills = offered(&record, "skills");
    let mut rules = offered(&record, "rules");
    let before = (agents.len(), skills.len(), rules.len());
    refresh(&root, SHIPPED_BEFORE)?;

    for (name, text) in AGENTS {
        if agents.contains(*name) {
            continue;
        }
        let dest = crate::agents::agents_dir(&root).join(format!("{name}.md"));
        if !dest.exists() {
            helm_core::privfs::create_private_dir_all(&crate::agents::agents_dir(&root))?;
            helm_core::privfs::write_atomic(&dest, text.as_bytes())?;
        }
        agents.insert((*name).to_owned());
    }
    for (name, text) in SKILLS {
        if skills.contains(*name) {
            continue;
        }
        let dest = crate::skills_dir(&root).join(name);
        if !dest.exists() {
            helm_core::privfs::create_private_dir_all(&dest)?;
            helm_core::privfs::write_atomic(&dest.join("SKILL.md"), text.as_bytes())?;
        }
        skills.insert((*name).to_owned());
    }
    for (name, text) in RULES {
        if rules.contains(*name) {
            continue;
        }
        let dest = crate::rules::rules_dir(&root).join(format!("{name}.md"));
        if !dest.exists() {
            helm_core::privfs::create_private_dir_all(&crate::rules::rules_dir(&root))?;
            helm_core::privfs::write_atomic(&dest, text.as_bytes())?;
            crate::launch::forget_rules(&root);
        }
        rules.insert((*name).to_owned());
    }

    if (agents.len(), skills.len(), rules.len()) != before {
        let body = json!({ "agents": agents, "skills": skills, "rules": rules });
        helm_core::privfs::write_atomic(&path, serde_json::to_vec_pretty(&body)?.as_slice())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unedited_copy_follows_the_shipped_text_and_an_edited_or_removed_one_does_not() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("agents")).unwrap();
        let edited = root.join("agents/coder.md");
        std::fs::write(&edited, "Mine.").unwrap();
        // An earlier text, on disk with Windows line ends.
        let old = root.join("agents/reviewer.md");
        std::fs::write(&old, "Review.\r\nOnce.\r\n").unwrap();
        let hash = hex::encode(Sha256::digest(b"Review.\nOnce.\n"));
        let before = [
            ("agents/reviewer.md", hash.as_str()),
            ("agents/planner.md", hash.as_str()),
        ];
        refresh(root, &before).unwrap();
        let (_, now) = AGENTS.iter().find(|(n, _)| *n == "reviewer").unwrap();
        assert_eq!(std::fs::read_to_string(&old).unwrap(), *now);
        assert_eq!(std::fs::read_to_string(&edited).unwrap(), "Mine.");
        assert!(!root.join("agents/planner.md").exists());
        // Every recorded earlier text belongs to an example that still ships, and is not its
        // current text, which would be written over itself for ever.
        for (rel, hash) in SHIPPED_BEFORE {
            let (_, now) = all().find(|(r, _)| r == rel).expect(rel);
            assert_ne!(*hash, hex::encode(Sha256::digest(now.as_bytes())), "{rel}");
        }
    }
}
