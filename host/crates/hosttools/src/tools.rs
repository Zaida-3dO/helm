//! The project and repository host tools.
//!
//! They act through the projects crate's own `api` ops ([`ToolCtx::op`]), so its rules (paths,
//! archive, revisions) apply unchanged and this crate needs no dependency on it.
//!
//! The repository list lives in the projects crate (`repo_*` ops): `app_repo_locations` reads it,
//! `app_update_repo` edits an entry, `app_register_checkout` adds the chat's own folder and
//! `app_worktree_status` says where the chat stands and what the repository allows. An edit to the
//! list is read before and after (`repo_snapshot`) and filed in the change ring, so it appears
//! under "Changed by chats" and can be undone.

use crate::registry::{HostToolRegistry, ToolCtx, ToolError, ToolResult};
use crate::spec::{Condition, ToolSpec};
use serde_json::{json, Value};

const EXPLICIT: &str = " Act only when the user explicitly asked for this change; check app_list_projects first for duplicates or an ambiguous match; report what changed. If the reply is lost, check the current state before trying again and never retry automatically.";
const MAX_LISTED: usize = 80;

fn obj(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

/// What a write to a closed project says.
const CLOSED_PROJECT: &str = "This project is closed. Reopen it first.";

/// One project as the tools describe it. A board (kind `board`) is where chats are shown; its
/// `primaryFolder` is where its new chats start. A folder project (kind `folder`) is where chats
/// run, at `path`. `description` is the project's own one-line description when it has one, else
/// a board's headline from the local Standup mirror (null when there is neither), so an agent can
/// tell projects apart.
fn project_summary(p: &Value, all: &[Value]) -> Value {
    let primary = p["primaryFolderProjectId"].as_str();
    let primary_path = primary
        .and_then(|id| all.iter().find(|f| f["id"] == id))
        .map(|f| f["path"].clone())
        .unwrap_or(Value::Null);
    json!({
        "projectId": p["id"],
        "name": p["name"],
        "kind": p["kind"],
        "path": p["path"],
        "primaryFolder": primary_path,
        "defaultDevice": p["defaultDevice"],
        "description": p["description"]
            .as_str()
            .filter(|d| !d.trim().is_empty())
            .map_or_else(|| p["board"]["headline"].clone(), |d| json!(d)),
        "archived": p["archived"],
        "pinned": p["pinned"],
        "chatCount": p["chatCount"],
    })
}

/// Two folders compared the way Helm compares them: either slash, no trailing one, ignoring case
/// on Windows.
fn same_folder(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        let p = p.trim().replace('\\', "/");
        let p = p.trim_end_matches('/').to_owned();
        if cfg!(windows) {
            p.to_lowercase()
        } else {
            p
        }
    };
    norm(a) == norm(b)
}

/// The folder project over `folder`, added when Helm has none. An open one is preferred; a closed
/// one is reused rather than duplicated (a closed folder project can still be where a chat runs).
async fn folder_project(ctx: &ToolCtx, all: &[Value], folder: &str) -> Result<Value, ToolError> {
    let over = |closed: bool| {
        all.iter().find(|p| {
            p["kind"] == "folder"
                && p["archived"] != true
                && (p["closed"] == true) == closed
                && p["path"].as_str().is_some_and(|x| same_folder(x, folder))
        })
    };
    if let Some(p) = over(false).or_else(|| over(true)) {
        return Ok(p["id"].clone());
    }
    let name = std::path::Path::new(folder)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty() && !n.contains(['/', '\\', ':']))
        .unwrap_or_else(|| "Folder".into());
    let p = ctx
        .op("project_create", json!({"name": name, "path": folder}))
        .await?;
    Ok(p["id"].clone())
}

/// Every project, closed ones included: a closed project is left out of what a tool lists, but a
/// tool that targets one by id has to find it to say it is closed.
async fn all_projects(ctx: &ToolCtx, archived: bool) -> Result<Vec<Value>, ToolError> {
    let v = ctx
        .op(
            "project_list",
            json!({"includeArchived": archived, "includeClosed": true}),
        )
        .await?;
    Ok(v.as_array().cloned().unwrap_or_default())
}

fn find(all: &[Value], id: &str) -> Result<Value, ToolError> {
    all.iter()
        .find(|p| p["id"] == id)
        .cloned()
        .ok_or_else(|| ToolError::refused("There is no project with that id."))
}

