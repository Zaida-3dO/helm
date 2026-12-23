//! Pairing this Helm with the hub by a one-time code.
//!
//! The person running the hub makes a code for one person on one computer; here it is typed in
//! once. The hub answers with a token of its own for this computer (and who it belongs to), so
//! nothing has to be copied between machines by hand. One op does the whole setup:
//!
//! 1. exchange the code for a token (`POST /pair`, plain http, private addresses only, like the
//!    line itself);
//! 2. seal the addresses, the token and the names the hub gave in the credential store, and wake
//!    the line so it connects with them;
//! 3. add (or refresh) the shared-memory server in Settings → MCP with the same token;
//! 4. link the home profile to the hub person (making the home profile from the person's name
//!    when there is none yet).
//!
//! The token is never returned, logged or shown again. A code works once: when the hub has
//! heard it and refused it, the other address is not tried.
//!
//! Op: `hub_pair {address, fallback?, code}` → `{connection, personId, personName, machineId,
//! machineName, memoryServer, profileId}`. The op and an approved `app_stage_settings`
//! ([`crate::setup`]) both pair through [`pair_with`]; the staged one names the person and
//! computer it expects, and nothing is saved when the hub names others.
//!
//! The hub has sent the person and machine ids as numbers and as strings; both read as the
//! decimal string.

use crate::config::{self, RelayConfig, MIN_TOKEN};
use helm_ipc::{ApiError, AppEvent, OpClass, OpCtx, OpRegistry};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

/// The id of the shared-memory server pairing sets up: the hub preset's own id.
pub const MEMORY_SERVER_ID: &str = "helm_hub";
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REPLY: u64 = 16 * 1024;

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("hub_pair", OpClass::Maintenance, hub_pair);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PairArgs {
    address: String,
    #[serde(default)]
    fallback: Option<String>,
    code: String,
}

/// What the hub answers a good code with.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Paired {
    pub token: String,
    #[serde(deserialize_with = "id_text")]
    pub person_id: String,
    #[serde(default)]
    pub person_name: String,
    #[serde(default, deserialize_with = "id_text")]
    pub machine_id: String,
    #[serde(default)]
    pub machine_name: String,
    /// What the hub granted this client: the labels of its scopes, as the hub lists them.
    #[serde(default)]
    pub scopes: Vec<String>,
}

/// What a paired Helm needs the hub to have granted it: its own line, the tools forwarded down
/// it, and the household calls. An answer that does not name one of these is a hub that granted
/// less than a Helm needs, or would not say: the pairing still works, but some things will not,
/// so it earns a line in the log.
const PAIRED_SCOPES: [&str; 3] = ["relay", "app", "peer"];

/// The needed scopes the hub's answer did not grant, in [`PAIRED_SCOPES`] order. An answer with
/// no scopes at all (an older hub) misses all three.
fn missing_scopes(granted: &[String]) -> Vec<&'static str> {
    PAIRED_SCOPES
        .iter()
        .copied()
        .filter(|want| !granted.iter().any(|g| g == want))
        .collect()
}

/// An id the hub may send as a number or as a string: a number becomes its decimal string, the
/// form every other hub route sends ids in, so profile links and device lists agree.
fn id_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Id {
        Number(u64),
        Text(String),
    }
    Ok(match Id::deserialize(d)? {
        Id::Number(n) => n.to_string(),
        Id::Text(s) => s,
    })
}

impl std::fmt::Debug for Paired {
    // Never print the token, even in a test failure.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Paired")
            .field("person", &self.person_name)
            .field("machine", &self.machine_name)
            .field("scopes", &self.scopes)
            .finish()
    }
}

#[derive(Debug, PartialEq)]
pub enum PairError {
    /// The hub could not be reached: another address may be tried.
    Unreachable,
    /// The hub answered and said no (or something unusable): the code is spent either way.
    Refused(String),
}

