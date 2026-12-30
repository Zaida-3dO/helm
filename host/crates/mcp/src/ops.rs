//! The `api` ops Settings → MCP uses. The main window's saves take the revision when it
//! sends one; agents go through [`crate::admin`] instead, which always requires it.
//!
//! | op | class | args → result |
//! |---|---|---|
//! | `mcp_config_get` | blocking | `{}` → [`McpEditorSnapshot`] |
//! | `mcp_server_save` | maintenance | [`McpServerSaveArgs`] → [`McpEditorSnapshot`] (add, or replace the same id) |
//! | `mcp_server_remove` | maintenance | [`McpServerRemoveArgs`] → [`McpEditorSnapshot`] |
//! | `mcp_server_set_enabled` | maintenance | [`McpServerEnableArgs`] → [`McpEditorSnapshot`] |
//!
//! | `mcp_server_test` | blocking | [`McpServerTestArgs`](crate::probe::McpServerTestArgs) → [`TestOutcome`](crate::probe::TestOutcome) (connects once, saves nothing) |
//! | `mcp_presets_list` | blocking | `{}` → [`McpPreset`](crate::presets::McpPreset)`[]` |
//! | `mcp_servers_status` | blocking | `{}` → [`ServerStatus`](crate::status::ServerStatus)`[]` |
//! | `mcp_chat_problems` | blocking | `{chatId}` → [`ChatMcpProblem`](crate::chat_problems::ChatMcpProblem)`[]` (the chat's servers it cannot use, with reason words) |
//! | `mcp_broker_doctor` | blocking | `{serverId}` → [`DoctorOutcome`](crate::doctor::DoctorOutcome) (the browser server's own checks; listed in [`crate::doctor`]) |
//! | `mcp_find_browsers` | blocking | `{}` → `{label, path}``[]` (the usual browser programs this PC has: plain path checks, nothing runs; empty on non-Windows) |
//! | `mcp_copy_export` | blocking | `{}` → `{servers}` — this PC's servers with every secret value, saved id and file path blanked, for the same person's other PCs (served to them over the device link, see `helm_devices`) |
//! | `mcp_copy_import` | maintenance | `{servers, revision?}` → [`McpEditorSnapshot`]; servers copied from another PC: an id this PC has is skipped, and a blanked secret waits to be entered |
//! | `mcp_repo_servers_list` | blocking | `{}` → [`RepoServer`](crate::repo_gate::RepoServer)`[]` (seen since launch) |
//! | `mcp_repo_approve` | maintenance | `{file, name, hash}` → the list |
//! | `mcp_repo_revoke` | maintenance | `{file, name}` → the list |
//! | `mcp_google_*` | | the Google accounts block's ops, listed in [`crate::google`] |
//! | `mcp_oauth_connect` | blocking | `{serverId}` → [`OAuthStatus`](crate::types::OAuthStatus) — the browser sign-in for a remote server, listed in [`crate::oauth_ops`] |
//! | `mcp_oauth_status` | blocking | `{serverId}` → [`OAuthStatus`](crate::types::OAuthStatus) |
//! | `mcp_oauth_disconnect` | maintenance | `{serverId}` → `null` |
//!
//! Every save emits the `mcp_config {revision}` event (a signal to re-read).

