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
        paid: Vec::new(),
        default_model: None,
        last_efforts: Default::default(),
    }
}

// ---- Versions and "best for" lines ----
//
// The CLI lists models by alias ("opus", "sonnet[1m]") with names that carry no version, so the
// picker could not say which Opus a row is. Helm keeps every version it has seen of each family
// with the day it was first seen, and learns new ones from the rows Claude Code lists: the
// description of a family's own row starts with the family and its version ("Opus 5.6 · ...").
//
// A family row always means the family's newest version. When a newer one appears, the version it
// replaced keeps a row of its own, by its full id ("claude-opus-5-5"), for [`OVERLAP_DAYS`]. After
// that the row goes, and a saved choice of it opens new chats on the family's newest instead
// ([`current_id`]). A chat already on it is left alone.

/// The model families Helm knows, as the CLI's aliases write them.
const FAMILIES: [&str; 4] = ["opus", "sonnet", "fable", "haiku"];

/// How long a version keeps its own row after the one that replaces it was first seen.
const OVERLAP_DAYS: i64 = 21;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// 24 December 2026, UTC: when the newer of the built-in versions were first seen. A fixed day,
/// so a computer set up long after it starts with the newest versions only.
const BUILT_IN_SEEN: i64 = 1_798_070_400_000;

/// The versions of each family known when Helm was built: the one before, then the newest.
pub(crate) const BUILT_IN_VERSIONS: [(&str, &str, &str); 4] = [
    ("opus", "5.5", "5.6"),
    ("sonnet", "5.5", "5.6"),
    ("fable", "5.1", "5.2"),
    ("haiku", "4.5", "5.5"),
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

/// One version of a family and when it was first seen (Unix ms).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Seen {
    version: String,
    first_seen: i64,
}

/// `versions.json`: the versions learned from Claude Code, by family alias, and the retired ids
/// the user has been told about.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Learned {
    families: BTreeMap<String, Vec<Seen>>,
    #[serde(default)]
    told: Vec<String>,
}

/// The learned versions. An earlier Helm wrote the file as `{family: version}`, with no dates:
/// those count as seen on the day the built-in versions were.
fn learned(profile_dir: &Path) -> Learned {
    let Ok(bytes) = helm_core::privfs::read_capped(&versions_path(profile_dir), VERSIONS_MAX)
    else {
        return Learned::default();
    };
    if let Ok(l) = serde_json::from_slice::<Learned>(&bytes) {
        return l;
    }
    let old: BTreeMap<String, String> = serde_json::from_slice(&bytes).unwrap_or_default();
    Learned {
        families: old
            .into_iter()
            .map(|(family, version)| {
                let seen = Seen {
                    version,
                    first_seen: BUILT_IN_SEEN,
                };
                (family, vec![seen])
            })
            .collect(),
        told: Vec::new(),
    }
}

fn save_learned(profile_dir: &Path, l: &Learned) {
    let path = versions_path(profile_dir);
    if let (Some(dir), Ok(bytes)) = (path.parent(), serde_json::to_vec(l)) {
        if helm_core::privfs::create_private_dir_all(dir).is_ok() {
            let _ = helm_core::privfs::write_atomic(&path, &bytes);
        }
    }
}