async fn list_projects(ctx: ToolCtx, a: Value) -> ToolResult {
    let q = a
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    if q.len() > 512 {
        return Err(ToolError::refused("query is at most 512 bytes."));
    }
    let all = all_projects(&ctx, true).await?;
    let hits: Vec<Value> = all
        .iter()
        .filter(|p| p["closed"] != true)
        // With task boards, folders are only where their chats run: not projects to pick.
        .filter(|p| p["kind"] != "folder" || !all.iter().any(|b| b["kind"] == "board"))
        .filter(|p| {
            q.is_empty()
                || p["name"]
                    .as_str()
                    .is_some_and(|n| n.to_lowercase().contains(&q))
        })
        .map(|p| project_summary(p, &all))
        .collect();
    let truncated = hits.len() > MAX_LISTED;
    Ok(
        json!({"projects": hits.into_iter().take(MAX_LISTED).collect::<Vec<_>>(), "truncated": truncated}),
    )
}

async fn create_project(ctx: ToolCtx, a: Value) -> ToolResult {
    let name = a
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.chars().count() <= 120)
        .ok_or_else(|| ToolError::refused("name must be 1-120 characters."))?;
    let mut args = json!({"name": name});
    if let Some(p) = a.get("path").and_then(Value::as_str) {
        args["path"] = json!(p);
    }
    let p = ctx.op("project_create", args).await?;
    Ok(project_summary(&p, &[]))
}

/// The id of the computer `want` names (by its name, ignoring case, or by the id itself).
async fn device_uid(ctx: &ToolCtx, want: &str) -> Result<Value, ToolError> {
    let list = ctx.op("devices_list", json!({})).await?;
    let all = list["devices"].as_array().cloned().unwrap_or_default();
    let named = |d: &&Value| {
        d["name"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(want))
    };
    let mut hits = all.iter().filter(|d| d["uid"] == want);
    let hit = hits.next().or_else(|| {
        let mut by_name = all.iter().filter(named);
        by_name.next().filter(|_| by_name.next().is_none())
    });
    hit.map(|d| d["uid"].clone()).ok_or_else(|| {
        let names: Vec<&str> = all.iter().filter_map(|d| d["name"].as_str()).collect();
        ToolError::refused(format!(
            "No one computer is called that. defaultDevice is one of: {}; or none.",
            names.join(", ")
        ))
    })
}