/// A code as typed: spaces and dashes dropped, capitals, eight letters and digits.
pub fn normalize_code(raw: &str) -> Result<String, String> {
    let code: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect::<String>()
        .to_ascii_uppercase();
    if code.len() == 8 && code.chars().all(|c| c.is_ascii_alphanumeric()) {
        Ok(code)
    } else {
        Err("A pairing code is 8 letters and numbers.".into())
    }
}

/// The `host:port` of a normalised line address (`ws://host:port/relay`).
pub(crate) fn authority(line_url: &str) -> Option<&str> {
    let rest = line_url.strip_prefix("ws://")?;
    Some(rest.split('/').next().unwrap_or(rest))
}

fn pair_url(line_url: &str) -> Option<String> {
    Some(format!("http://{}/pair", authority(line_url)?))
}

fn memory_url(line_url: &str) -> Option<String> {
    Some(format!("http://{}/mcp", authority(line_url)?))
}

/// Exchange `code` for a token at the hub whose line address is `line_url`.
pub fn exchange(line_url: &str, code: &str) -> Result<Paired, PairError> {
    let url = pair_url(line_url).ok_or(PairError::Unreachable)?;
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(TIMEOUT))
        .user_agent("helm")
        .build()
        .new_agent();
    let body = json!({ "code": code }).to_string();
    let mut res = agent
        .post(url.as_str())
        .header("content-type", "application/json")
        .send(body.as_str())
        .map_err(|_| PairError::Unreachable)?;
    let status = res.status().as_u16();
    match status {
        200 => {}
        429 => {
            return Err(PairError::Refused(
                "The hub says too many tries: wait a minute and try again.".into(),
            ))
        }
        400..=499 => {
            return Err(PairError::Refused(
                "That code is not valid, or it has expired or been used. Ask for a new one.".into(),
            ))
        }
        _ => {
            return Err(PairError::Refused(format!(
                "The hub could not pair this computer (HTTP {status})."
            )))
        }
    }
    let text = res
        .body_mut()
        .with_config()
        .limit(MAX_REPLY)
        .read_to_string()
        .map_err(|_| PairError::Refused("The hub's answer could not be read.".into()))?;
    let paired: Paired = serde_json::from_str(&text)
        .map_err(|_| PairError::Refused("The hub's answer was not what Helm expected.".into()))?;
    let t = &paired.token;
    if t.len() < MIN_TOKEN || t.chars().any(char::is_whitespace) || paired.person_id.is_empty() {
        return Err(PairError::Refused(
            "The hub's answer was not what Helm expected.".into(),
        ));
    }
    let missing = missing_scopes(&paired.scopes);
    if !missing.is_empty() {
        log::warn!(
            "pairing: the hub's answer did not name {} for this computer",
            missing.join(", ")
        );
    }
    Ok(paired)
}

/// Try each address in turn until the hub answers.
fn exchange_any(urls: &[String], code: &str) -> Result<Paired, PairError> {
    for url in urls.iter().filter(|u| !u.is_empty()) {
        match exchange(url, code) {
            Err(PairError::Unreachable) => continue,
            other => return other,
        }
    }
    Err(PairError::Unreachable)
}

/// The shared-memory server for Settings → MCP: the hub's `/mcp` with the paired token.
pub fn memory_server(line_url: &str, token: &str) -> Option<helm_mcp::McpServer> {
    use helm_mcp::{McpServer, RefKind, Transport, TransportKind, ValueRef};
    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_owned(),
        ValueRef {
            profiles: Default::default(),
            kind: RefKind::Literal,
            value: Some(token.to_owned()),
            secret_id: None,
            prefix: Some("Bearer ".into()),
        },
    );
    Some(McpServer {
        id: MEMORY_SERVER_ID.into(),
        name: "Helm hub memory".into(),
        enabled: true,
        transport: Transport {
            kind: TransportKind::Http,
            command: None,
            args: vec![],
            env: BTreeMap::new(),
            url: Some(memory_url(line_url)?),
            headers,
            oauth: None,
        },
        // The hub is on the private network, reached over plain http.
        allow_private_http: true,
        preset: Some("helm_hub".into()),
    })
}