/// Versions compare by number, part by part ("5.10" is newer than "5.9").
fn version_key(v: &str) -> Vec<u32> {
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// Every version Helm knows of `family`, oldest first: the built-in ones and the learned ones.
fn known_versions(l: &Learned, family: &str) -> Vec<Seen> {
    let mut out: Vec<Seen> = BUILT_IN_VERSIONS
        .iter()
        .filter(|(f, _, _)| *f == family)
        .flat_map(|(_, before, newest)| [(*before, 0), (*newest, BUILT_IN_SEEN)])
        .map(|(version, first_seen)| Seen {
            version: version.to_owned(),
            first_seen,
        })
        .collect();
    for s in l.families.get(family).into_iter().flatten() {
        if is_version(&s.version) && !out.iter().any(|k| k.version == s.version) {
            out.push(s.clone());
        }
    }
    out.sort_by_key(|s| version_key(&s.version));
    out
}

/// Whether `version` has no row of its own any more at `now`: a newer one was first seen more than
/// [`OVERLAP_DAYS`] ago.
fn is_retired(known: &[Seen], version: &str, now: i64) -> bool {
    let key = version_key(version);
    known
        .iter()
        .filter(|s| version_key(&s.version) > key)
        .any(|s| now - s.first_seen >= OVERLAP_DAYS * DAY_MS)
}

/// The full id of one version ("opus", "5.5": `claude-opus-5-5`).
fn full_id(family: &str, version: &str) -> String {
    format!("claude-{family}-{}", version.replace('.', "-"))
}

/// A family's name as people write it ("Opus").
fn family_title(family: &str) -> String {
    let mut c = family.chars();
    c.next()
        .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
        .unwrap_or_default()
}

/// The family and version of a full Claude id; `None` for an alias, and for any other maker's
/// model whose name happens to hold a family's.
fn full_id_version(id: &str) -> Option<(&'static str, String)> {
    id.trim()
        .to_ascii_lowercase()
        .starts_with("claude-")
        .then(|| version_from_id(id))
        .flatten()
}

/// A model id as it should open now: a full id whose version has been replaced for more than
/// [`OVERLAP_DAYS`] becomes its family's alias, which means the newest one. Everything else, a
/// version Helm has not heard of included, stays as it is.
pub fn current_id(profile_dir: &Path, id: &str) -> String {
    current_id_at(profile_dir, id, helm_core::now_ms())
}

fn current_id_at(profile_dir: &Path, id: &str, now: i64) -> String {
    let Some((family, version)) = full_id_version(id) else {
        return id.to_owned();
    };
    if !is_retired(
        &known_versions(&learned(profile_dir), family),
        &version,
        now,
    ) {
        return id.to_owned();
    }
    alias_like(family, id)
}

/// The version a model id runs as now ("5.5"): the one it names, or for a family's alias the
/// newest. `None` when it names no family Helm knows.
pub(crate) fn version_of(profile_dir: &Path, id: &str) -> Option<String> {
    let id = current_id(profile_dir, id);
    if let Some((_, version)) = full_id_version(&id) {
        return Some(version);
    }
    let family = family_of(&id)?;
    known_versions(&learned(profile_dir), family)
        .pop()
        .map(|s| s.version)
}

/// A family's alias, in the long-context form when `id` is.
fn alias_like(family: &str, id: &str) -> String {
    let long = id.trim().to_ascii_lowercase().ends_with("[1m]");
    format!("{family}{}", if long { "[1m]" } else { "" })
}

/// The row of a full Claude id's family, which means its newest version: `opus` for
/// `claude-opus-5-5`. `None` for an alias and for an id that names no known family.
pub(crate) fn family_row(id: &str) -> Option<String> {
    if !id.trim().to_ascii_lowercase().starts_with("claude-") {
        return None;
    }
    family_of(id).map(|family| alias_like(family, id))
}

/// A family's row in words ("Opus"), and any other id as it is.
pub(crate) fn row_name(id: &str) -> String {
    family_of(id).map_or_else(|| id.to_owned(), family_title)
}

/// The words that tell the user `id` now opens as `now_id`, the first time only: `None` when they
/// have been told, or when the two are the same.
pub fn retired_notice(profile_dir: &Path, id: &str, now_id: &str) -> Option<String> {
    if id == now_id {
        return None;
    }
    let (family, version) = full_id_version(id)?;
    let _writing = changing_versions();
    let mut l = learned(profile_dir);
    if l.told.iter().any(|t| t == id) {
        return None;
    }
    let newest = known_versions(&l, family).pop()?.version;
    l.told.push(id.to_owned());
    save_learned(profile_dir, &l);
    let name = family_title(family);
    Some(format!(
        "{name} {version} is no longer offered, so new chats set to it open on {name} {newest}."
    ))
}

/// A model id in words: "Opus 5.5" for a full Claude id, and any other id as it is.
pub fn label(id: &str) -> String {
    match full_id_version(id) {
        Some((family, version)) => {
            let long = id.trim().to_ascii_lowercase().ends_with("[1m]");
            let long = if long { " (1M context)" } else { "" };
            format!("{} {version}{long}", family_title(family))
        }
        None => id.to_owned(),
    }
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

/// Held from reading `versions.json` to writing it back, so two changes at once both stay.
fn changing_versions() -> std::sync::MutexGuard<'static, ()> {
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    WRITING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Remember the versions a `get_state` answer lists, so a model Claude Code moves to a newer
/// version is named for it from the next picker open. Only a family's own row counts, and only a
/// version newer than every known one: a chat still running an older model, or a worker started
/// before Claude Code was updated, never takes a name back. Writes only when something changed.
pub fn note_versions(profile_dir: &Path, data: &Value) {
    note_versions_at(profile_dir, data, helm_core::now_ms());
}

fn note_versions_at(profile_dir: &Path, data: &Value, now: i64) {
    let _writing = changing_versions();
    let mut l = learned(profile_dir);
    let mut changed = false;
    for m in data
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let text = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or_default();
        let Some((family, version)) = version_from_description(text("description")) else {
            continue;
        };
        let id = text("id").trim().to_ascii_lowercase();
        if id.strip_suffix("[1m]").unwrap_or(&id) != family {
            continue;
        }
        let known = known_versions(&l, family);
        let newer = |s: &Seen| version_key(&version) > version_key(&s.version);
        if known.last().is_none_or(newer) {
            l.families.entry(family.to_owned()).or_default().push(Seen {
                version,
                first_seen: now,
            });
            changed = true;
        }
    }
    if changed {
        save_learned(profile_dir, &l);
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
fn decorate(mut m: ModelInfo, learned: &Learned) -> ModelInfo {
    let long = m.id.trim().to_ascii_lowercase().ends_with("[1m]");
    let family = family_of(&m.id);
    if let Some(family) = family {
        // A full id says its own version; an alias means the family's newest.
        let version = full_id_version(&m.id)
            .map(|(_, v)| v)
            .or_else(|| known_versions(learned, family).pop().map(|s| s.version));
        if let Some(version) = version {
            m.name = versioned_name(&m.name, family, &version);
        }
    }
    if m.id == "default" && m.resolves_to.is_empty() {
        // "Opus 5.6 · For complex work", or "Use the default model (currently Sonnet 4.5)".
        let lower = m.description.to_ascii_lowercase();
        let named = version_from_description(&m.description).map(|(f, _)| f);
        let current = || {
            let (_, after) = lower.split_once("currently ")?;
            let word = after.split(|c: char| !c.is_ascii_alphabetic()).next()?;
            FAMILIES.iter().find(|f| **f == word).copied()
        };
        m.resolves_to = named.or_else(current).unwrap_or_default().to_owned();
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

fn decorated(profile_dir: &Path, models: Vec<ModelInfo>, now: i64) -> Vec<ModelInfo> {
    let learned = learned(profile_dir);
    let listed: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
    let mut out = Vec::with_capacity(models.len());
    for m in models {
        let family = FAMILIES.iter().find(|f| **f == m.id).copied();
        out.push(decorate(m, &learned));
        // Straight after a family's row: the versions it replaced lately, the newest first.
        let Some(family) = family else { continue };
        let known = known_versions(&learned, family);
        let Some((newest, before)) = known.split_last() else {
            continue;
        };
        for old in before.iter().rev() {
            let id = full_id(family, &old.version);
            if is_retired(&known, &old.version, now) || listed.contains(&id) {
                continue;
            }
            let title = family_title(family);
            let line = format!("The version before {title} {}", newest.version);
            out.push(ModelInfo {
                id,
                name: format!("{title} {}", old.version),
                description: line.clone(),
                best_for: line,
                resolves_to: String::new(),
            });
        }
    }
    out
}

/// The cached catalogue, or the fallback list.
pub fn load(profile_dir: &Path) -> ModelCatalogue {
    load_at(profile_dir, helm_core::now_ms())
}

fn load_at(profile_dir: &Path, now: i64) -> ModelCatalogue {
    let cached = helm_core::privfs::read_capped(&cache_path(profile_dir), CACHE_MAX)
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<ModelInfo>>(&b).ok())
        .filter(|m| !m.is_empty());
    match cached {
        Some(models) => catalogue(decorated(profile_dir, models, now), CatalogueSource::Cache),
        None => catalogue(
            decorated(profile_dir, fallback_models(), now),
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
        decorated(profile_dir, models, helm_core::now_ms()),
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
        // Long after the built-in versions came out: a first run lists the newest ones only.
        let c = load_at(dir.path(), BUILT_IN_SEEN + 200 * DAY_MS);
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
                ("opus", "Opus 5.6"),
                ("opus[1m]", "Opus 5.6 (1M context)"),
                ("fable", "Fable 5.2"),
                ("sonnet", "Sonnet 5.6"),
                ("sonnet[1m]", "Sonnet 5.6 (1M context)"),
                ("haiku", "Haiku 5.5"),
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

        assert_eq!(label("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(label("claude-sonnet-5-5[1m]"), "Sonnet 5.5 (1M context)");
        assert_eq!(label("opus"), "opus");
        assert_eq!(label("local/box/my-opus-4-5"), "local/box/my-opus-4-5");

        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let rows = |now: i64| -> Vec<(String, String)> {
            load_at(p, now)
                .models
                .into_iter()
                .filter(|m| !m.id.ends_with("[1m]"))
                .map(|m| (m.id, m.name))
                .collect()
        };
        let own = |rows: &[(String, String)]| -> Vec<String> {
            rows.iter()
                .filter(|(id, _)| id.starts_with("claude-"))
                .map(|(id, _)| id.clone())
                .collect()
        };
        // While the built-in versions overlap, each family's version before has a row of its own
        // straight after the family's.
        let day = |n: i64| BUILT_IN_SEEN + n * DAY_MS;
        let both = [
            ("default", "Default"),
            ("opus", "Opus 5.6"),
            ("claude-opus-5-5", "Opus 5.5"),
            ("fable", "Fable 5.2"),
            ("claude-fable-5-1", "Fable 5.1"),
            ("sonnet", "Sonnet 5.6"),
            ("claude-sonnet-5-5", "Sonnet 5.5"),
            ("haiku", "Haiku 5.5"),
            ("claude-haiku-4-5", "Haiku 4.5"),
        ]
        .map(|(id, name)| (id.to_owned(), name.to_owned()));
        assert_eq!(rows(day(0)), both);
        assert_eq!(rows(day(21) - 1), both, "until the last moment");
        assert!(own(&rows(day(21))).is_empty(), "then the rows go");

        // The file an earlier Helm wrote is still read, and an older version in it changes
        // nothing. A chat on an older model, an older worker's list, a row that is not the
        // family's own and the default row's sentence teach nothing either.
        std::fs::create_dir_all(p.join("catalogue")).unwrap();
        let old_file = r#"{"opus":"5.5","sonnet":"5.6"}"#;
        std::fs::write(versions_path(p), old_file).unwrap();
        note_versions_at(
            p,
            &json!({
                "model": "claude-opus-7-20280101",
                "models": [
                    {"id": "default", "name": "Default", "description": "Use the default model (currently Sonnet 9)"},
                    {"id": "opus", "name": "Opus", "description": "Opus 5.5 · Most capable for complex work"},
                    {"id": "claude-fable-6", "name": "Fable", "description": "Fable 6 · Early look"},
                    {"id": "haiku", "name": "Haiku", "description": "Fast and light"},
                ]
            }),
            day(1),
        );
        assert_eq!(rows(day(1)), both);
        assert_eq!(std::fs::read_to_string(versions_path(p)).unwrap(), old_file);

        // A new version on the family's own row takes the name over, and the one it replaced has
        // 21 days from the day the new one was seen, however often it is seen again.
        let six = json!({"models": [{"id": "opus", "name": "Opus", "description": "Opus 6 · Most capable"}]});
        note_versions_at(p, &six, day(100));
        note_versions_at(p, &six, day(110));
        let now = rows(day(120));
        assert_eq!(
            now[1..3],
            [("opus", "Opus 6"), ("claude-opus-5-6", "Opus 5.6")]
                .map(|(id, name)| (id.to_owned(), name.to_owned()))
        );
        assert_eq!(own(&now), ["claude-opus-5-6"]);
        assert!(own(&rows(day(121))).is_empty());

        // A saved choice of a full id opens as it is during the overlap and as the family's
        // newest after it; what Helm does not know, and other makers' models, stay.
        for (id, on, want) in [
            ("claude-opus-5-6", 120, "claude-opus-5-6"),
            ("claude-opus-5-6", 121, "opus"),
            ("claude-opus-5-6[1m]", 121, "opus[1m]"),
            ("claude-opus-5-5", 120, "opus"),
            ("claude-3-5-sonnet-20241022", 1, "sonnet"),
            ("claude-sonnet-5-5", 20, "claude-sonnet-5-5"),
            ("claude-opus-6", 300, "claude-opus-6"),
            ("claude-opus-9", 300, "claude-opus-9"),
            ("sonnet", 300, "sonnet"),
            (
                "local/box/claude-opus-4-5",
                300,
                "local/box/claude-opus-4-5",
            ),
        ] {
            assert_eq!(current_id_at(p, id, day(on)), want, "{id} on day {on}");
        }
        // The user is told once per retired id.
        assert_eq!(
            retired_notice(p, "claude-opus-5-5", "opus").as_deref(),
            Some("Opus 5.5 is no longer offered, so new chats set to it open on Opus 6.")
        );
        assert_eq!(retired_notice(p, "claude-opus-5-5", "opus"), None);
        assert_eq!(retired_notice(p, "opus", "opus"), None);
        // A name that already holds a number is the CLI's own and stays as it is.
        let d = decorate(
            ModelInfo {
                id: "opus".into(),
                name: "Opus 4.1".into(),
                description: String::new(),
                best_for: String::new(),
                resolves_to: String::new(),
            },
            &Learned::default(),
        );
        assert_eq!(d.name, "Opus 4.1");
        // The default row says which family it resolves to, from its own description, in either
        // wording.
        let models = from_get_state(&json!({"models": [
            {"id": "default", "name": "Default (recommended)", "description": "Opus 5.6 · For complex work"},
        ]}))
        .unwrap();
        let c = store(tempfile::tempdir().unwrap().path(), models).unwrap();
        assert_eq!(c.models[0].resolves_to, "opus");
        let models = from_get_state(&json!({"models": [
            {"id": "default", "name": "Default", "description": "Use the default model (currently Sonnet 5.6)"},
            {"id": "fable", "name": "Fable", "description": "Fable 5.1 · Great for steady, careful work across long tasks and many files at once, in one go"},
            {"id": "claude-lab", "name": "Lab", "description": "Great for steady, careful work across long tasks and many files at once, in one go"},
        ]}))
        .unwrap();
        store(p, models).unwrap();
        let c = load_at(p, day(300));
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
