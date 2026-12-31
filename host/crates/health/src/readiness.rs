//! What the Health rows take from Settings → MCP's own readiness words (`readiness.ts` in the
//! window): whether a tool server is ready, off, or waiting on the person, and the sentence that
//! says so. The pane keeps its own copy (it also offers the action buttons); the Health rows need
//! the state and the reason only.

use crate::{why_text, Scrub};
use helm_mcp::presets::McpPreset;
use helm_mcp::status::{ServerState, ServerStatus};
use helm_mcp::types::{McpServer, RefKind, TransportKind};

/// The preset a Google accounts server is made from.
pub const GOOGLE_PRESET: &str = "google_accounts";
/// The built-in browser server (the broker on this PC). Its settings are the user's alone.
pub const BROKER_PRESET: &str = "browser_broker";
/// The environment row holding a browser's program path, named after the browser the way the
/// broker builds it: upper-cased, dashes written as underscores.
pub const BROKER_NAME_KEY: &str = "BROKER_ATTACHED_BROWSERS";
const BROKER_EXTENSION_KEY: &str = "BROKER_ATTACHED_EXTENSION_ID";

/// The env names a legacy Google server kept its own sign-in client in. A server carrying them
/// keeps the external bridge program; every other Google server is served by Helm's own tools.
const GOOGLE_CLIENT_ENV: [&str; 2] = ["GOOGLE_OAUTH_CLIENT_ID", "GOOGLE_OAUTH_CLIENT_SECRET"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadinessState {
    Off,
    Ready,
    Inactive,
}

/// The state and the reason; the pane's action buttons are not the Health rows' business.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Readiness {
    pub state: ReadinessState,
    pub reason: String,
}

fn preset_of<'a>(s: &McpServer, presets: &'a [McpPreset]) -> Option<&'a McpPreset> {
    let id = s.preset.as_deref()?;
    presets.iter().find(|p| p.id == id)
}

fn is_broker_server(s: &McpServer) -> bool {
    s.preset.as_deref() == Some(BROKER_PRESET)
}

/// A saved row the broker can use: an environment or file reference, or a literal with a typed
/// or already-sealed value. An empty literal row waits.
fn row_filled(r: Option<&helm_mcp::types::ValueRef>) -> bool {
    match r {
        None => false,
        Some(r) => {
            let typed = r.value.as_deref().is_some_and(|v| !v.is_empty());
            if r.kind == RefKind::Literal {
                typed || r.secret_id.is_some()
            } else {
                typed
            }
        }
    }
}

fn token_missing(s: &McpServer, presets: &[McpPreset]) -> bool {
    let Some(p) = preset_of(s, presets) else {
        return false;
    };
    if s.transport.kind == TransportKind::Stdio {
        return false;
    }
    let want = p.token_header.to_lowercase();
    let h = s
        .transport
        .headers
        .iter()
        .find(|(k, _)| k.to_lowercase() == want)
        .map(|(_, v)| v);
    match h {
        None => true,
        Some(r) => {
            r.kind == RefKind::Literal
                && r.secret_id.is_none()
                && r.value.as_deref().is_none_or(str::is_empty)
        }
    }
}

/// A program preset names environment values the user types in (a sign-in client's id and secret).
fn env_missing(s: &McpServer, presets: &[McpPreset]) -> bool {
    let Some(p) = preset_of(s, presets) else {
        return false;
    };
    if p.secret_env.is_empty() || s.transport.kind != TransportKind::Stdio {
        return false;
    }
    // A Google accounts server keeps its sign-in client in its own dialog, not in the environment.
    if p.id == GOOGLE_PRESET || p.id == BROKER_PRESET {
        return false;
    }
    let env = &s.transport.env;
    p.secret_env.iter().any(|k| match env.get(k.as_str()) {
        None => true,
        Some(r) => {
            let typed = r.value.as_deref().is_some_and(|v| !v.is_empty());
            if r.kind == RefKind::Literal {
                r.secret_id.is_none() && !typed
            } else {
                !typed
            }
        }
    })
}

/// A `--env-file` argument (with or without `-if-exists`, with or without `=value`).
fn is_env_file_arg(a: &str) -> bool {
    let Some(rest) = a.strip_prefix("--env-file") else {
        return false;
    };
    let rest = rest.strip_prefix("-if-exists").unwrap_or(rest);
    rest.is_empty() || rest.starts_with('=')
}