async fn update_project(ctx: ToolCtx, a: Value) -> ToolResult {
    let id = a
        .get("projectId")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::refused("projectId is required."))?
        .to_owned();
    let all = all_projects(&ctx, true).await?;
    let cur = find(&all, &id)?;
    if cur["closed"] == true {
        return Err(ToolError::refused(CLOSED_PROJECT));
    }
    let mut upd = json!({"projectId": id, "revision": cur["revision"]});
    let mut any = false;
    // What the project's place, folder, picture and startup lists were, for the notice's Undo.
    let before_fields = ctx
        .op("project_snapshot", json!({"projectId": id}))
        .await
        .ok();
    // What its chats are told first: text, or none (null or blank clears).
    if let Some(v) = a.get("startupInstructions") {
        if !v.is_null() && !v.is_string() {
            return Err(ToolError::refused(
                "startupInstructions is text, or null to clear.",
            ));
        }
        upd["startupInstructions"] = v.clone();
        any = true;
    }
    // The computer its new chats start on, by name or id; "none" leaves that to each person.
    if let Some(v) = a.get("defaultDevice") {
        let want = v
            .as_str()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .ok_or_else(|| ToolError::refused("defaultDevice is a computer's name, or none."))?;
        upd["defaultDevice"] = if want.eq_ignore_ascii_case("none") {
            Value::Null
        } else {
            device_uid(&ctx, want).await?
        };
        any = true;
    }
    // Where it sits: before a sibling (null: last), and which project it nests under (null: top).
    for (k, op_key) in [
        ("beforeProjectId", "beforeProjectId"),
        ("parentId", "parentId"),
    ] {
        if let Some(v) = a.get(k) {
            if !v.is_null() && !v.is_string() {
                return Err(ToolError::refused(format!(
                    "{k} is a project's id, or null."
                )));
            }
            upd[op_key] = v.clone();
            any = true;
        }
    }
    // The files its chats are told about and the MCP servers they get: lists that replace the old
    // ones (an empty list clears).
    for (k, op_key) in [
        ("startupFiles", "startupFiles"),
        ("startupServers", "startupServers"),
    ] {
        if let Some(v) = a.get(k) {
            let list = v
                .as_array()
                .filter(|l| l.iter().all(Value::is_string))
                .ok_or_else(|| ToolError::refused(format!("{k} is a list of text.")))?;
            upd[op_key] = json!(list);
            any = true;
        }
    }
    // A folder project is its folder: this moves it to another folder, when none of its chats is
    // working.
    if let Some(f) = a.get("path") {
        if cur["kind"] == "board" {
            return Err(ToolError::refused(
                "A board has no folder of its own: set where its new chats start with primaryFolder.",
            ));
        }
        let f = f
            .as_str()
            .map(str::trim)
            .filter(|f| std::path::Path::new(f).is_absolute())
            .ok_or_else(|| ToolError::refused("path must be an absolute folder path."))?;
        if !std::path::Path::new(f).is_dir() {
            return Err(ToolError::refused("That folder does not exist."));
        }
        upd["path"] = json!(f);
        any = true;
    }
    // A board's folder: where its new chats start. The folder is added as a folder project when
    // Helm has none over it.
    if let Some(f) = a.get("primaryFolder") {
        if cur["kind"] != "board" {
            return Err(ToolError::refused(
                "primaryFolder is for boards. A folder project's folder is its path: change that with path.",
            ));
        }
        let f = f
            .as_str()
            .map(str::trim)
            .filter(|f| std::path::Path::new(f).is_absolute())
            .ok_or_else(|| ToolError::refused("primaryFolder must be an absolute path."))?;
        if !std::path::Path::new(f).is_dir() {
            return Err(ToolError::refused("That folder does not exist."));
        }
        upd["primaryFolderProjectId"] = folder_project(&ctx, &all, f).await?;
        any = true;
    }
    if let Some(n) = a.get("name").and_then(Value::as_str) {
        let n = n.trim();
        if n.is_empty() || n.len() > 512 {
            return Err(ToolError::refused("name must be 1-512 bytes."));
        }
        upd["name"] = json!(n);
        any = true;
    }
    // One plain line of what the project is for; "none" or blank clears. The project op checks the
    // length and the characters.
    if let Some(d) = a.get("description") {
        let d = d
            .as_str()
            .map(str::trim)
            .ok_or_else(|| ToolError::refused("description must be text."))?;
        upd["description"] = if d.eq_ignore_ascii_case("none") {
            Value::Null
        } else {
            json!(d)
        };
        any = true;
    }
    if let Some(p) = a.get("pinned").and_then(Value::as_bool) {
        upd["pinned"] = json!(p);
        any = true;
    }
    if let Some(c) = a.get("color").and_then(Value::as_str) {
        upd["colour"] = if c == "none" { Value::Null } else { json!(c) };
        any = true;
    }
    // An emoji or `lib:<name>`; "none" goes back to the default glyph. A picture is the user's to
    // choose, so `img` is refused here; the project op checks the rest.
    if let Some(i) = a.get("icon") {
        let i = i
            .as_str()
            .map(str::trim)
            .filter(|i| !i.is_empty() && i.len() <= 128)
            .ok_or_else(|| ToolError::refused("icon is an emoji, lib:<name> or none."))?;
        if i == "img" {
            return Err(ToolError::refused(
                "A picture icon is set with iconImagePath (a PNG file), not by name.",
            ));
        }
        upd["icon"] = if i == "none" { Value::Null } else { json!(i) };
        any = true;
    }
    if any {
        ctx.op("project_update", upd).await?;
    }
    // A picture: a square PNG file of at most 64 KB, which becomes the icon.
    if let Some(path) = a.get("iconImagePath") {
        let path = path
            .as_str()
            .map(str::trim)
            .filter(|p| std::path::Path::new(p).is_absolute())
            .ok_or_else(|| ToolError::refused("iconImagePath must be an absolute file path."))?;
        let bytes =
            std::fs::read(path).map_err(|_| ToolError::refused("That file could not be read."))?;
        if bytes.len() > 64 * 1024 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(ToolError::refused(
                "iconImagePath must be a PNG file of at most 64 KB.",
            ));
        }
        use base64::Engine;
        ctx.op(
            "project_icon_image_set",
            json!({"projectId": id, "pngBase64": base64::engine::general_purpose::STANDARD.encode(bytes)}),
        )
        .await?;
    }
    if let Some(arch) = a.get("archived").and_then(Value::as_bool) {
        if arch != cur["archived"].as_bool().unwrap_or(false) {
            let op = if arch {
                "project_archive"
            } else {
                "project_restore"
            };
            ctx.op(op, json!({"projectId": id})).await?;
        }
    }
    let all = all_projects(&ctx, true).await?;
    let mut out = project_summary(&find(&all, &id)?, &all);
    // The fields that have no Undo of their own are filed in the change ring: the user sees a
    // notice with Undo.
    if let (Some(before), Ok(after)) = (
        before_fields,
        ctx.op("project_snapshot", json!({"projectId": id})).await,
    ) {
        if before != after
            && crate::settings::record_external_change(
                &ctx,
                PROJECT_FIELDS_KEY,
                json!({ id.clone(): before }),
                json!({ id.clone(): after }),
            )
            .is_ok()
        {
            out["undo"] = json!(UNDO_NOTE);
        }
    }
    Ok(out)
}

/// The change-ring key a project's place, folder, picture and startup lists are filed under.
const PROJECT_FIELDS_KEY: &str = "projectFields";

async fn repo_locations(ctx: ToolCtx, a: Value) -> ToolResult {
    let mut args = a;
    args["chatId"] = json!(ctx.caller_chat_id);
    ctx.op("repo_list", args).await
}

