//! The Claude model catalogue.
//!
//! The list comes from the worker's `get_state` answer (the CLI's `initialize` response, no
//! inference request) and is cached in `<profile>/catalogue/claude.json`. With nothing cached,
//! the fallback aliases apply. Efforts are low to max, and new chats default to `xhigh`.

use crate::types::{CatalogueSource, Harness, ModelCatalogue, ModelInfo, SkillInfo};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
pub const DEFAULT_EFFORT: &str = "xhigh";
const CACHE_MAX: u64 = 256 * 1024;

pub fn is_effort(s: &str) -> bool {
    EFFORTS.contains(&s)
}

fn cache_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("catalogue").join("claude.json")
}

fn fallback_models() -> Vec<ModelInfo> {
    [
        (
            "default",
            "Default",
            "The model Claude Code picks by default",
        ),
        ("opus", "Opus", "Most capable"),
        (
            "opus[1m]",
            "Opus (1M context)",
            "Most capable, long context",
        ),
        ("fable", "Fable", "For the hardest problems"),
        ("sonnet", "Sonnet", "Fast and capable"),
        (
            "sonnet[1m]",
            "Sonnet (1M context)",
            "Fast and capable, long context",
        ),
        ("haiku", "Haiku", "Fastest"),
    ]
    .into_iter()
    .map(|(id, name, description)| ModelInfo {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        best_for: String::new(),
        resolves_to: String::new(),
    })
    .collect()
}

fn catalogue(models: Vec<ModelInfo>, source: CatalogueSource) -> ModelCatalogue {
    ModelCatalogue {
        harness: Harness::Claude,
        models,
        efforts: EFFORTS.iter().map(|s| s.to_string()).collect(),
        default_effort: DEFAULT_EFFORT.into(),
        source,
        local: Vec::new(),
        off_servers: Vec::new(),
        images: Vec::new(),
        default_model: None,
        last_efforts: Default::default(),
    }
}

// ---- Versions and "best for" lines ----
//
// The CLI lists models by alias ("opus", "sonnet[1m]") with names that carry no version, so the
// picker could not say which Opus a row is. Helm keeps a table of each family's current version,
// and corrects it from what Claude Code reports: a model's description that starts with the
// family and a version ("Opus 4.5 · ..."), or a full model id ("claude-opus-5-5-...").

/// The model families Helm knows, as the CLI's aliases write them.
const FAMILIES: [&str; 4] = ["opus", "sonnet", "fable", "haiku"];

/// The current version of each family, until Claude Code reports a newer one.
const BUILT_IN_VERSIONS: [(&str, &str); 4] = [
    ("opus", "5.5"),
    ("sonnet", "5.5"),
    ("fable", "5.1"),
    ("haiku", "4.5"),
];

const VERSIONS_MAX: u64 = 16 * 1024;
/// The line for the `[1m]` (long context) form of any family.
const LONG_CONTEXT_BEST_FOR: &str = "Best for very long chats and big codebases";
const DEFAULT_BEST_FOR: &str = "Whichever model Claude Code picks for you";
const FALLBACK_BEST_FOR: &str = "A Claude model";
/// The longest "best for" line, in characters.
const BEST_FOR_MAX: usize = 80;

fn versions_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("catalogue").join("versions.json")
}