use crate::config::{McpStore, StoreError};
use crate::repo_gate::RepoGate;
use crate::types::*;
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use serde_json::Value;

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("mcp_config_get", OpClass::Blocking, config_get)
        .blocking("mcp_server_save", OpClass::Maintenance, server_save)
        .blocking("mcp_server_remove", OpClass::Maintenance, server_remove)
        .blocking(
            "mcp_server_set_enabled",
            OpClass::Maintenance,
            server_set_enabled,
        )
        .blocking("mcp_server_test", OpClass::Blocking, server_test)
        .blocking("mcp_presets_list", OpClass::Blocking, |_, _| {
            to_value(&crate::presets::presets())
        })
        .blocking("mcp_servers_status", OpClass::Blocking, |ctx, _| {
            let st = ctx.services.need::<crate::status::McpStatusStore>()?;
            // What the active profile's chats last said; with no profiles, the newest of any.
            let active = ctx
                .services
                .get::<helm_core::db::Database>()
                .and_then(|db| crate::google::active_profile(&db));
            to_value(&match active {
                Some(p) => st.list_for(&p),
                None => st.list(),
            })
        })
        .blocking("mcp_chat_problems", OpClass::Blocking, |ctx, args| {
            let a: ChatProblemsArgs = parse(args)?;
            to_value(&crate::chat_problems::problems(&ctx.services, &a.chat_id))
        })
        .blocking("mcp_broker_doctor", OpClass::Blocking, |ctx, args| {
            let a: crate::doctor::DoctorArgs = parse(args)?;
            let st = ctx.services.need::<McpStore>()?;
            to_value(&crate::doctor::run(&st, &a.server_id))
        })
        .blocking("mcp_find_browsers", OpClass::Blocking, |_, args| {
            if !(args.is_null() || args.as_object().is_some_and(|o| o.is_empty())) {
                return Err(ApiError::bad_args("mcp_find_browsers takes no arguments."));
            }
            to_value(&find_browsers())
        })
        .blocking("mcp_repo_servers_list", OpClass::Blocking, |ctx, _| {
            to_value(&ctx.services.need::<RepoGate>()?.seen())
        })
        .blocking("mcp_repo_approve", OpClass::Maintenance, |ctx, args| {
            let a: RepoApproveArgs = parse(args)?;
            let g = ctx.services.need::<RepoGate>()?;
            g.approve(&a.file, &a.name, &a.hash)
                .map_err(|e| ApiError::bad_args(e.0))?;
            to_value(&g.seen())
        })
        .blocking("mcp_repo_revoke", OpClass::Maintenance, |ctx, args| {
            let a: RepoRevokeArgs = parse(args)?;
            let g = ctx.services.need::<RepoGate>()?;
            g.revoke(&a.file, &a.name)
                .map_err(|e| ApiError::internal(e.0))?;
            to_value(&g.seen())
        })
        .blocking(
            crate::far_browser::RUN_OP,
            OpClass::Blocking,
            crate::far_browser::run,
        )
        .blocking("mcp_copy_export", OpClass::Blocking, |ctx, args| {
            if !(args.is_null() || args.as_object().is_some_and(|o| o.is_empty())) {
                return Err(ApiError::bad_args("mcp_copy_export takes no arguments."));
            }
            let st = ctx.services.need::<McpStore>()?;
            Ok(serde_json::json!({ "servers": st.export_copy().map_err(api_error)? }))
        })
        .blocking("mcp_copy_import", OpClass::Maintenance, |ctx, args| {
            let a: CopyImportArgs = parse(args)?;
            let st = ctx.services.need::<McpStore>()?;
            to_value(
                &st.import_copy(&a.servers, a.revision.as_deref())
                    .map_err(api_error)?,
            )
        });
    crate::google::register_ops(reg);
    crate::oauth_ops::register_ops(reg);
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RepoApproveArgs {
    file: String,
    name: String,
    hash: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RepoRevokeArgs {
    file: String,
    name: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChatProblemsArgs {
    chat_id: String,
}

/// The servers Settings → MCP copied from another PC, as [`McpStore::export_copy`] sends them.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CopyImportArgs {
    #[serde(default)]
    revision: Option<String>,
    servers: Vec<McpServer>,
}

pub(crate) fn api_error(e: StoreError) -> ApiError {
    match e {
        StoreError::Invalid(m) => ApiError::bad_args(m),
        StoreError::Conflict(m) => ApiError::conflict(m),
        StoreError::Unavailable(m) => ApiError::internal(m),
    }
}

fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
}

fn parse<T: for<'de> serde::Deserialize<'de>>(args: Value) -> Result<T, ApiError> {
    serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))
}

fn config_get(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    if !(args.is_null() || args.as_object().is_some_and(|o| o.is_empty())) {
        return Err(ApiError::bad_args("mcp_config_get takes no arguments."));
    }
    let st = ctx.services.need::<McpStore>()?;
    to_value(&st.snapshot().map_err(api_error)?)
}

pub(crate) fn save(st: &McpStore, a: McpServerSaveArgs) -> Result<McpEditorSnapshot, StoreError> {
    st.mutate(a.revision.as_deref(), |list| {
        match list.iter_mut().find(|s| s.id == a.server.id) {
            Some(slot) => *slot = a.server,
            None => list.push(a.server),
        }
        Ok(())
    })
}

fn server_save(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: McpServerSaveArgs = parse(args)?;
    let st = ctx.services.need::<McpStore>()?;
    to_value(&save(&st, a).map_err(api_error)?)
}