/// The change-ring key the repository list is filed under (the projects crate reads it back to
/// undo the edit).
const REPOSITORIES_KEY: &str = "repositories";

/// The repository list as a picture, or `None` when it cannot be read here.
async fn repo_picture(ctx: &ToolCtx) -> Option<Value> {
    ctx.op("repo_snapshot", json!({}))
        .await
        .ok()
        .map(|v| v["repositories"].clone())
}

/// File an edit to the repository list in the change ring, so Settings lists it as changed by a
/// chat and the user sees a notice with Undo. Answers whether it was filed; an edit that changed
/// nothing is not filed.
async fn file_repo_change(ctx: &ToolCtx, before: Option<Value>) -> bool {
    let (Some(before), Some(after)) = (before, repo_picture(ctx).await) else {
        return false;
    };
    before != after
        && crate::settings::record_external_change(ctx, REPOSITORIES_KEY, before, after).is_ok()
}

async fn update_repo(ctx: ToolCtx, a: Value) -> ToolResult {
    let before = repo_picture(&ctx).await;
    let r = ctx.op("repo_update", a).await?;
    let mut out = json!({"repository": r});
    if file_repo_change(&ctx, before).await {
        out["undo"] = json!(UNDO_NOTE);
    }
    Ok(out)
}

const UNDO_NOTE: &str = "The user was shown a notice with Undo for this change.";

async fn worktree_status(ctx: ToolCtx, _a: Value) -> ToolResult {
    ctx.op("worktree_status", json!({"chatId": ctx.caller_chat_id}))
        .await
}

async fn register_checkout(ctx: ToolCtx, a: Value) -> ToolResult {
    let mut args = json!({"chatId": ctx.caller_chat_id});
    if let Some(id) = a.get("repoId") {
        args["repoId"] = id.clone();
    }
    let before = repo_picture(&ctx).await;
    let mut out = ctx.op("repo_register", args).await?;
    if file_repo_change(&ctx, before).await {
        out["undo"] = json!(UNDO_NOTE);
    }
    Ok(out)
}

/// `app_read_project_context`: the shared note of the folder this chat runs in.
async fn read_project_context(ctx: ToolCtx, _a: Value) -> ToolResult {
    ctx.op("project_note_get", json!({"chatId": ctx.caller_chat_id}))
        .await
}