/// What Claude Code last reported for each family, by family alias.
fn learned_versions(profile_dir: &Path) -> BTreeMap<String, String> {
    helm_core::privfs::read_capped(&versions_path(profile_dir), VERSIONS_MAX)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// A version as people write it: digits and dots, starting and ending with a digit ("5.5").
fn is_version(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 8
        && s.starts_with(|c: char| c.is_ascii_digit())
        && s.ends_with(|c: char| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// The family of a model id: a plain alias (`opus`, `sonnet[1m]`) or a full id naming one
/// (`claude-opus-5-5-20260101`). `default` and the other aliases name no single family.
fn family_of(id: &str) -> Option<&'static str> {
    let id = id.trim().to_ascii_lowercase();
    let id = id.strip_suffix("[1m]").unwrap_or(&id);
    id.split('-')
        .find_map(|t| FAMILIES.iter().find(|f| **f == t).copied())
}

/// The family and version a full model id names: "claude-opus-5-5-20260101" is opus 5.5, and the
/// older "claude-3-5-sonnet-20241022" is sonnet 3.5. A date (eight digits) is not a version.
fn version_from_id(id: &str) -> Option<(&'static str, String)> {
    let id = id.trim().to_ascii_lowercase();
    // A long-context suffix is not part of the version ("claude-opus-5-5[1m]" is 5.5).
    let id = id.strip_suffix("[1m]").unwrap_or(&id);
    let tokens: Vec<&str> = id.split('-').collect();
    let at = tokens.iter().position(|t| FAMILIES.contains(t))?;
    let family = FAMILIES.iter().find(|f| **f == tokens[at]).copied()?;
    let small = |t: &str| (1..=2).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit());
    let after: Vec<&str> = tokens[at + 1..]
        .iter()
        .copied()
        .take(2)
        .take_while(|t| small(t))
        .collect();
    let numbers = if after.is_empty() {
        // The older order puts the version before the family, after "claude".
        let mut before: Vec<&str> = tokens[..at]
            .iter()
            .rev()
            .copied()
            .take_while(|t| small(t))
            .collect();
        before.reverse();
        before
    } else {
        after
    };
    (!numbers.is_empty() && numbers.len() <= 2).then(|| (family, numbers.join(".")))
}

/// The family and version a description starts with ("Opus 4.5 · Most capable ...").
fn version_from_description(desc: &str) -> Option<(&'static str, String)> {
    let mut words = desc.split_whitespace();
    let first = words.next()?.to_ascii_lowercase();
    let family = FAMILIES.iter().find(|f| **f == first).copied()?;
    let version = words.next()?;
    is_version(version).then(|| (family, version.to_owned()))
}

/// Remember the versions a `get_state` answer reports (descriptions that start with a family and
/// a version, and the full id of the model the worker runs), so a model Claude Code moves to a
/// newer version is named for it from the next picker open. Writes only when something changed.
pub fn note_versions(profile_dir: &Path, data: &Value) {
    let mut found: Vec<(&'static str, String)> = data
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|m| m.get("id").and_then(Value::as_str) != Some("default"))
        .filter_map(|m| version_from_description(m.get("description")?.as_str()?))
        .collect();
    if let Some(running) = data.get("model").and_then(Value::as_str) {
        found.extend(version_from_id(running));
    }
    if found.is_empty() {
        return;
    }
    let mut known = learned_versions(profile_dir);
    let before = known.clone();
    for (family, version) in found {
        known.insert(family.to_owned(), version);
    }
    if known == before {
        return;
    }
    let path = versions_path(profile_dir);
    if let (Some(dir), Ok(bytes)) = (path.parent(), serde_json::to_vec(&known)) {
        if helm_core::privfs::create_private_dir_all(dir).is_ok() {
            let _ = helm_core::privfs::write_atomic(&path, &bytes);
        }
    }
}

/// The line shipped for a family: what it is best for, in a few words. They follow Claude Code's
/// own hint for choosing (Fable for the hardest problems, Opus for complex work, Sonnet for most
/// tasks, Haiku for quick questions), so no two say the same thing.
fn family_best_for(family: &str) -> Option<&'static str> {
    match family {
        "fable" => Some("Best for the hardest problems"),
        "opus" => Some("Best for complex, careful work"),
        "sonnet" => Some("Best for everyday coding and writing"),
        "haiku" => Some("Best for quick, simple tasks"),
        _ => None,
    }
}

