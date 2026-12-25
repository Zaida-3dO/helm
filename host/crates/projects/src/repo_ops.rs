//! The repository and worktree `api` ops.
//!
//! | op | class | args → result |
//! |---|---|---|
//! | `repo_list` | maintenance | `{repoId?, query?, path?, chatId?, cursor?}` → `{entries, nextCursor?, chatRepo?}` (fills the list from folder projects first) |
//! | `repo_update` | maintenance | `{repoId, expectedRevision, remoteUrl?, addLocations?, removeLocationIds?, remove?, protectedBases?}` → the entry |
//! | `repo_snapshot` | blocking | `{}` → `{repositories}`: the list as a change to it is filed for Undo |
//! | `repo_set_worktrees` | maintenance | `{repoId, allowed}` → the entry (the user's switch; no tool calls it) |
//! | `repo_set_push_guard` | maintenance | `{repoId, on}` → the entry; an entry whose clones cannot all take the hook says why in `pushGuardProblem`, and one with worktrees that are not under the root lists them in `worktreesOutside` |
//! | `repo_register` | maintenance | `{chatId, repoId?}` → `{result, repoId, checkout, remoteUrl}` |
//! | `worktree_status` | maintenance | `{chatId}` → where the chat is, what the repository allows, who else is there, which of its worktrees are not under the root |
//! | `worktree_remove` | heavy | `{path}` → `{removed, reason?}`: only merged, clean, unused worktrees |
//! | `worktree_config` | maintenance | `{root?}` → `{root}` (`root: ""` goes back to the default) |
//!
//! After any change to the list, the file of repositories with worktrees off is rewritten (it is
//! what the git stand-in reads) and the push guard is put in, or taken out of, each clone. Running workers are left alone; a chat gets the
//! stand-in on its `PATH` (or loses it) when its worker next starts.

use crate::ops::{parse_args, refuse_inside_profile, to_value};
use crate::repos::{self, Entry, Patch, Registered};
use crate::store::Refusal;
use helm_chats::types::ChatStatus;
use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use helm_worktrees::{config, git::Git, offlist, pushhook, remove, rules};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("repo_list", OpClass::Maintenance, repo_list)
        .blocking("repo_update", OpClass::Maintenance, repo_update)
        .blocking("repo_snapshot", OpClass::Blocking, repo_snapshot)
        .blocking(
            "repo_set_worktrees",
            OpClass::Maintenance,
            repo_set_worktrees,
        )
        .blocking(
            "repo_set_push_guard",
            OpClass::Maintenance,
            repo_set_push_guard,
        )
        .blocking("repo_register", OpClass::Maintenance, repo_register)
        .blocking("worktree_status", OpClass::Maintenance, worktree_status)
        .blocking("worktree_remove", OpClass::Heavy, worktree_remove)
        .blocking("worktree_config", OpClass::Maintenance, worktree_config);
}

/// Bring what the list says onto the disk: the off list and the push guards. Chats that are
/// already running keep the `PATH` they started with; a chat picks up a change of the off list when its worker next starts (workers are not retired here, since an
/// idle chat may still have sub-agents working in the background).
pub(crate) fn refresh_files(db: &Database, profile_dir: &Path) {
    refresh_push_guards(db);
    let file = profile_dir.join(offlist::FILE_NAME);
    let lines = db.snapshot(repos::off_lines).unwrap_or_default();
    if let Err(e) = offlist::write(&file, &lines) {
        log::warn!("the worktree off list was not written: {e}");
    }
}