/// What one pairing did. Holds no token.
#[derive(Debug)]
pub struct PairedHere {
    pub person_id: String,
    pub person_name: String,
    pub machine_id: String,
    pub machine_name: String,
    /// The shared-memory server was added (or refreshed) in Settings → MCP.
    pub memory_server: bool,
    /// The home profile linked to the person, when that worked.
    pub profile_id: Option<String>,
}

/// Names as a person types them: trimmed, compared without regard to case.
fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Pair with the hub: exchange `code` at `lan` (then `fallback`), and when `expect` names a
/// person and computer, save nothing unless the hub names the same ones. Then seal the
/// connection, wake the line, and (best effort) add the shared-memory server and link the home
/// profile. Errors carry fixed text only, never the code: `unavailable`, `refused` (the code is
/// spent), `mismatch` (spent too, and the hub made a machine record) or `internal`.
pub fn pair_with(
    services: &helm_ipc::Services,
    events: &std::sync::Arc<dyn helm_ipc::EventSink>,
    lan: &str,
    fallback: &str,
    code: &str,
    expect: Option<(&str, &str)>,
) -> Result<PairedHere, ApiError> {
    let paired = exchange_any(&[lan.to_owned(), fallback.to_owned()], code).map_err(|e| match e {
        PairError::Unreachable => ApiError::new(
            "unavailable",
            "The hub could not be reached. Check the address, and that this computer is on the home network or Tailscale.",
        ),
        PairError::Refused(m) => ApiError::new("refused", m),
    })?;
    if let Some((person, machine)) = expect {
        if !same_name(&paired.person_name, person) || !same_name(&paired.machine_name, machine) {
            return Err(ApiError::new(
                "mismatch",
                format!(
                    "The hub paired this code as {} on {}, not {person} on {machine}, so Helm saved nothing. Remove the computer record \"{}\" on the hub.",
                    paired.person_name, paired.machine_name, paired.machine_name
                ),
            ));
        }
    }

    let profile = services.need::<helm_core::profile::Profile>()?;
    let platform = services.need::<helm_platform::Platform>()?;
    let creds = crate::credentials(&profile, &platform);
    let cfg = RelayConfig {
        lan_url: lan.to_owned(),
        fallback_url: fallback.to_owned(),
        token: paired.token.clone(),
        person_id: paired.person_id.clone(),
        person_name: paired.person_name.clone(),
        machine_id: paired.machine_id.clone(),
        machine_name: paired.machine_name.clone(),
    };
    config::save_paired(&creds, &cfg).map_err(ApiError::internal)?;
    if let Some(c) = services.get::<crate::client::Client>() {
        c.reconfigured.notify_one();
    }

    // The rest is best effort: the line is paired either way, and each part says how it went.
    let memory_server = match (
        services.get::<helm_mcp::McpStore>(),
        memory_server(lan, &paired.token),
    ) {
        (Some(store), Some(server)) => store
            .mutate(None, |list| {
                list.retain(|s| s.id != MEMORY_SERVER_ID);
                list.push(server);
                Ok(())
            })
            .map_err(|e| log::warn!("pairing: the memory server was not added: {e}"))
            .is_ok(),
        _ => false,
    };
    let profile_id = services
        .get::<helm_core::db::Database>()
        .and_then(|db| {
            db.write(|tx| {
                helm_profiles::store::link_home_to_person(
                    tx,
                    &paired.person_id,
                    &paired.person_name,
                    helm_core::now_ms(),
                )
            })
            .map_err(|e| log::warn!("pairing: the profile was not linked: {}", e.message()))
            .ok()
        })
        .map(|p| p.id);
    if profile_id.is_some() {
        events.emit(AppEvent::new("profiles_changed"));
    }
    Ok(PairedHere {
        person_id: paired.person_id.clone(),
        person_name: paired.person_name.clone(),
        machine_id: paired.machine_id.clone(),
        machine_name: paired.machine_name.clone(),
        memory_server,
        profile_id,
    })
}

