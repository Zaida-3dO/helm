//! Helm's MCP client, host side.
//!
//! | Module | What |
//! |---|---|
//! | [`types`] | the server model and value references |
//! | [`validate`] | server rules and the plain-http address rule |
//! | [`config`] | the stored file, revisions, credential-backed literals, resolution |
//! | [`admin`] | the `app_` MCP admin tool bodies |
//! | `ops` | the Settings → MCP `api` ops |
//! | [`lines`] | the `mcp_config` start line and re-send, and `mcp_status` from workers |
//! | [`memory`] | one tool call to the hub's memory server from the host (Settings' memory lists) |
//! | [`probe`] | Settings → MCP's Test connection: one handshake and a tool count |
//! | [`presets`] | Agent Standup, Home Assistant, hub, Google accounts and built-in browser presets |
//! | [`doctor`] | the browser server's own checks, shown as its status row in Settings → MCP |
//! | [`far_browser`] | a browser call run on the PC the user is at, over the device link |
//! | [`fresh_path`] | finding a program installed after Helm started, on the system's PATH as it is now |
//! | [`google`] | several Google accounts through `workspace-mcp`: the account list, sign-in and the permission level |
//! | [`google_sign_in`] | the Approve card an agent files to start a Google sign-in in the user's browser |
//! | [`oauth`] | a reusable OAuth 2.x client: metadata discovery, dynamic registration, PKCE sign-in over a loopback redirect, tokens kept in the credential store |
//! | [`oauth_ops`] | the Settings → MCP sign-in ops built on it: Connect, its status, Disconnect, and the worker's one-time ask for a fresh header |
//! | [`owner_step`] | approving one step in the user's own browser from a card: the card, the one-time grant Helm mints on Approve, and the retry through the chat's worker |
//! | [`repo_gate`] | the repository-server gate and its seeding from Claude Code |
//! | [`server_change`] | the Approve card for MCP changes only the user may make: a refused server change, a person's own secret value, the Gmail and Calendar level |
//! | [`status`] | the newest per-server status across workers (MC3) |
//! | [`tools`] | their registration with the host-tool registry |
//! | [`unencrypted`] | the notice and Undo when a chat turns on "Allow unencrypted on my network" |
//! | [`bindings`] | generated TypeScript in `ui/src/api/generated/mcp/` |
//!
//! The app adds one `helm_mcp::register_worker_lines` line once the chats actor routes worker
//! lines through the host-tools registry; the launch flags are the host-tools crate's.

pub mod admin;
pub mod bindings;
pub mod chat_problems;
pub mod config;
pub mod doctor;
pub mod far_browser;
pub mod fresh_path;
pub mod gmail;
pub mod google;
pub mod google_sign_in;
pub mod lines;
pub mod memory;
pub mod oauth;
pub mod oauth_ops;
mod ops;
pub mod owner_step;
pub mod presets;
pub mod probe;
pub mod repo_gate;
pub mod server_change;
pub mod settings_key;
pub mod status;
pub mod tools;
pub mod types;
pub mod unencrypted;
pub mod validate;

pub use config::{McpStore, StoreError};
pub use lines::register_worker_lines;
pub use ops::register_ops;
pub use repo_gate::{LaunchGate, RepoGate};
pub use status::McpStatusStore;
pub use tools::register_host_tools;
pub use types::*;

use helm_core::credentials::CredentialStore;
use helm_core::profile::Profile;
use helm_ipc::{AppEvent, EventSink, Services};
use helm_platform::Platform;
use std::sync::Arc;

/// The shared [`McpStore`], with its change signal wired to the `mcp_config` event.
pub fn register_services(services: &mut Services, events: &Arc<dyn EventSink>) {
    let (Some(profile), Some(platform)) = (services.get::<Profile>(), services.get::<Platform>())
    else {
        return;
    };
    let creds = CredentialStore::new(
        &profile.path("credentials"),
        &profile.hash,
        platform.keychain.clone(),
    );
    let store = Arc::new(McpStore::new(&profile.dir, creds));
    // A hub memory server saved before chats had a person gets the header that names it. Nothing
    // listens yet and no worker is running, so this needs no announcement; a failure only leaves
    // chats acting as this PC's own person.
    let _ = store.add_person_headers();
    services.insert(Arc::new(owner_step::StepAnswers::default()));
    services.insert(Arc::new(far_browser::FarBrowsers::default()));
    let status = Arc::new(McpStatusStore::default());
    let ev = events.clone();
    let st = status.clone();
    let weak = Arc::downgrade(&store);
    let cell = Arc::new(lines::ServicesCell::default());
    let cell2 = cell.clone();
    store.on_change(move |rev| {
        cell2.broadcast();
        if let Some(s) = weak.upgrade() {
            if let Ok(list) = s.load() {
                st.retain(&list.into_iter().map(|x| x.id).collect::<Vec<_>>());
            }
        }
        ev.emit(AppEvent::new("mcp_config").with("revision", rev));
    });
    // The chat tools ask which of a chat's servers are not connected through the host-tools
    // trait; the answer reads the app's Services back out of the cell above.
    services.insert(Arc::new(helm_hosttools::McpChatProblemsGate(Arc::new(
        chat_problems::ThroughWorkerServices(cell.clone()),
    ))));
    services.insert(store);
    services.insert(status);
    services.insert(cell);
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|h| !h.is_empty())
        .map(std::path::PathBuf::from);
    services.insert(Arc::new(RepoGate::new(&profile.dir, home)));
}