/// Put the push guard in every clone of a repository that has it on, brought up to date with the
/// protected branches, and take it out where it was switched off. A repository nobody chose for is
/// not touched: another profile on this PC may guard it.
fn refresh_push_guards(db: &Database) {
    let chosen = db.snapshot(|tx| {
        let mut out: Vec<(bool, Entry)> = Vec::new();
        for id in repos::all_ids(tx)? {
            if let (Some(on), Ok(e)) = (repos::push_guard_choice(tx, &id)?, repos::get(tx, &id)) {
                out.push((on, e));
            }
        }
        Ok::<_, rusqlite::Error>(out)
    });
    let chosen = chosen.unwrap_or_else(|e| {
        log::warn!("the push guards were not read: {e}");
        Vec::new()
    });
    let Some(git) = (!chosen.is_empty()).then(Git::locate).flatten() else {
        return; // nothing to do, or no git on this PC and so nothing to guard
    };
    for (on, e) in &chosen {
        for l in &e.locations {
            let clone = Path::new(&l.path);
            let done = if *on {
                pushhook::install(&git, clone, &e.guarded_branches()).map(|_| ())
            } else {
                pushhook::remove(clone).map(|_| ())
            };
            if let Err(err) = done {
                log::warn!(
                    "the push guard in {} was not brought up to date: {err}",
                    l.path
                );
            }
        }
    }
}

/// Why a repository's push guard is not in place in all of its clones, if it is on and it is not.
fn push_guard_problem(e: &Entry) -> Option<String> {
    if !e.push_guard {
        return None;
    }
    e.locations.iter().find_map(|l| {
        let why = match pushhook::guard(Path::new(&l.path)) {
            pushhook::Guard::On | pushhook::Guard::NoClone => return None,
            pushhook::Guard::Theirs(why) => why,
            pushhook::Guard::Off => "Its hooks folder could not take the hook, or its git hooks are kept in another folder (core.hooksPath).",
        };
        // The row names the one checkout already.
        Some(match e.locations.len() {
            1 => format!("Not guarded: {why}"),
            _ => format!("Not guarded in {}: {why}", l.path),
        })
    })
}

fn entry_value(e: &Entry, root: &Path) -> Result<Value, ApiError> {
    let mut v = to_value(e)?;
    if let Some(p) = push_guard_problem(e) {
        v["pushGuardProblem"] = json!(p);
    }
    let outside = worktrees_outside(e, root);
    if !outside.is_empty() {
        v["worktreesOutside"] = json!({"root": root.to_string_lossy(), "paths": outside});
    }
    Ok(v)
}

/// The worktrees of the entry's clones that are not under the worktree root.
fn worktrees_outside(e: &Entry, root: &Path) -> Vec<String> {
    let clones = e.locations.iter().map(|l| l.path.as_str());
    clones.flat_map(|c| outside(c, root)).collect()
}