fn hub_pair(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    // Errors never echo the input: it holds the code.
    let a: PairArgs = serde_json::from_value(args)
        .map_err(|_| ApiError::bad_args("Expected address, code, and optionally fallback."))?;
    let lan = config::normalize_url(&a.address).map_err(ApiError::bad_args)?;
    let fallback = match a
        .fallback
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        Some(f) => config::normalize_url(f).map_err(ApiError::bad_args)?,
        None => String::new(),
    };
    let code = normalize_code(&a.code).map_err(ApiError::bad_args)?;
    let p = pair_with(&ctx.services, &ctx.events, &lan, &fallback, &code, None)?;
    let cfg = config::load(&crate::ctx_credentials(ctx)?);
    Ok(json!({
        "connection": config::view(&cfg, crate::line_state(ctx)),
        "personId": p.person_id,
        "personName": p.person_name,
        "machineId": p.machine_id,
        "machineName": p.machine_name,
        "memoryServer": p.memory_server,
        "profileId": p.profile_id,
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use helm_platform::keychain::MemoryKeychain;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    pub(crate) const TOKEN: &str = "paired-secret-token-0123456789abcdef";

    /// A hub that answers one request: returns its line address and the request text it saw.
    pub(crate) fn fake_hub(
        status: &str,
        body: String,
    ) -> (String, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let status = status.to_owned();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 4096];
            // Read until the JSON body has arrived.
            while !String::from_utf8_lossy(&seen).contains('}') {
                let n = s.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&buf[..n]);
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            s.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&seen).into_owned()
        });
        (format!("ws://{addr}/relay"), t)
    }

    #[test]
    fn a_code_is_typed_loosely_and_exchanged_once() {
        for (typed, want) in [
            ("abcd-1234", Some("ABCD1234")),
            (" ab cd 12 34 ", Some("ABCD1234")),
            ("ABCD123", None),
            ("ABCD12345", None),
            ("ABCD 12!4", None),
        ] {
            assert_eq!(normalize_code(typed).ok().as_deref(), want, "{typed}");
        }

        // Good: the code goes to /pair, the answer is read, and nothing prints the token.
        let body = json!({"token": TOKEN, "personId": "p1", "personName": "Pat",
                          "machineId": "m1", "machineName": "Laptop"})
        .to_string();
        let (url, hub) = fake_hub("200 OK", body);
        let paired = exchange(&url, "ABCD1234").unwrap();
        let seen = hub.join().unwrap();
        assert!(seen.starts_with("POST /pair "), "{seen}");
        assert!(seen.contains("\"code\":\"ABCD1234\""), "{seen}");
        assert_eq!(
            (paired.person_name.as_str(), paired.machine_name.as_str()),
            ("Pat", "Laptop")
        );
        assert!(!format!("{paired:?}").contains(TOKEN));

        // The hub sends ids as numbers or as strings; both read as the decimal string.
        for body in [
            json!({"token": TOKEN, "personId": 3, "personName": "Pat", "machineId": 7,
                   "machineName": "Laptop", "scopes": ["relay", "memory"]}),
            json!({"token": TOKEN, "personId": "3", "personName": "Pat", "machineId": "7",
                   "machineName": "Laptop"}),
        ] {
            let (url, hub) = fake_hub("200 OK", body.to_string());
            let paired = exchange(&url, "ABCD1234").unwrap();
            hub.join().unwrap();
            assert_eq!(
                (paired.person_id.as_str(), paired.machine_id.as_str()),
                ("3", "7"),
                "{body}"
            );
        }

        // Refusals say what to do, a spent code is not retried on the other address, and a hub
        // that is not there lets the next address be tried.
        for (status, body, part) in [
            ("404 Not Found", "{}", "not valid"),
            ("410 Gone", "{}", "not valid"),
            ("429 Too Many Requests", "{}", "too many"),
            (
                "200 OK",
                "{\"token\": \"short\", \"personId\": \"p\"}",
                "not what Helm expected",
            ),
            ("200 OK", "nonsense", "not what Helm expected"),
            ("500 Internal Server Error", "{}", "HTTP 500"),
        ] {
            let (url, hub) = fake_hub(status, body.to_owned());
            let dead = {
                let l = TcpListener::bind("127.0.0.1:0").unwrap();
                format!("ws://{}/relay", l.local_addr().unwrap())
            };
            match exchange_any(&[dead.clone(), url.clone()], "ABCD1234") {
                Err(PairError::Refused(m)) => assert!(m.contains(part), "{status}: {m}"),
                other => panic!("{status}: {other:?}"),
            }
            hub.join().unwrap();
        }
        assert_eq!(
            exchange_any(
                &["ws://127.0.0.1:1/relay".into(), String::new()],
                "ABCD1234"
            )
            .err(),
            Some(PairError::Unreachable)
        );
    }

    #[test]
    fn pairing_seals_the_token_and_names_and_sets_up_the_memory_server() {
        let dir = tempfile::tempdir().unwrap();
        let creds = helm_core::credentials::CredentialStore::new(
            &dir.path().join("credentials"),
            "h",
            Arc::new(MemoryKeychain::default()),
        );
        let cfg = RelayConfig {
            lan_url: "ws://100.64.0.9:8000/relay".into(),
            token: TOKEN.into(),
            person_id: "p1".into(),
            person_name: "Pat".into(),
            machine_id: "m1".into(),
            machine_name: "Laptop".into(),
            ..Default::default()
        };
        config::save_paired(&creds, &cfg).unwrap();
        let loaded = config::load(&creds);
        assert_eq!(loaded, cfg);
        // What Settings may see: the names and booleans, never the token or the address.
        let v = serde_json::to_string(&config::view(&loaded, "online")).unwrap();
        assert!(v.contains("\"machineName\":\"Laptop\"") && v.contains("\"hasToken\":true"));
        assert!(!v.contains(TOKEN) && !v.contains("100.64"), "{v}");
        // Typing a different token by hand drops the identity that belonged to the paired one.
        let c = config::save(
            &creds,
            config::RelaySaveArgs {
                token: Some("another-token-0123456789abcdef".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(c.person_name.is_empty() && c.machine_name.is_empty());

        // The memory server points at the hub's /mcp, sends the token as a bearer header, and
        // passes the MCP crate's own checks (plain http to a Tailscale address is opted in).
        let s = memory_server("ws://100.64.0.9:8000/relay", TOKEN).unwrap();
        assert_eq!(
            s.transport.url.as_deref(),
            Some("http://100.64.0.9:8000/mcp")
        );
        assert_eq!(s.preset.as_deref(), Some("helm_hub"));
        assert!(helm_mcp::validate::validate_server(&s).is_ok());
    }

    #[test]
    fn an_answer_missing_a_needed_scope_is_named_and_a_full_one_is_not() {
        // What the warning in [`exchange`] names: the scopes a paired Helm needs that the hub's
        // answer did not grant. An answer that does not name scopes at all (an older hub) is
        // missing all three. The log line itself is not captured here: other tests in this crate
        // pair against hubs with partial scopes and run alongside, so a shared log would not
        // prove which exchange warned.
        let full = ["memory:rw", "relay", "app", "peer"].map(str::to_owned);
        assert!(missing_scopes(&full).is_empty());
        assert_eq!(
            missing_scopes(&["memory:rw".into(), "relay".into()]),
            ["app", "peer"]
        );
        assert_eq!(missing_scopes(&["relay".into()]), ["app", "peer"]);
        assert_eq!(missing_scopes(&[]), ["relay", "app", "peer"]);
    }
}