/// What a browser-preset server still needs before the broker can run beside your browser: a
/// browser name, its extension id, and the path of that browser's program (named after the
/// browser). The connect token is optional. `None` when nothing is missing, and when the program
/// is started with an env file: its settings are in that file, which this page does not read.
fn broker_missing(s: &McpServer) -> Option<&'static str> {
    if s.transport.kind != TransportKind::Stdio {
        return None;
    }
    if s.transport.args.iter().any(|a| is_env_file_arg(a)) {
        return None;
    }
    let env = &s.transport.env;
    if !row_filled(env.get(BROKER_NAME_KEY)) {
        return Some("Needs your browser's name.");
    }
    if !row_filled(env.get(BROKER_EXTENSION_KEY)) {
        return Some("Needs your browser's extension id.");
    }
    let path_row = env
        .keys()
        .find(|k| k.starts_with("BROKER_BROWSER_") && k.ends_with("_PATH"));
    match path_row.and_then(|k| env.get(k)) {
        Some(r) if row_filled(Some(r)) => None,
        _ => Some("Needs your browser's program path."),
    }
}

/// The calendar level the server's own arguments ask for, as the host reads it: absent is off,
/// an unrecognised value is `None` (the host guesses nothing).
fn calendar_in_args(s: &McpServer) -> Option<&'static str> {
    let args: &[String] = if s.transport.kind == TransportKind::Stdio {
        &s.transport.args
    } else {
        &[]
    };
    let mut value: Option<&str> = None;
    for a in args {
        if a == "calendar" || a.starts_with("calendar:") {
            value = Some(a);
        }
    }
    if value.is_none() {
        for a in args {
            if let Some(joined) = a.strip_prefix("--permissions=") {
                if let Some(part) = joined
                    .split(',')
                    .find(|v| *v == "calendar" || v.starts_with("calendar:"))
                {
                    value = Some(part);
                    break;
                }
            }
        }
    }
    let value = value?;
    Some(match value {
        "calendar:readonly" => "readonly",
        "calendar:full" => "edit_events",
        "calendar" => return None,
        _ => return None,
    })
}

/// The env names a legacy Google server kept its own sign-in client in; carrying them keeps the
/// external bridge program.
fn keeps_bridge(s: &McpServer) -> bool {
    s.transport.kind == TransportKind::Stdio
        && s.transport
            .args
            .first()
            .is_some_and(|a| a.starts_with("workspace-mcp"))
        && GOOGLE_CLIENT_ENV
            .iter()
            .all(|k| s.transport.env.contains_key(*k))
}

/// Whether a bridge process runs for this Google server: either it carries its own client env,
/// or its arguments ask for a calendar level the host knows and is not off.
pub fn runs_bridge(s: &McpServer) -> bool {
    if keeps_bridge(s) {
        return true;
    }
    matches!(calendar_in_args(s), Some("readonly" | "edit_events"))
}

/// Whether this is the Google accounts preset (the mail row's own check).
pub fn is_google_server(s: &McpServer) -> bool {
    s.preset.as_deref() == Some(GOOGLE_PRESET)
}