fn outside(clone: &str, root: &Path) -> Vec<String> {
    config::worktrees_outside(Path::new(clone), root)
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// Name the worktrees that are not under the root in a chat's status, when there are any.
fn add_outside(status: &mut Value, outside: &[String]) {
    if !outside.is_empty() {
        status["worktreesOutsideRoot"] = json!(outside.iter().take(20).collect::<Vec<_>>());
        status["worktreesOutsideRootTruncated"] = json!(outside.len() > 20);
    }
}

fn worktree_root(db: &Database) -> Result<PathBuf, ApiError> {
    db.snapshot(repos::root)
        .map_err(|e| ApiError::internal(e.to_string()))
}

fn chat_folder(tx: &rusqlite::Transaction<'_>, chat_id: &str) -> Result<String, Refusal> {
    helm_chats::store::get_chat(tx, chat_id, 0)?
        .map(|c| c.cwd)
        .ok_or_else(|| Refusal::NotFound("There is no chat with that id.".into()))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListArgs {
    repo_id: Option<String>,
    query: Option<String>,
    path: Option<String>,
    chat_id: Option<String>,
    cursor: Option<String>,
}

pub(crate) fn repo_list(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ListArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let (mut out, page) = db.write(|tx| {
        if let Err(e) = repos::sync_from_projects(tx, helm_core::now_ms()) {
            log::warn!("filling the repository list failed: {e:?}");
        }
        let mut entries = repos::all(tx)?;
        let unfiltered = a.repo_id.is_none() && a.query.is_none() && a.path.is_none();
        if let Some(id) = &a.repo_id {
            entries.retain(|e| &e.repo_id == id);
        }
        if let Some(q) = a.query.as_deref().map(str::to_lowercase) {
            entries.retain(|e| {
                e.repo_id.to_lowercase().contains(&q)
                    || e.remote_url
                        .as_deref()
                        .is_some_and(|u| u.to_lowercase().contains(&q))
                    || e.locations
                        .iter()
                        .any(|l| l.path.to_lowercase().contains(&q))
            });
        }
        if let Some(p) = &a.path {
            // Component by component, no disk: the entry with a checkout that is or holds it.
            entries.retain(|e| e.locations.iter().any(|l| rules::is_within(p, &l.path)));
        }
        let start: usize = a
            .cursor
            .as_deref()
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let page: Vec<Entry> = entries
            .iter()
            .skip(start)
            .take(repos::MAX_LISTED)
            .cloned()
            .collect();
        let next = (start + page.len() < entries.len()).then(|| (start + page.len()).to_string());
        let mut out = json!({});
        if let Some(n) = next {
            out["nextCursor"] = json!(n);
        }
        if unfiltered {
            if let Some(chat) = &a.chat_id {
                let folder = chat_folder(tx, chat)?;
                if let Some((repo, loc)) = repos::enclosing(tx, &folder)? {
                    out["chatRepo"] = json!({"repoId": repo, "checkout": loc});
                }
            }
        }
        Ok::<_, Refusal>((out, page))
    })?;
    refresh_files(&db, &ctx.services.need::<Profile>()?.dir);
    let root = worktree_root(&db)?;
    let page: Vec<Value> = page
        .iter()
        .map(|e| entry_value(e, &root))
        .collect::<Result<_, _>>()?;
    out["entries"] = json!(page);
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocationArg {
    path: String,
    label: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateArgs {
    repo_id: String,
    expected_revision: i64,
    remote_url: Option<String>,
    #[serde(default)]
    add_locations: Vec<LocationArg>,
    #[serde(default)]
    remove_location_ids: Vec<String>,
    #[serde(default)]
    remove: bool,
    protected_bases: Option<Vec<String>>,
}

pub(crate) fn repo_update(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: UpdateArgs = parse_args(args)?;
    for l in &a.add_locations {
        refuse_inside_profile(ctx, &l.path)?;
    }
    let db = ctx.services.need::<Database>()?;
    let patch = Patch {
        repo_id: a.repo_id,
        expected_revision: a.expected_revision,
        remote_url: a.remote_url,
        add_locations: a
            .add_locations
            .into_iter()
            .map(|l| (l.path, l.label))
            .collect(),
        remove_location_ids: a.remove_location_ids,
        remove: a.remove,
        protected_bases: a.protected_bases,
    };
    let (gone, entry) = db.write(|tx| {
        let before = repos::get(tx, &patch.repo_id)?;
        let entry = repos::update(tx, &patch)?;
        let gone: Vec<String> = before
            .locations
            .into_iter()
            .filter(|_| before.push_guard)
            .filter(|l| patch.remove || patch.remove_location_ids.contains(&l.id))
            .map(|l| l.path)
            .collect();
        Ok::<_, Refusal>((gone, entry))
    })?;
    // A clone that left the list takes no guard with it.
    for path in &gone {
        if let Err(e) = pushhook::remove(Path::new(path)) {
            log::warn!("the push guard was not taken out of {path}: {e}");
        }
    }
    refresh_files(&db, &ctx.services.need::<Profile>()?.dir);
    entry_value(&entry, &worktree_root(&db)?)
}

/// The whole repository list as a picture, for the host tools to read before and after a chat's
/// edit and file the pair for Undo (see [`crate::repo_undo`]).
pub(crate) fn repo_snapshot(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<Database>()?;
    let list = db
        .snapshot(|tx| {
            crate::repo_undo::projection(tx).map_err(rusqlite::Error::InvalidParameterName)
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(json!({"repositories": list}))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetWorktreesArgs {
    repo_id: String,
    allowed: bool,
}

pub(crate) fn repo_set_worktrees(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: SetWorktreesArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let entry =
        db.write(|tx| repos::set_worktrees(tx, &a.repo_id, a.allowed, helm_core::now_ms()))?;
    refresh_files(&db, &ctx.services.need::<Profile>()?.dir);
    entry_value(&entry, &worktree_root(&db)?)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetPushGuardArgs {
    repo_id: String,
    on: bool,
}

pub(crate) fn repo_set_push_guard(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: SetPushGuardArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let entry = db.write(|tx| repos::set_push_guard(tx, &a.repo_id, a.on, helm_core::now_ms()))?;
    refresh_files(&db, &ctx.services.need::<Profile>()?.dir);
    entry_value(&entry, &worktree_root(&db)?)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RegisterArgs {
    chat_id: String,
    repo_id: Option<String>,
}

pub(crate) fn repo_register(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: RegisterArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let out = db.write(|tx| {
        let folder = chat_folder(tx, &a.chat_id)?;
        let (repo, how) = repos::register_checkout(
            tx,
            Path::new(&folder),
            a.repo_id.as_deref(),
            helm_core::now_ms(),
        )?;
        let entry = repos::get(tx, &repo)?;
        let key = rules::path_key(&folder);
        let checkout = entry
            .locations
            .iter()
            .find(|l| rules::path_key(&l.path) == key)
            .or_else(|| {
                entry
                    .locations
                    .iter()
                    .find(|l| rules::is_within(&folder, &l.path))
            });
        Ok::<_, Refusal>(json!({
            "result": match how {
                Registered::Added => "added",
                Registered::Created => "created",
                Registered::AlreadyListed => "alreadyListed",
            },
            "repoId": entry.repo_id,
            "checkout": checkout,
            "remoteUrl": entry.remote_url,
        }))
    })?;
    refresh_files(&db, &ctx.services.need::<Profile>()?.dir);
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChatArgs {
    chat_id: String,
}

fn busy(s: ChatStatus) -> bool {
    matches!(
        s,
        ChatStatus::Starting | ChatStatus::Running | ChatStatus::Stopping
    )
}

/// For a folder that is a linked worktree, the main checkout it belongs to, read from the `.git`
/// file (`gitdir: <main>/.git/worktrees/<name>`) without starting git.
fn main_of_linked(folder: &Path) -> Option<String> {
    let text = std::fs::read_to_string(folder.join(".git")).ok()?;
    let gitdir = text.trim().strip_prefix("gitdir:")?.trim();
    let dotgit = Path::new(gitdir).parent()?.parent()?;
    (dotgit.file_name()? == ".git")
        .then(|| dotgit.parent().map(|p| p.to_string_lossy().into_owned()))?
}

pub(crate) fn worktree_status(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ChatArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let profile_dir = ctx.services.get::<Profile>().map(|p| p.dir.clone());
    let out = db.write(|tx| {
        let _ = repos::sync_from_projects(tx, helm_core::now_ms());
        let folder = chat_folder(tx, &a.chat_id)?;
        let path = Path::new(&folder);
        let linked = !config::is_clone_root(path) && path.join(".git").is_file();
        let anchor = if linked { main_of_linked(path) } else { None };
        let found = repos::enclosing(tx, anchor.as_deref().unwrap_or(&folder))?;
        let root = repos::root(tx)?;
        let chats = helm_chats::store::list_chats(tx, 0)?;
        let mut out = json!({
            "folder": folder,
            "isLinkedWorktree": linked,
            "worktreeRoot": root.to_string_lossy(),
            "limits": {"maxNameChars": rules::MAX_NAME, "maxPathChars": rules::MAX_PATH_CHARS, "nameCharacters": "a-z, 0-9 and hyphens"},
            "folderPathChars": rules::path_chars(path),
            "note": "Check git status before assuming the checkout is free to change.",
        });
        if linked {
            out["folderOverBudget"] = json!(rules::check_budget(path).is_err());
        }
        let Some((repo_id, loc)) = found else {
            out["repo"] = Value::Null;
            out["registerable"] = json!(config::is_clone_root(path));
            out["worktrees"] = json!("allowed");
            add_outside(&mut out, &outside(anchor.as_deref().unwrap_or(&folder), &root));
            return Ok::<_, Refusal>(out);
        };
        let entry = repos::get(tx, &repo_id)?;
        out["repo"] = json!({
            "repoId": entry.repo_id,
            "checkoutPath": loc.path,
            "defaultBranch": entry.default_branch,
            "protectedBases": entry.protected_bases,
            "pushGuard": entry.push_guard,
        });
        out["worktrees"] = json!(if entry.worktrees_allowed { "allowed" } else { "off" });
        if !entry.worktrees_allowed {
            out["enforcement"] = json!("git worktree add is refused for this repository in Helm's chats; Claude Code's own worktree tools stay off while any repository is switched off.");
        } else if let Ok(path) = rules::plan_path(&root, &entry.repo_id, "your-change") {
            out["suggestedPath"] = json!(path.to_string_lossy().replace("your-change", "<name>"));
        } else {
            out["suggestedPathProblem"] = json!("The worktree root is too long to hold a worktree within the path limit; shorten it in Settings.");
        }
        let mut others = Vec::new();
        for c in chats.iter().filter(|c| c.id != a.chat_id && rules::is_within(&c.cwd, &loc.path)) {
            others.push(json!({"chatId": c.id, "title": c.title, "state": if busy(c.status) {"working"} else {"idle"}}));
        }
        let truncated = others.len() > 20;
        others.truncate(20);
        out["otherChats"] = json!(others);
        out["otherChatsTruncated"] = json!(truncated);
        let mut free = Vec::new();
        for l in entry.locations.iter().filter(|l| l.id != loc.id) {
            if !chats.iter().any(|c| rules::is_within(&c.cwd, &l.path)) {
                free.push(json!({"path": l.path}));
            }
        }
        out["freeCheckouts"] = json!(free.iter().take(20).collect::<Vec<_>>());
        out["freeCheckoutsTruncated"] = json!(free.len() > 20);
        add_outside(&mut out, &worktrees_outside(&entry, &root));
        Ok(out)
    })?;
    let mut out = out;
    if let Some(dir) = profile_dir {
        out["claudeWorktreeTools"] = json!(
            helm_workers::launch::ClaudeRuntime::load(&dir)
                .0
                .worktree_tools
        );
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoveArgs {
    path: String,
}

fn worktree_remove(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: RemoveArgs = parse_args(args)?;
    let path = Path::new(&a.path);
    if !path.is_absolute() || !path.is_dir() {
        return Err(ApiError::bad_args(
            "The path must be an existing folder given in full.",
        ));
    }
    let db = ctx.services.need::<Database>()?;
    // A chat that lives in the folder, working or not, keeps it.
    let in_use = db
        .snapshot(|tx| helm_chats::store::list_chats(tx, 0))
        .map(|chats| chats.iter().any(|c| rules::is_within(&c.cwd, &a.path)))
        .ok();
    let git = Git::locate()
        .ok_or_else(|| ApiError::new("refused", "Git is not installed or not on PATH."))?;
    match remove::remove(&git, path, in_use) {
        remove::Outcome::Removed { links_removed } => {
            Ok(json!({"removed": true, "linksRemoved": links_removed}))
        }
        remove::Outcome::Kept(reason) => Ok(json!({"removed": false, "reason": reason})),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfigArgs {
    root: Option<String>,
}

pub(crate) fn worktree_config(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: ConfigArgs = parse_args(args)?;
    let db = ctx.services.need::<Database>()?;
    let root = match a.root {
        None => worktree_root(&db)?,
        Some(r) => {
            let r = r.trim().to_owned();
            db.write(|tx| repos::set_root(tx, (!r.is_empty()).then_some(r.as_str())))?
        }
    };
    Ok(json!({"root": root.to_string_lossy()}))
}