/// The CLI's own description, cut down to one short line: a leading "Family 1.2 · " is dropped,
/// and a long one stops at a word.
fn line_from_description(desc: &str) -> String {
    let desc = desc.trim();
    let body = match desc.split_once(" · ") {
        Some((head, rest)) if version_from_description(head).is_some() => rest,
        _ => desc,
    };
    let mut out = String::new();
    for word in body.split_whitespace() {
        let next = out.chars().count() + usize::from(!out.is_empty()) + word.chars().count();
        if next > BEST_FOR_MAX {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// The name with its family's version after the first word ("Opus (1M context)" becomes "Opus 5.5
/// (1M context)"). A name that already holds a number, or does not start with the family, stays.
fn versioned_name(name: &str, family: &str, version: &str) -> String {
    // A name that already carries a version is kept. A part in brackets is not a version:
    // "Opus (1M context)" still needs one.
    let bare = name.split('(').next().unwrap_or(name);
    if bare.chars().any(|c| c.is_ascii_digit()) {
        return name.to_owned();
    }
    match name.split_once(' ') {
        Some((first, rest)) if first.eq_ignore_ascii_case(family) => {
            format!("{first} {version} {rest}")
        }
        None if name.eq_ignore_ascii_case(family) => format!("{name} {version}"),
        _ => name.to_owned(),
    }
}

/// A model as the picker lists it: its versioned name and a "best for" line (never empty). The
/// CLI's own list carries neither.
fn decorate(mut m: ModelInfo, learned: &BTreeMap<String, String>) -> ModelInfo {
    let long = m.id.trim().to_ascii_lowercase().ends_with("[1m]");
    let family = family_of(&m.id);
    if let Some(family) = family {
        let version = learned.get(family).map(String::as_str).or_else(|| {
            BUILT_IN_VERSIONS
                .iter()
                .find(|(f, _)| *f == family)
                .map(|(_, v)| *v)
        });
        if let Some(version) = version {
            m.name = versioned_name(&m.name, family, version);
        }
    }
    if m.id == "default" && m.resolves_to.is_empty() {
        // "Use the default model (currently Sonnet 4.5)".
        let lower = m.description.to_ascii_lowercase();
        if let Some((_, after)) = lower.split_once("currently ") {
            m.resolves_to = after
                .split(|c: char| !c.is_ascii_alphabetic())
                .next()
                .and_then(|w| FAMILIES.iter().find(|f| **f == w))
                .map(|f| (*f).to_owned())
                .unwrap_or_default();
        }
    }
    if m.best_for.trim().is_empty() {
        m.best_for = if m.id == "default" {
            DEFAULT_BEST_FOR.to_owned()
        } else if long && family.is_some() {
            LONG_CONTEXT_BEST_FOR.to_owned()
        } else if let Some(line) = family.and_then(family_best_for) {
            line.to_owned()
        } else {
            let line = line_from_description(&m.description);
            if line.is_empty() {
                FALLBACK_BEST_FOR.to_owned()
            } else {
                line
            }
        };
    }
    m
}

fn decorated(profile_dir: &Path, models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    let learned = learned_versions(profile_dir);
    models.into_iter().map(|m| decorate(m, &learned)).collect()
}

/// The cached catalogue, or the fallback list.
pub fn load(profile_dir: &Path) -> ModelCatalogue {
    let cached = helm_core::privfs::read_capped(&cache_path(profile_dir), CACHE_MAX)
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<ModelInfo>>(&b).ok())
        .filter(|m| !m.is_empty());
    match cached {
        Some(models) => catalogue(decorated(profile_dir, models), CatalogueSource::Cache),
        None => catalogue(
            decorated(profile_dir, fallback_models()),
            CatalogueSource::Fallback,
        ),
    }
}

/// Models from a `get_state` answer's `data.models`, if it has any.
pub fn from_get_state(data: &Value) -> Option<Vec<ModelInfo>> {
    let models: Vec<ModelInfo> = data
        .get("models")?
        .as_array()?
        .iter()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?.to_owned();
            Some(ModelInfo {
                name: m
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_owned(),
                description: m
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                best_for: String::new(),
                resolves_to: String::new(),
                id,
            })
        })
        .collect();
    (!models.is_empty()).then_some(models)
}

/// Cache a fresh list from the CLI. Returns the catalogue as the CLI reported it.
pub fn store(profile_dir: &Path, models: Vec<ModelInfo>) -> std::io::Result<ModelCatalogue> {
    let path = cache_path(profile_dir);
    helm_core::privfs::create_private_dir_all(path.parent().unwrap())?;
    let bytes = serde_json::to_vec(&models).map_err(std::io::Error::other)?;
    helm_core::privfs::write_atomic(&path, &bytes)?;
    Ok(catalogue(
        decorated(profile_dir, models),
        CatalogueSource::Cli,
    ))
}

// ---- The skills each folder last reported ----
//
// A chat's `/` menu lists the commands and skills its own worker reported. A fresh chat has no
// worker yet, so the last list any worker reported for the same folder stands in. Kept in
// `<profile>/catalogue/skills-by-folder.json`, so it also survives a restart; at most
// [`SKILL_FOLDERS`] folders (the oldest goes) and [`SKILLS_EACH`] skills each.

pub const SKILL_FOLDERS: usize = 64;
pub const SKILLS_EACH: usize = 500;
const SKILLS_FILE_MAX: u64 = 4 * 1024 * 1024;

fn skills_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("catalogue").join("skills-by-folder.json")
}

/// One folder's entry: when it was last reported, and the list.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct FolderSkills {
    at: i64,
    skills: Vec<SkillInfo>,
}