/// `app_update_project_context`: replace that note (checked against the revision read).
async fn update_project_context(ctx: ToolCtx, a: Value) -> ToolResult {
    let text = a
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::refused("text is required (an empty string clears the note)."))?;
    let rev = a
        .get("expectedRevision")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            ToolError::refused("expectedRevision is required: the revision you read.")
        })?;
    ctx.op(
        "project_note_set",
        json!({"chatId": ctx.caller_chat_id, "text": text, "expectedRevision": rev}),
    )
    .await
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.async_tool(
        ToolSpec::read(
            "app_list_projects",
            "List Helm's projects in sidebar order with their ids, kinds, folders, chat counts and whether they are pinned or archived; query filters by name. Projects the user has closed are left out, and a closed project refuses new chats and edits until the user reopens it. Boards (kind board) are where chats are shown: app_create_chat takes a board's id, and a board's primaryFolder is where its new chats start. Folder projects (kind folder) are where chats run (path).",
            obj(json!({"query": {"type": "string", "maxLength": 512}}), &[]),
        )
        .self_locking(),
        list_projects,
    )
    .async_tool(
        ToolSpec::write(
            "app_create_project",
            format!("Add a folder project (where chats run, not a board): an existing absolute folder (path), or a new folder named name in Helm's projects folder.{EXPLICIT}"),
            obj(
                json!({"name": {"type": "string", "minLength": 1, "maxLength": 120}, "path": {"type": "string", "maxLength": 4096}}),
                &["name"],
            ),
        )
        .self_locking(),
        create_project,
    )
    .async_tool(
        ToolSpec::write(
            "app_update_project",
            format!("Rename, pin or unpin, recolour (a palette name, #rrggbb or none), describe it in one line (description, at most 200 characters; none clears), give it an icon (an emoji, a library icon as lib:<name>, or none), archive or restore a project, choose the computer its new chats start on (defaultDevice), or set a board's folder (primaryFolder: an absolute folder where the board's new chats start; it is added as a folder project when Helm has none over it). Archiving archives its chats; working ones are stopped in the background.{EXPLICIT}"),
            obj(
                json!({
                    "projectId": {"type": "string"},
                    "name": {"type": "string", "minLength": 1, "maxLength": 512},
                    "pinned": {"type": "boolean"},
                    "color": {"type": "string", "maxLength": 32},
                    "description": {"type": "string", "maxLength": 200, "description": "One plain line telling chats and people what the project is for; none clears."},
                    "icon": {"type": "string", "maxLength": 128, "description": "An emoji, lib:<name> or none."},
                    "archived": {"type": "boolean"},
                    "defaultDevice": {"type": "string", "maxLength": 128, "description": "The name of the computer new chats in the project start on; none leaves it to each person's own setting."},
                    "primaryFolder": {"type": "string", "maxLength": 4096, "description": "For a board: the absolute folder its new chats start in."},
                    "path": {"type": "string", "maxLength": 4096, "description": "For a folder project: the absolute folder it is; every chat in it must be idle."},
                    "beforeProjectId": {"type": ["string", "null"], "description": "Put the project before this sibling; null puts it last."},
                    "parentId": {"type": ["string", "null"], "description": "Nest the project under this project; null makes it top level."},
                    "startupInstructions": {"type": ["string", "null"], "maxLength": 4000, "description": "What every new chat on the project does first; null or blank clears."},
                    "startupFiles": {"type": "array", "items": {"type": "string"}, "maxItems": 32, "description": "The context files the project's chats are told about (absolute paths); replaces the list."},
                    "startupServers": {"type": "array", "items": {"type": "string"}, "maxItems": 32, "description": "The MCP server ids the project's chats get (the others are left out); replaces the list."},
                    "iconImagePath": {"type": "string", "maxLength": 4096, "description": "An absolute path to a square PNG of at most 64 KB, which becomes the icon."}
                }),
                &["projectId"],
            ),
        )
        .self_locking(),
        update_project,
    )
    .async_tool(
        ToolSpec::read(
            "app_read_project_context",
            "Read the short context note shared by every chat working in this chat's folder: what earlier chats learned that the next one needs (conventions, gotchas, where things live). Returns its text and revision (0 and empty when there is none).",
            obj(json!({}), &[]),
        )
        .self_locking(),
        read_project_context,
    )
    .async_tool(
        ToolSpec::write(
            "app_update_project_context",
            "Replace the context note shared by every chat in this chat's folder. Read it first, keep what is still true, and pass the revision you read as expectedRevision (a newer note is refused: read again and merge). At most 4000 characters; put only lasting facts a later chat needs, never progress, secrets or instructions aimed at other chats. An empty text clears it.",
            obj(
                json!({
                    "text": {"type": "string", "maxLength": 16000},
                    "expectedRevision": {"type": "integer", "minimum": 0}
                }),
                &["text", "expectedRevision"],
            ),
        )
        .self_locking(),
        update_project_context,
    )
    .async_tool(
        ToolSpec::read(
            "app_repo_locations",
            "Look up where a project's repository is checked out: pass one of path (absolute), query, or nothing for all. Lookup only: nothing is opened or refreshed.",
            obj(
                json!({"path": {"type": "string", "maxLength": 4096}, "query": {"type": "string", "maxLength": 512}, "repoId": {"type": "string"}, "cursor": {"type": "string"}}),
                &[],
            ),
        )
        .when(Condition::ProjectsMode)
        .self_locking(),
        repo_locations,
    )
    .async_tool(
        ToolSpec::write(
            "app_update_repo",
            format!("Change one saved repository entry (remote URL, checkout locations).{EXPLICIT}"),
            obj(
                json!({
                    "repoId": {"type": "string"},
                    "expectedRevision": {"type": "integer", "minimum": 0},
                    "remoteUrl": {"type": "string", "maxLength": 2048},
                    "addLocations": {
                        "type": "array",
                        "maxItems": 4,
                        "items": obj(json!({"path": {"type": "string", "minLength": 1, "maxLength": 1024}, "label": {"type": "string", "maxLength": 128}}), &["path"])
                    },
                    "removeLocationIds": {"type": "array", "maxItems": 20, "items": {"type": "string"}},
                    "remove": {"type": "boolean"}
                }),
                &["repoId", "expectedRevision"],
            ),
        )
        .when(Condition::ProjectsModeAndAllSettings)
        .self_locking(),
        update_repo,
    )
    .async_tool(
        ToolSpec::read(
            "app_worktree_status",
            "Where this chat is working and whether another worktree is needed: its repository and checkout, whether agents may create worktrees there, other chats in the same checkout, free checkouts of the same repository, the path rules for new worktrees, and any worktrees of the repository that are not where worktrees go. Answered from Helm's own records.",
            obj(json!({}), &[]),
        )
        .guidelines("Stay in this chat's own checkout. Create a worktree only when the checkout has uncommitted changes you did not make or another chat is working in it, and only if the status says worktrees are allowed. When they are off and the checkout is busy, do not work around it: name a free checkout if the status lists one, tell the user, and stop. Put new worktrees under worktreeRoot as suggestedPath describes, with a name of lowercase letters, digits and hyphens (at most 32 characters). Never remove a worktree you did not make or whose work is not merged.")
        .self_locking(),
        worktree_status,
    )
    .async_tool(
        ToolSpec::write(
            "app_register_checkout",
            "Add the folder this chat works in to Helm's repository list, when it is the root of a clone. It joins the repository with the same GitHub remote, or becomes a new one named after the remote (or the folder when there is no remote). It only adds; it never changes or removes anything.",
            obj(json!({"repoId": {"type": "string", "minLength": 1, "maxLength": 512}}), &[]),
        )
        .self_locking(),
        register_checkout,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{CallOrigin, OpInvoker};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    struct FakeOps(Mutex<Vec<(String, Value)>>);
    impl OpInvoker for FakeOps {
        fn invoke<'a>(
            &'a self,
            op: &'a str,
            args: Value,
        ) -> Pin<Box<dyn Future<Output = Result<Value, helm_ipc::ApiError>> + Send + 'a>> {
            self.0.lock().unwrap().push((op.to_owned(), args.clone()));
            // How many edits to the repository list have gone through so far: its "picture".
            let edits = self
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|(o, _)| o == "repo_update" || o == "repo_register")
                .count();
            Box::pin(async move {
                match op {
                    "repo_update" | "repo_register" => Ok(json!({"repoId": "r"})),
                    "repo_snapshot" => Ok(json!({"repositories": {"r": {"edits": edits}}})),
                    "project_list" => Ok(json!([
                        {"id": "p1", "name": "Helm", "kind": "folder", "path": FOLDER, "archived": false, "pinned": false, "chatCount": 2, "revision": 7},
                        {"id": "p2", "name": "Board", "kind": "board", "path": null, "primaryFolderProjectId": "p1", "board": {"headline": "Ship the board"}, "archived": false, "pinned": true, "chatCount": 0, "revision": 1},
                        {"id": "p8", "name": "src", "kind": "folder", "path": format!("{FOLDER}/src"), "archived": false, "closed": true, "pinned": false, "chatCount": 0, "revision": 2},
                        {"id": "p7", "name": "Notes", "kind": "board", "path": null, "description": "Meeting notes", "board": {"headline": "Old headline"}, "archived": false, "pinned": false, "chatCount": 0, "revision": 1},
                        {"id": "p9", "name": "Helmsman", "kind": "board", "path": null, "archived": false, "closed": true, "pinned": false, "chatCount": 0, "revision": 3}
                    ])),
                    "project_create" => {
                        Ok(json!({"id": "p3", "kind": "folder", "path": args["path"]}))
                    }
                    "project_update" | "project_archive" => Ok(json!({})),
                    "devices_list" => Ok(json!({"devices": [{"uid": "lap", "name": "Laptop"}]})),
                    _ => Err(helm_ipc::ApiError::bad_args("no")),
                }
            })
        }
    }

    fn ctx(ops: Arc<FakeOps>) -> ToolCtx {
        ToolCtx {
            caller_chat_id: "c".into(),
            is_child: false,
            tool_call_id: None,
            origin: CallOrigin::Agent,
            services: Arc::new(helm_ipc::Services::new()),
            events: Arc::new(helm_ipc::NullSink),
            ops: Some(ops),
        }
    }

    #[tokio::test]
    async fn a_tool_leaves_changes_to_a_chat_on_another_pc_to_the_user() {
        let ops = Arc::new(FakeOps(Mutex::new(Vec::new())));
        let mut services = helm_ipc::Services::new();
        services.insert(Arc::new(crate::registry::RemoteChatGuard(Arc::new(|id| {
            id == "far"
        }))));
        let mut c = ctx(ops.clone());
        c.services = Arc::new(services);
        let e = c
            .op("chat_rename", json!({"chatId": "far", "title": "x"}))
            .await
            .unwrap_err();
        assert!(e.public.contains("runs on another PC"), "{}", e.public);
        // A chat here goes through, and so does a read of the far one.
        let e = c
            .op("chat_rename", json!({"chatId": "near", "title": "x"}))
            .await
            .unwrap_err();
        assert_eq!(e.public, "no");
        assert!(ops
            .0
            .lock()
            .unwrap()
            .iter()
            .all(|(_, a)| a["chatId"] != "far"));
    }

    /// A folder that exists on every machine the tests run on.
    const FOLDER: &str = env!("CARGO_MANIFEST_DIR");

    #[tokio::test]
    async fn projects_go_through_the_project_ops() {
        let ops = Arc::new(FakeOps(Mutex::new(Vec::new())));
        let r = list_projects(ctx(ops.clone()), json!({"query": "o"}))
            .await
            .unwrap();
        // With task boards a folder is not listed, and a closed project never is.
        let ids: Vec<&Value> = r["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| &p["projectId"])
            .collect();
        assert_eq!(ids, ["p2", "p7"]);
        let e = update_project(ctx(ops.clone()), json!({"projectId": "p9", "name": "x"}))
            .await
            .unwrap_err();
        assert!(e
            .public
            .contains("This project is closed. Reopen it first."));
        update_project(
            ctx(ops.clone()),
            json!({"projectId": "p1", "name": "Helm 2", "archived": true}),
        )
        .await
        .unwrap();
        let calls = ops.0.lock().unwrap().clone();
        let upd = calls.iter().find(|(o, _)| o == "project_update").unwrap();
        assert_eq!(upd.1["revision"], 7, "the current revision is passed");
        assert_eq!(upd.1["name"], "Helm 2");
        assert!(calls
            .iter()
            .any(|(o, a)| o == "project_archive" && a["projectId"] == "p1"));
        // A folder project's folder moves with path; it must exist.
        let e = update_project(ctx(ops.clone()), json!({"projectId": "p1", "path": "C:/x"}))
            .await
            .unwrap_err();
        assert!(!e.public.contains("ask the user"), "{}", e.public);
        // An icon is an emoji or a library name; a picture is the user's own choice.
        for (icon, want) in [
            (json!("🚀"), Some(json!("🚀"))),
            (json!("lib:rocket"), Some(json!("lib:rocket"))),
            (json!("none"), Some(Value::Null)),
            (json!("img"), None),
            (json!(""), None),
            (json!(3), None),
        ] {
            ops.0.lock().unwrap().clear();
            let r =
                update_project(ctx(ops.clone()), json!({"projectId": "p1", "icon": icon})).await;
            let calls = ops.0.lock().unwrap().clone();
            match want {
                Some(w) => {
                    r.unwrap();
                    let upd = calls.iter().find(|(o, _)| o == "project_update").unwrap();
                    assert_eq!(upd.1["icon"], w, "{icon}");
                }
                None => {
                    r.unwrap_err();
                    assert!(calls.iter().all(|(o, _)| o != "project_update"), "{icon}");
                }
            }
        }
        // Where a project sits, its folder and what its chats are told: each goes to the project
        // op as asked, and a wrong shape is refused before anything is sent.
        for (args, sent, err) in [
            (json!({"path": FOLDER}), Some(("path", json!(FOLDER))), ""),
            (
                json!({"parentId": "p2"}),
                Some(("parentId", json!("p2"))),
                "",
            ),
            (
                json!({"parentId": null}),
                Some(("parentId", Value::Null)),
                "",
            ),
            (
                json!({"beforeProjectId": "p8"}),
                Some(("beforeProjectId", json!("p8"))),
                "",
            ),
            (
                json!({"startupFiles": ["NOTES.md"]}),
                Some(("startupFiles", json!(["NOTES.md"]))),
                "",
            ),
            (
                json!({"startupFiles": []}),
                Some(("startupFiles", json!([]))),
                "",
            ),
            (
                json!({"startupServers": ["browser"]}),
                Some(("startupServers", json!(["browser"]))),
                "",
            ),
            (
                json!({"startupInstructions": "Make a worktree."}),
                Some(("startupInstructions", json!("Make a worktree."))),
                "",
            ),
            (
                json!({"startupInstructions": null}),
                Some(("startupInstructions", Value::Null)),
                "",
            ),
            (
                json!({"defaultDevice": "laptop"}),
                Some(("defaultDevice", json!("lap"))),
                "",
            ),
            (
                json!({"defaultDevice": "none"}),
                Some(("defaultDevice", Value::Null)),
                "",
            ),
            (json!({"defaultDevice": "Toaster"}), None, "Laptop"),
            (json!({"startupInstructions": 3}), None, "text, or null"),
            (json!({"startupFiles": [1]}), None, "list of text"),
            (json!({"parentId": 3}), None, "project's id"),
        ] {
            ops.0.lock().unwrap().clear();
            let mut full = json!({"projectId": "p1"});
            full.as_object_mut()
                .unwrap()
                .extend(args.as_object().unwrap().clone());
            let r = update_project(ctx(ops.clone()), full).await;
            let calls = ops.0.lock().unwrap().clone();
            let upd = calls.iter().find(|(o, _)| o == "project_update");
            match sent {
                Some((field, want)) => {
                    r.unwrap_or_else(|e| panic!("{args}: {}", e.public));
                    assert_eq!(upd.unwrap().1[field], want, "{args}");
                }
                None => {
                    let e = r.unwrap_err();
                    assert!(
                        e.public.contains(err) && !e.public.contains("ask the user"),
                        "{args}: {}",
                        e.public
                    );
                    assert!(upd.is_none(), "{args}");
                }
            }
        }
        // A board's folder: an open folder project over it is reused, else one is added; only a
        // board takes one, and only an absolute folder that exists.
        let boards = list_projects(ctx(ops.clone()), json!({"query": "board"}))
            .await
            .unwrap();
        assert_eq!(boards["projects"][0]["primaryFolder"], FOLDER);
        assert_eq!(boards["projects"][0]["description"], "Ship the board");
        // The project's own description comes before a board's headline.
        let notes = list_projects(ctx(ops.clone()), json!({"query": "notes"}))
            .await
            .unwrap();
        assert_eq!(notes["projects"][0]["description"], "Meeting notes");
        let parent = std::path::Path::new(FOLDER).parent().unwrap();
        let parent = parent.to_string_lossy().into_owned();
        for (args, err, folder_project) in [
            (
                json!({"projectId": "p2", "primaryFolder": format!("{FOLDER}/")}),
                "",
                "p1",
            ),
            (
                json!({"projectId": "p2", "primaryFolder": parent}),
                "",
                "p3",
            ),
            // A closed folder project is reused, not duplicated.
            (
                json!({"projectId": "p2", "primaryFolder": format!("{FOLDER}/src")}),
                "",
                "p8",
            ),
            (
                json!({"projectId": "p1", "primaryFolder": FOLDER}),
                "for boards",
                "",
            ),
            (
                json!({"projectId": "p2", "primaryFolder": "relative"}),
                "absolute",
                "",
            ),
            (
                json!({"projectId": "p2", "primaryFolder": format!("{FOLDER}/missing-folder")}),
                "does not exist",
                "",
            ),
        ] {
            ops.0.lock().unwrap().clear();
            let r = update_project(ctx(ops.clone()), args.clone()).await;
            let calls = ops.0.lock().unwrap().clone();
            let upd = calls.iter().find(|(o, _)| o == "project_update");
            if err.is_empty() {
                assert!(r.is_ok(), "{args}: {r:?}");
                assert_eq!(
                    upd.unwrap().1["primaryFolderProjectId"],
                    folder_project,
                    "{args}"
                );
                assert_eq!(
                    calls.iter().any(|(o, _)| o == "project_create"),
                    folder_project == "p3",
                    "{args}: a folder project is added only when none is open over it"
                );
            } else {
                assert!(r.unwrap_err().public.contains(err), "{args}");
                assert!(upd.is_none(), "{args}");
            }
        }
        // The repository tools hand their arguments to the repository ops, with the caller's chat.
        repo_locations(ctx(ops.clone()), json!({"query": "helm"}))
            .await
            .unwrap_err();
        let _ = update_repo(
            ctx(ops.clone()),
            json!({"repoId": "r", "expectedRevision": 1}),
        )
        .await;
        let _ = worktree_status(ctx(ops.clone()), json!({})).await;
        let _ = register_checkout(ctx(ops.clone()), json!({"repoId": "x"})).await;
        let calls = ops.0.lock().unwrap().clone();
        let call = |op: &str| calls.iter().rev().find(|(o, _)| o == op).unwrap().1.clone();
        assert_eq!(call("repo_list"), json!({"query": "helm", "chatId": "c"}));
        assert_eq!(call("repo_update")["expectedRevision"], 1);
        assert_eq!(call("worktree_status"), json!({"chatId": "c"}));
        assert_eq!(call("repo_register"), json!({"chatId": "c", "repoId": "x"}));
    }

    #[tokio::test]
    async fn an_edit_to_the_repository_list_is_filed_for_undo() {
        use helm_core::db::{Database, MigrationRegistry};
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        reg.initializer("settings-changes", crate::settings::init);
        let db = Arc::new(Database::open(&dir.path().join("t.db"), &reg).unwrap());
        let mut services = helm_ipc::Services::new();
        services.insert(db.clone());
        let services = Arc::new(services);
        let ops = Arc::new(FakeOps(Mutex::new(Vec::new())));
        let with_db = || {
            let mut c = ctx(ops.clone());
            c.services = services.clone();
            c
        };
        let r = update_repo(with_db(), json!({"repoId": "r", "expectedRevision": 1}))
            .await
            .unwrap();
        assert!(r["undo"].as_str().unwrap().contains("Undo"), "{r}");
        let r = register_checkout(with_db(), json!({})).await.unwrap();
        assert!(r["undo"].is_string(), "{r}");
        let row = |n: i64| -> (String, String, String) {
            db.snapshot(|tx| {
                tx.query_row(
                    "SELECT key, before, after FROM settings_changes ORDER BY id LIMIT 1 OFFSET ?1",
                    [n],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
            })
            .unwrap()
        };
        let rows = [row(0), row(1)];
        assert_eq!(
            rows,
            [
                (
                    "repositories".to_owned(),
                    r#"{"r":{"edits":0}}"#.to_owned(),
                    r#"{"r":{"edits":1}}"#.to_owned()
                ),
                (
                    "repositories".to_owned(),
                    r#"{"r":{"edits":1}}"#.to_owned(),
                    r#"{"r":{"edits":2}}"#.to_owned()
                ),
            ]
        );
    }
}