/// A server's readiness as the MCP pane reads it. `status` is what this PC's last check said,
/// `None` while nothing has; the Health rows pass no sign-in state, so a browser-signed-in server
/// reads as needing its browser, as the pane does before its dialog answers. A failure's own error
/// text goes out as it came, or as the fixed sentence, by the [`Scrub`].
pub fn server_readiness(
    s: &McpServer,
    status: Option<&ServerStatus>,
    presets: &[McpPreset],
    scrub: Scrub,
) -> Readiness {
    let browser_sign_in = s.transport.kind != TransportKind::Stdio && s.transport.oauth.is_some();
    let ready = |reason: &str| Readiness {
        state: ReadinessState::Ready,
        reason: reason.to_owned(),
    };
    let inactive = |reason: &str| Readiness {
        state: ReadinessState::Inactive,
        reason: reason.to_owned(),
    };
    if !s.enabled {
        return Readiness {
            state: ReadinessState::Off,
            reason: "Turned off: chats do not use this server.".to_owned(),
        };
    }
    // A Google accounts server with no bridge of its own is served by Helm's own Gmail tools:
    // no process starts, no connection is made, and the row says what answers for it.
    if is_google_server(s) && !runs_bridge(s) {
        return ready("Built in: served by Helm.");
    }
    if status.is_some_and(|x| x.state == ServerState::Native) {
        return inactive(
            "Claude Code already loads this server natively, so Helm leaves it to Claude Code.",
        );
    }
    // A browser-signed-in server needs you, not a token field: say so before the token rules.
    if browser_sign_in && status.is_none_or(|x| x.state != ServerState::Connecting) {
        return inactive("Needs you to connect in your browser.");
    }
    // The broker runs beside your own browser: it needs the browser named, its extension id and
    // that browser's program path. The connect token is optional, so it is never asked for here.
    if is_broker_server(s) {
        if let Some(miss) = broker_missing(s) {
            return inactive(miss);
        }
    }
    if token_missing(s, presets) {
        return inactive("Needs its token.");
    }
    if env_missing(s, presets) {
        return inactive("Needs its client id and secret.");
    }
    match status.map(|x| x.state) {
        Some(ServerState::Failed) => {
            let err = status.and_then(|x| x.error.as_deref());
            let reason =
                why_text(scrub, err).unwrap_or_else(|| "The last connection failed.".to_owned());
            inactive(&reason)
        }
        Some(ServerState::SigninRequired) => {
            if browser_sign_in {
                inactive("Needs you to sign in again.")
            } else {
                inactive("Needs you to sign in.")
            }
        }
        Some(ServerState::Connected) => {
            let reason = match status.and_then(|x| x.tool_count) {
                Some(n) => format!("Connected · {n} tools"),
                None => "Connected".to_owned(),
            };
            ready(&reason)
        }
        Some(ServerState::Connecting) => ready("Connecting…"),
        _ => ready("Ready: connects when a chat first uses it."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_mcp::types::{OAuthConfig, ValueRef};
    use std::collections::BTreeMap;

    fn server(over: impl FnOnce(&mut McpServer)) -> McpServer {
        let mut s = McpServer {
            id: "github".into(),
            name: "GitHub".into(),
            enabled: true,
            allow_private_http: false,
            preset: None,
            transport: helm_mcp::types::Transport {
                kind: TransportKind::Stdio,
                command: Some("gh".into()),
                args: vec![],
                env: BTreeMap::new(),
                url: None,
                headers: BTreeMap::new(),
                oauth: None,
            },
        };
        over(&mut s);
        s
    }

    fn status(state: ServerState) -> ServerStatus {
        ServerStatus {
            server_id: "github".into(),
            state,
            error: None,
            tool_count: None,
            at: NOW,
        }
    }

    const NOW: i64 = 1_800_000_000_000;

    #[test]
    fn the_rows_read_the_panes_own_readiness_words() {
        let preset = McpPreset {
            id: "some_program".into(),
            name: "Some program".into(),
            description: String::new(),
            transport: TransportKind::Stdio,
            url_placeholder: String::new(),
            token_header: "Authorization".into(),
            token_prefix: "Bearer ".into(),
            suggest_private_http: false,
            expect_tools: vec![],
            guidance: String::new(),
            command: None,
            args: vec![],
            secret_env: vec!["CLIENT_ID".into(), "CLIENT_SECRET".into()],
            draft_env: vec![],
        };
        let presets = [preset];
        // Ready, off, and each waiting-on-you sentence.
        let idle = server_readiness(&server(|_| {}), None, &presets, Scrub::Keep);
        assert_eq!(idle.state, ReadinessState::Ready);
        assert_eq!(idle.reason, "Ready: connects when a chat first uses it.");
        let off = server_readiness(&server(|s| s.enabled = false), None, &presets, Scrub::Keep);
        assert_eq!(off.state, ReadinessState::Off);
        assert_eq!(off.reason, "Turned off: chats do not use this server.");
        let failed = server_readiness(
            &server(|_| {}),
            Some(&{
                let mut st = status(ServerState::Failed);
                st.error = Some("It dropped.".into());
                st
            }),
            &presets,
            Scrub::Keep,
        );
        assert_eq!(failed.state, ReadinessState::Inactive);
        assert_eq!(failed.reason, "It dropped.");
        let failed_plain = server_readiness(
            &server(|_| {}),
            Some(&status(ServerState::Failed)),
            &presets,
            Scrub::Keep,
        );
        assert_eq!(failed_plain.reason, "The last connection failed.");
        let signin = server_readiness(
            &server(|_| {}),
            Some(&status(ServerState::SigninRequired)),
            &presets,
            Scrub::Keep,
        );
        assert_eq!(signin.reason, "Needs you to sign in.");
        let connected = server_readiness(
            &server(|_| {}),
            Some(&{
                let mut st = status(ServerState::Connected);
                st.tool_count = Some(3);
                st
            }),
            &presets,
            Scrub::Keep,
        );
        assert_eq!(connected.reason, "Connected · 3 tools");
        assert_eq!(
            server_readiness(
                &server(|_| {}),
                Some(&status(ServerState::Connecting)),
                &presets,
                Scrub::Keep
            )
            .reason,
            "Connecting…"
        );
        assert_eq!(
            server_readiness(
                &server(|_| {}),
                Some(&status(ServerState::Native)),
                &presets,
                Scrub::Keep
            )
            .reason,
            "Claude Code already loads this server natively, so Helm leaves it to Claude Code."
        );
    }

    #[test]
    fn a_server_waiting_on_its_token_client_or_browser_says_which() {
        // A program preset's two environment values: both typed, one missing, one sealed.
        let with_env = |filled: &[&str]| {
            server(|s| {
                s.preset = Some("some_program".into());
                for k in filled {
                    s.transport.env.insert(
                        (*k).to_owned(),
                        ValueRef {
                            kind: RefKind::Literal,
                            value: Some("v".into()),
                            secret_id: None,
                            prefix: None,
                            profiles: BTreeMap::new(),
                        },
                    );
                }
            })
        };
        let presets = [McpPreset {
            id: "some_program".into(),
            name: "Some program".into(),
            description: String::new(),
            transport: TransportKind::Stdio,
            url_placeholder: String::new(),
            token_header: "Authorization".into(),
            token_prefix: "Bearer ".into(),
            suggest_private_http: false,
            expect_tools: vec![],
            guidance: String::new(),
            command: None,
            args: vec![],
            secret_env: vec!["CLIENT_ID".into(), "CLIENT_SECRET".into()],
            draft_env: vec![],
        }];
        assert_eq!(
            server_readiness(&with_env(&[]), None, &presets, Scrub::Keep).reason,
            "Needs its client id and secret."
        );
        assert_eq!(
            server_readiness(&with_env(&["CLIENT_ID"]), None, &presets, Scrub::Keep).reason,
            "Needs its client id and secret."
        );
        assert_eq!(
            server_readiness(
                &with_env(&["CLIENT_ID", "CLIENT_SECRET"]),
                None,
                &presets,
                Scrub::Keep
            )
            .state,
            ReadinessState::Ready
        );
        // A literal kept under a secret id counts as filled.
        let sealed = server(|s| {
            s.preset = Some("some_program".into());
            for k in ["CLIENT_ID", "CLIENT_SECRET"] {
                s.transport.env.insert(
                    (*k).to_owned(),
                    ValueRef {
                        kind: RefKind::Literal,
                        value: None,
                        secret_id: Some("sec".into()),
                        prefix: None,
                        profiles: BTreeMap::new(),
                    },
                );
            }
        });
        assert_eq!(
            server_readiness(&sealed, None, &presets, Scrub::Keep).state,
            ReadinessState::Ready
        );
        // A token header with no value waits; one with a value is ready.
        let http = |headers: Vec<(&str, ValueRef)>| {
            server(|s| {
                s.transport.kind = TransportKind::Http;
                s.transport.url = Some("http://127.0.0.1:9/".into());
                s.transport.headers = headers
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect();
            })
        };
        let empty_literal = || ValueRef {
            kind: RefKind::Literal,
            value: Some(String::new()),
            secret_id: None,
            prefix: None,
            profiles: BTreeMap::new(),
        };
        let token_preset = [McpPreset {
            id: "github".into(),
            name: "GitHub".into(),
            description: String::new(),
            transport: TransportKind::Http,
            url_placeholder: String::new(),
            token_header: "Authorization".into(),
            token_prefix: "Bearer ".into(),
            suggest_private_http: false,
            expect_tools: vec![],
            guidance: String::new(),
            command: None,
            args: vec![],
            secret_env: vec![],
            draft_env: vec![],
        }];
        let mut s = http(vec![]);
        s.preset = Some("github".into());
        assert_eq!(
            server_readiness(&s, None, &token_preset, Scrub::Keep).reason,
            "Needs its token."
        );
        let mut s = http(vec![("authorization", empty_literal())]);
        s.preset = Some("github".into());
        assert_eq!(
            server_readiness(&s, None, &token_preset, Scrub::Keep).reason,
            "Needs its token."
        );
        let mut s = http(vec![(
            "Authorization",
            ValueRef {
                kind: RefKind::Literal,
                value: Some("tok".into()),
                secret_id: None,
                prefix: None,
                profiles: BTreeMap::new(),
            },
        )]);
        s.preset = Some("github".into());
        assert_eq!(
            server_readiness(&s, None, &token_preset, Scrub::Keep).state,
            ReadinessState::Ready
        );
        // A browser-signed-in server needs its browser, before the token rules.
        let browser = server(|s| {
            s.transport.kind = TransportKind::Http;
            s.transport.url = Some("http://127.0.0.1:9/".into());
            s.transport.oauth = Some(OAuthConfig::default());
        });
        assert_eq!(
            server_readiness(&browser, None, &presets, Scrub::Keep).reason,
            "Needs you to connect in your browser."
        );
        assert_eq!(
            server_readiness(
                &browser,
                Some(&status(ServerState::Connecting)),
                &presets,
                Scrub::Keep
            )
            .state,
            ReadinessState::Ready
        );
        // The broker: name, extension id and the browser's program path.
        let broker = |env: Vec<(&str, ValueRef)>| {
            server(|s| {
                s.preset = Some("browser_broker".into());
                s.transport.env = env.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
            })
        };
        let filled = |v: &str| ValueRef {
            kind: RefKind::Literal,
            value: Some(v.into()),
            secret_id: None,
            prefix: None,
            profiles: BTreeMap::new(),
        };
        assert_eq!(
            server_readiness(&broker(vec![]), None, &presets, Scrub::Keep).reason,
            "Needs your browser's name."
        );
        assert_eq!(
            server_readiness(
                &broker(vec![("BROKER_ATTACHED_BROWSERS", filled("brave"))]),
                None,
                &presets,
                Scrub::Keep
            )
            .reason,
            "Needs your browser's extension id."
        );
        assert_eq!(
            server_readiness(
                &broker(vec![
                    ("BROKER_ATTACHED_BROWSERS", filled("brave")),
                    ("BROKER_ATTACHED_EXTENSION_ID", filled("ext")),
                ]),
                None,
                &presets,
                Scrub::Keep
            )
            .reason,
            "Needs your browser's program path."
        );
        assert_eq!(
            server_readiness(
                &broker(vec![
                    ("BROKER_ATTACHED_BROWSERS", filled("brave")),
                    ("BROKER_ATTACHED_EXTENSION_ID", filled("ext")),
                    ("BROKER_BROWSER_BRAVE_PATH", filled("C:/brave.exe")),
                ]),
                None,
                &presets,
                Scrub::Keep
            )
            .state,
            ReadinessState::Ready
        );
        // Started with an env file, its settings are in that file: nothing is missing.
        let env_file = broker(vec![
            ("BROKER_ATTACHED_BROWSERS", filled("brave")),
            ("BROKER_ATTACHED_EXTENSION_ID", filled("ext")),
        ]);
        let mut env_file = env_file;
        env_file.transport.args = vec!["--env-file=settings.json".into()];
        assert_eq!(
            server_readiness(&env_file, None, &presets, Scrub::Keep).state,
            ReadinessState::Ready
        );
    }

    #[test]
    fn a_google_server_is_ready_when_helm_serves_it_and_needs_a_bridge_when_its_arguments_ask() {
        let google = |args: Vec<&str>, with_client_env: bool| {
            server(|s| {
                s.preset = Some(GOOGLE_PRESET.to_owned());
                s.transport.args = args.into_iter().map(str::to_owned).collect();
                if with_client_env {
                    for k in GOOGLE_CLIENT_ENV {
                        s.transport.env.insert(
                            (*k).to_owned(),
                            ValueRef {
                                kind: RefKind::Environment,
                                value: Some(k.into()),
                                secret_id: None,
                                prefix: None,
                                profiles: BTreeMap::new(),
                            },
                        );
                    }
                }
            })
        };
        // No bridge of its own: Helm's own tools serve it.
        assert_eq!(
            server_readiness(&google(vec![], false), None, &[], Scrub::Keep).reason,
            "Built in: served by Helm."
        );
        // Carrying its own client env keeps the bridge, so the token rules read on.
        assert_eq!(
            server_readiness(&google(vec![], true), None, &[], Scrub::Keep).state,
            ReadinessState::Ready
        );
        // A calendar argument the host knows starts the bridge too; a bare one the host guesses
        // nothing from, and an unrecognised level, do not.
        assert!(!runs_bridge(&google(vec!["--permissions=gmail"], false)));
        assert!(runs_bridge(&google(vec!["calendar:readonly"], false)));
        assert!(runs_bridge(&google(
            vec!["--permissions=calendar:full"],
            false
        )));
        assert!(!runs_bridge(&google(
            vec!["--permissions=calendar,drive"],
            false
        )));
        assert!(!runs_bridge(&google(vec!["calendar"], false)));
        assert!(runs_bridge(&google(vec!["workspace-mcp", "bridge"], true)));
    }
}