/// The cache key for a chat folder: separators and a trailing slash do not matter, and on Windows
/// neither does case.
pub fn folder_key(cwd: &str) -> String {
    let s = cwd.trim().replace('\\', "/");
    let s = s.trim_end_matches('/').to_owned();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

fn read_skills(profile_dir: &Path) -> std::collections::BTreeMap<String, FolderSkills> {
    helm_core::privfs::read_capped(&skills_path(profile_dir), SKILLS_FILE_MAX)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// The last list reported for `cwd`'s folder; empty when none was.
pub fn cached_skills(profile_dir: &Path, cwd: &str) -> Vec<SkillInfo> {
    read_skills(profile_dir)
        .remove(&folder_key(cwd))
        .map(|f| f.skills)
        .unwrap_or_default()
}

/// Remember `skills` as `cwd`'s folder's list, stamped `now` (a no-op when the report is empty).
pub fn remember_skills(
    profile_dir: &Path,
    cwd: &str,
    skills: &[SkillInfo],
    now: i64,
) -> std::io::Result<()> {
    if skills.is_empty() || cwd.trim().is_empty() {
        return Ok(());
    }
    let key = folder_key(cwd);
    let mut all = read_skills(profile_dir);
    let list: Vec<SkillInfo> = skills.iter().take(SKILLS_EACH).cloned().collect();
    // The same list seen again still refreshes its folder's time, so a folder in use is never the
    // oldest one that goes.
    all.insert(
        key,
        FolderSkills {
            at: now,
            skills: list,
        },
    );
    while all.len() > SKILL_FOLDERS {
        let oldest = all.iter().min_by_key(|(_, f)| f.at).map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                all.remove(&k);
            }
            None => break,
        }
    }
    let path = skills_path(profile_dir);
    helm_core::privfs::create_private_dir_all(path.parent().unwrap())?;
    let bytes = serde_json::to_vec(&all).map_err(std::io::Error::other)?;
    helm_core::privfs::write_atomic(&path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn skill(n: &str) -> SkillInfo {
        SkillInfo {
            name: n.into(),
            description: format!("{n} does things"),
            scope: String::new(),
        }
    }

    #[test]
    fn skills_are_kept_per_folder_and_the_oldest_folder_goes() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        assert!(cached_skills(p, "C:/work/app").is_empty());
        remember_skills(p, "C:/work/app", &[skill("review")], 1).unwrap();
        assert_eq!(
            cached_skills(p, "C:/work/app/"),
            [skill("review")],
            "a trailing slash is the same folder"
        );
        assert_eq!(
            cached_skills(p, r"C:\work\app"),
            [skill("review")],
            "so are backslashes"
        );
        assert!(cached_skills(p, "C:/work/other").is_empty());
        remember_skills(p, "C:/work/app", &[], 2).unwrap();
        assert_eq!(
            cached_skills(p, "C:/work/app"),
            [skill("review")],
            "an empty report keeps the list"
        );
        for i in 0..SKILL_FOLDERS {
            remember_skills(p, &format!("C:/f{i}"), &[skill("x")], 10 + i as i64).unwrap();
        }
        assert!(
            cached_skills(p, "C:/work/app").is_empty(),
            "the oldest folder went"
        );
        assert_eq!(cached_skills(p, "C:/f0"), [skill("x")]);
        // The same list reported again counts as use: f0 is the oldest, but seen again it stays
        // and the next oldest goes.
        remember_skills(p, "C:/f0", &[skill("x")], 1000).unwrap();
        remember_skills(p, "C:/new", &[skill("y")], 1001).unwrap();
        assert_eq!(cached_skills(p, "C:/f0"), [skill("x")]);
        assert!(cached_skills(p, "C:/f1").is_empty());
    }

    #[test]
    fn fallback_then_cache() {
        let dir = tempfile::tempdir().unwrap();
        let c = load(dir.path());
        assert_eq!(c.source, CatalogueSource::Fallback);
        assert_eq!(c.default_effort, "xhigh");
        assert_eq!(c.efforts, ["low", "medium", "high", "xhigh", "max"]);
        assert!(c.models.iter().any(|m| m.id == "haiku"));
        // Every model carries a version in its name (the families Helm knows) and a line saying
        // what it is best for.
        let named: Vec<(&str, &str)> = c
            .models
            .iter()
            .map(|m| (m.id.as_str(), m.name.as_str()))
            .collect();
        assert_eq!(
            named,
            [
                ("default", "Default"),
                ("opus", "Opus 5.5"),
                ("opus[1m]", "Opus 5.5 (1M context)"),
                ("fable", "Fable 5.1"),
                ("sonnet", "Sonnet 5.5"),
                ("sonnet[1m]", "Sonnet 5.5 (1M context)"),
                ("haiku", "Haiku 4.5"),
            ]
        );
        assert!(c.models.iter().all(|m| !m.best_for.trim().is_empty()));
        assert_eq!(
            [c.models[1].best_for.as_str(), c.models[3].best_for.as_str()],
            [
                "Best for complex, careful work",
                "Best for the hardest problems"
            ]
        );
        assert_eq!(
            c.models[2].best_for,
            "Best for very long chats and big codebases"
        );
        let models = from_get_state(&json!({"models": [{"id": "claude-x", "name": "X"}]})).unwrap();
        assert_eq!(
            store(dir.path(), models).unwrap().source,
            CatalogueSource::Cli
        );
        let c = load(dir.path());
        assert_eq!(c.source, CatalogueSource::Cache);
        assert_eq!(c.models[0].id, "claude-x");
        assert_eq!(c.models[0].best_for, "A Claude model");
        assert!(from_get_state(&json!({"models": []})).is_none());
    }

    #[test]
    fn versions_follow_what_claude_code_reports() {
        // Ids and descriptions read as a family and a version; a date is not a version.
        for (id, want) in [
            ("claude-opus-5-5-20260101", Some(("opus", "5.5"))),
            ("claude-sonnet-5-20260101", Some(("sonnet", "5"))),
            ("claude-3-5-sonnet-20241022", Some(("sonnet", "3.5"))),
            ("claude-fable-5-1", Some(("fable", "5.1"))),
            ("claude-opus-5-5[1m]", Some(("opus", "5.5"))),
            ("opus", None),
            ("claude-x", None),
        ] {
            assert_eq!(
                version_from_id(id),
                want.map(|(f, v)| (f, v.to_owned())),
                "{id}"
            );
        }
        assert_eq!(
            version_from_description("Opus 4.7 · Most capable"),
            Some(("opus", "4.7".to_owned()))
        );
        assert_eq!(version_from_description("Opus is the most capable"), None);
        assert_eq!(family_of("sonnet[1m]"), Some("sonnet"));
        assert_eq!(family_of("default"), None);

        let dir = tempfile::tempdir().unwrap();
        // A newer Opus and Haiku in the CLI's own descriptions rename the rows; the default row's
        // sentence only says what it resolves to, and a family it does not mention keeps the table.
        note_versions(
            dir.path(),
            &json!({
                "model": "claude-sonnet-5-6-20270101",
                "models": [
                    {"id": "default", "name": "Default", "description": "Use the default model (currently Sonnet 5.6)"},
                    {"id": "opus", "name": "Opus", "description": "Opus 6 · Most capable for complex work"},
                    {"id": "haiku", "name": "Haiku", "description": "Fast and light"},
                ]
            }),
        );
        let c = load(dir.path());
        let named: Vec<(&str, &str)> = c
            .models
            .iter()
            .map(|m| (m.id.as_str(), m.name.as_str()))
            .collect();
        assert!(named.contains(&("opus", "Opus 6")), "{named:?}");
        assert!(named.contains(&("sonnet", "Sonnet 5.6")), "{named:?}");
        assert!(named.contains(&("haiku", "Haiku 4.5")), "{named:?}");
        // A name that already holds a number is the CLI's own and stays as it is.
        let d = decorate(
            ModelInfo {
                id: "opus".into(),
                name: "Opus 4.1".into(),
                description: String::new(),
                best_for: String::new(),
                resolves_to: String::new(),
            },
            &BTreeMap::new(),
        );
        assert_eq!(d.name, "Opus 4.1");
        // The default row says which family it resolves to, from its own description.
        let models = from_get_state(&json!({"models": [
            {"id": "default", "name": "Default", "description": "Use the default model (currently Sonnet 5.6)"},
            {"id": "fable", "name": "Fable", "description": "Fable 5.1 · Great for steady, careful work across long tasks and many files at once, in one go"},
            {"id": "claude-lab", "name": "Lab", "description": "Great for steady, careful work across long tasks and many files at once, in one go"},
        ]}))
        .unwrap();
        let c = store(dir.path(), models).unwrap();
        assert_eq!(c.models[0].resolves_to, "sonnet");
        assert_eq!(
            c.models[0].best_for,
            "Whichever model Claude Code picks for you"
        );
        // A family's shipped line wins over the CLI's description; for a model Helm ships none
        // for, the description is the line, cut to a short one at a word.
        assert_eq!(c.models[1].best_for, "Best for the hardest problems");
        assert_eq!(
            c.models[2].best_for,
            "Great for steady, careful work across long tasks and many files at once, in one"
        );
    }
}