fn server_test(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: crate::probe::McpServerTestArgs = parse(args)?;
    let st = ctx.services.need::<McpStore>()?;
    let resolved = st.resolve_draft(&a.server);
    to_value(&crate::probe::test_resolved(&a.server, &resolved))
}

fn server_remove(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: McpServerRemoveArgs = parse(args)?;
    let st = ctx.services.need::<McpStore>()?;
    let snap = st
        .mutate(a.revision.as_deref(), |list| {
            let n = list.len();
            list.retain(|s| s.id != a.server_id);
            if list.len() == n {
                return Err(StoreError::Invalid("That server no longer exists.".into()));
            }
            Ok(())
        })
        .map_err(api_error)?;
    to_value(&snap)
}

fn server_set_enabled(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let a: McpServerEnableArgs = parse(args)?;
    let st = ctx.services.need::<McpStore>()?;
    let snap = st
        .mutate(a.revision.as_deref(), |list| {
            let s = list
                .iter_mut()
                .find(|s| s.id == a.server_id)
                .ok_or_else(|| StoreError::Invalid("That server no longer exists.".into()))?;
            s.enabled = a.enabled;
            Ok(())
        })
        .map_err(api_error)?;
    to_value(&snap)
}

/// A browser program installed on this PC: what to call it in the form, and its executable.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserPath {
    pub label: String,
    pub path: String,
}

/// The usual browser install locations, each checked as a plain file. Nothing runs and nothing
/// is written: the answer is only the paths that exist. On other systems there is no standard
/// list to offer, so the form takes the path as typed.
#[cfg(windows)]
fn find_browsers() -> Vec<BrowserPath> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let mut out: Vec<BrowserPath> = Vec::new();
    let mut first = |label: &str, dirs: Vec<Option<String>>, leaf: &str| {
        for dir in dirs.into_iter().flatten() {
            let path = std::path::Path::new(&dir).join(leaf);
            if path.is_file() {
                out.push(BrowserPath {
                    label: label.into(),
                    path: path.display().to_string(),
                });
                return;
            }
        }
    };
    first(
        "Brave",
        vec![env("ProgramFiles"), env("LOCALAPPDATA")],
        r"BraveSoftware\Brave-Browser\Application\brave.exe",
    );
    first(
        "Chrome",
        vec![env("ProgramFiles"), env("ProgramFiles(x86)")],
        r"Google\Chrome\Application\chrome.exe",
    );
    first(
        "Edge",
        vec![env("ProgramFiles"), env("ProgramFiles(x86)")],
        r"Microsoft\Edge\Application\msedge.exe",
    );
    out
}

#[cfg(not(windows))]
fn find_browsers() -> Vec<BrowserPath> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{hub, store};

    #[test]
    fn find_browsers_only_offers_files_that_exist() {
        for b in find_browsers() {
            assert!(
                ["Brave", "Chrome", "Edge"].contains(&b.label.as_str()),
                "{}",
                b.label
            );
            assert!(std::path::Path::new(&b.path).is_file(), "{}", b.path);
        }
        #[cfg(not(windows))]
        assert!(find_browsers().is_empty());
    }

    #[test]
    fn the_user_may_set_the_opt_in_and_replace_by_id() {
        let d = tempfile::tempdir().unwrap();
        let st = store(d.path());
        let mut s = hub("tok");
        s.transport.url = Some("http://10.20.30.7:8080/mcp".into());
        s.allow_private_http = true;
        let snap = save(
            &st,
            McpServerSaveArgs {
                revision: None,
                server: s.clone(),
            },
        )
        .unwrap();
        assert_eq!(snap.servers.len(), 1);
        s.name = "Renamed".into();
        // Keep the saved secret by sending its id back.
        s.transport.headers = snap.servers[0].transport.headers.clone();
        let snap2 = save(
            &st,
            McpServerSaveArgs {
                revision: Some(snap.revision),
                server: s,
            },
        )
        .unwrap();
        assert_eq!(snap2.servers.len(), 1);
        assert_eq!(snap2.servers[0].name, "Renamed");
        let (_, r) = st.resolve_enabled(&|_| None).unwrap();
        assert_eq!(r[0].headers["Authorization"], "Bearer tok");
    }

    #[test]
    fn errors_map_to_api_codes() {
        assert_eq!(api_error(StoreError::Conflict("x".into())).code, "conflict");
        assert_eq!(api_error(StoreError::Invalid("x".into())).code, "bad_args");
    }
}
