//! Changes a chat stages and the user approves: `app_stage_settings`.
//!
//! A chat changes almost every setting itself, with a notice and Undo. The few that need the
//! user's click (pairing this PC with the hub, the update folder, permissions, how much chats
//! may decide on their own...) are staged here instead: the chat stages the change, and Helm files one
//! approval request (allow kind `protected_settings`) whose card lists exactly what changes, one
//! line each, built only from what this module checked. When the user clicks Approve, Helm applies
//! the staged changes at that moment ([`SettingsApplier`]), and the chat hears the outcome as a
//! note. The card never blocks the chat: it carries on while the card waits.
//!
//! - **Any setting that needs approval, with its own validators.** Every key the access table
//!   marks Approval is admitted, and so is a part of a key that a chat may change except for that
//!   part (the Telegram switches that let an outside answer approve things). Staging checks the value by running the change in a transaction that is rolled
//!   back (the same writer a chat's own change uses, so the preference's validators, its owner's
//!   rule or the extension's own checks all apply), and the card shows what that run says the
//!   setting would become. Applying runs the same writer for real, records each change for the
//!   user's Undo (never the chat's), and announces it.
//! - **Pairing names its person and computer up front.** The hub spends a code when it is
//!   exchanged, so Helm cannot ask first who the code is for. The chat says who it should be,
//!   the card shows it, and on Approve Helm saves nothing unless the hub names the same person
//!   and computer.
//! - **A secret never travels through a chat.** A chat that needs the user to type one stages
//!   `credentials` naming a page (`{"for": "mcp"}`), and Approve opens that page of Settings;
//!   nothing is stored and nothing comes back.
//! - **The code is read from a file, once, when applying.** Staging only checks the file's
//!   metadata (a plain file of at most 256 bytes). The code never appears in the target, the
//!   card, the tool result, the outcome, a log line or an error; every message about it is fixed
//!   text.
//! - **All or nothing, pairing first.** Every check that changes nothing runs again first; then
//!   pairing; only if that worked do the settings change, in one transaction.
//! - **Who may stage:** a parent chat of any profile. Staging changes nothing, so it is allowed
//!   whatever started the turn; the click is the gate.

use crate::config;
use crate::pair;
use helm_consent::kinds::MAX_APPLYING_SUMMARY;
use helm_consent::store::{self as consent, NewRequest};
use helm_consent::{AllowKind, AllowKinds, Applier, ApplyJob, Canonical};
use helm_core::db::Database;
use helm_hosttools::settings_allow::{name, CREDENTIALS, CREDENTIALS_KEY};
use helm_hosttools::{HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use helm_ipc::{AppEvent, EventSink, Services};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path};
use std::sync::Arc;

/// The allow kind for staged changes.
pub const KIND: &str = "protected_settings";
pub const TOOL: &str = "app_stage_settings";
/// The largest code file Helm will read: a code is 8 characters, typed loosely.
const MAX_CODE_FILE: u64 = 256;
/// Longest staged path, so every card line shows it whole.
const MAX_PATH: usize = 200;
const MAX_NAME: usize = 64;
/// The most settings one request may change.
const MAX_SETTINGS: usize = 16;
const PAIRING: &str = "hubPairing";

/// Staged pairing, as the target holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Pairing {
    /// The normalised line address.
    address: String,
    /// The normalised fallback, or empty.
    fallback: String,
    code_file: String,
    person: String,
    machine: String,
    /// "Pat on Laptop" when this PC is paired already, else empty.
    replaces: String,
}

/// One staged setting: what it is now and will be (the values in effect, a default read as its
/// default), and the value to apply.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    from: Value,
    to: Value,
    value: Value,
    /// The key's own card lines (written from the host's records), when the generic rows would
    /// not say what happens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lines: Vec<String>,
}

/// The canonical target: every staged change with the value it replaces.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Staged {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hub_pairing: Option<Pairing>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    settings: BTreeMap<String, Change>,
    /// The page of Settings to open for the user to type a secret; the id from `CREDENTIALS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credentials_page: Option<String>,
    /// What the Passwords page opens with filled in. Never a password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fill: Option<Fill>,
    /// The person whose own copy of a setting that belongs to a person these changes are for
    /// (a profile id and its name), when the request named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    person: Option<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Fill {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    site: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    username: String,
}

/// The one page that takes something to fill in beside the secret the user types.
const PASSWORDS: &str = "passwords";

/// The page and what it holds, for one id of `CREDENTIALS`.
fn credential_page(id: &str) -> Option<(&'static str, &'static str)> {
    CREDENTIALS
        .iter()
        .find(|(i, ..)| *i == id)
        .map(|(_, title, what)| (*title, *what))
}

fn host_port(line_url: &str) -> &str {
    pair::authority(line_url).unwrap_or(line_url)
}

/// The settings a chat stages: (key, the page of Settings that holds it).
const PAGES: &[(&str, &str)] = &[
    ("agentSettingsAll", "general"),
    ("boardAddress", "projects"),
    ("claudeExecutable", "runtime"),
    ("deleteProfile", "profiles"),
    ("dictation", "shell"),
    ("localModelScripts", "localmodels"),
    ("localServers", "localmodels"),
    ("newChatPermissionMode", "runtime"),
    ("skipPermissions", "runtime"),
    ("telegram", "hub"),
    ("updateSource", "general"),
    ("updateWithoutAsking", "general"),
    ("workmode", "gatekeeper"),
];

/// The page of Settings a request is about, when all of it is on one page.
fn page(target: &Value) -> Option<String> {
    let s: Staged = serde_json::from_value(target.clone()).ok()?;
    let mut pages: Vec<Option<String>> = Vec::new();
    if let Some(p) = &s.credentials_page {
        pages.push(Some(p.clone()));
    }
    if s.hub_pairing.is_some() {
        pages.push(Some("hub".into()));
    }
    for key in s.settings.keys() {
        let known = PAGES.iter().find(|(k, _)| k == key);
        pages.push(known.map(|(_, page)| (*page).to_owned()));
    }
    pages.dedup();
    match pages.as_mut_slice() {
        [one] => one.take(),
        _ => None,
    }
}

/// The question the card asks.
fn title(s: &Staged) -> String {
    let page = s.credentials_page.as_deref().and_then(credential_page);
    let changes = s.settings.len() + usize::from(s.hub_pairing.is_some());
    match (page, changes) {
        (Some((title, _)), 0) => format!("Open {title} in Settings?"),
        _ if s.hub_pairing.is_some() && s.settings.is_empty() => {
            "Pair this PC with the hub?".into()
        }
        (_, 1) => match s.settings.keys().next().map(String::as_str) {
            Some("deleteProfile") => "Remove a profile?".into(),
            Some(key) => format!("Change \u{201c}{}\u{201d}?", name(key)),
            None => "Change this setting?".into(),
        },
        _ => "Change these settings?".into(),
    }
}

/// A value in a sentence: switches as on and off, text as it is, "default" for a setting at
/// its own behaviour (and "none" for the update folder).
fn show(key: &str, v: &Value) -> String {
    visible(&plain(key, v))
}

/// A value as one visible run: a line break, tab or other control character is shown as a mark
/// and never ends the row, so one value is always one row of the card.
fn visible(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => "\u{23ce}".to_owned(),
            '\t' => " ".to_owned(),
            // Control characters and the marks that reorder or hide text are shown as what they
            // are: nothing on the card may change how the rest of it reads.
            c if c.is_control()
                || matches!(
                    c,
                    '\u{200b}'..='\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2060}'..='\u{2069}'
                        | '\u{feff}'
                ) =>
            {
                format!("<U+{:04X}>", c as u32)
            }
            c => c.to_string(),
        })
        .collect()
}

/// The longest a value runs in a row of the card; the rest of a longer one is shown whole under
/// the rows.
const ROW_VALUE: usize = 60;
/// The most characters of full text shown under the rows; past it the card says how much more
/// there is.
const DETAIL_BUDGET: usize = 6_000;
/// Longest line of the wrapped full text.
const WRAP: usize = 220;

/// `s` cut to `max` characters with a visible mark when it was longer.
fn short(s: &str, max: usize) -> (String, bool) {
    let n = s.chars().count();
    if n <= max {
        (s.to_owned(), false)
    } else {
        let head: String = s.chars().take(max).collect();
        (format!("{head}\u{2026}"), true)
    }
}

/// `s` as lines of at most `max` characters.
fn wrapped(s: &str, max: usize) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    chars
        .chunks(max)
        .map(|c| c.iter().collect::<String>())
        .collect()
}

/// Put `text` under the rows in full, as lines under `heading`, while the budget lasts; past it
/// a line says how many characters were left out.
fn full_text(details: &mut Vec<String>, heading: String, text: &str, budget: &mut usize) {
    details.push(heading);
    let n = text.chars().count();
    let take = n.min(*budget);
    let head: String = text.chars().take(take).collect();
    details.extend(wrapped(&head, WRAP));
    *budget -= take;
    if take < n {
        details.push(format!("\u{2026} ({} more characters not shown)", n - take));
    }
}

fn plain(key: &str, v: &Value) -> String {
    match v {
        Value::Null if key == "updateSource" => "none".into(),
        Value::Null => "default".into(),
        Value::Bool(true) => "on".into(),
        Value::Bool(false) => "off".into(),
        Value::String(s) if s.is_empty() => "\"\"".into(),
        Value::String(s) => s.clone(),
        Value::Array(list) if key == "localServers" => {
            let one = |s: &Value| {
                let field = |k: &str| s.get(k).and_then(Value::as_str).unwrap_or_default();
                let mut t = format!("{} at {}", field("name"), field("baseUrl"));
                for (k, label) in [("folder", "folder"), ("preset", "preset")] {
                    if !field(k).is_empty() {
                        t.push_str(&format!(", {label} {}", field(k)));
                    }
                }
                if s.get("enabled") == Some(&Value::Bool(false)) {
                    t.push_str(" (off)");
                }
                t
            };
            if list.is_empty() {
                "no servers".into()
            } else {
                list.iter().map(one).collect::<Vec<_>>().join("; ")
            }
        }
        other => other.to_string(),
    }
}

/// The value a setting has: what is stored, else the default its options name.
fn effective(key: &str, stored: Option<&Value>) -> Value {
    match stored.filter(|v| !v.is_null()) {
        Some(v) => v.clone(),
        None => helm_hosttools::settings_options::describe(key)
            .and_then(|d| d.get("default").cloned())
            .unwrap_or(Value::Null),
    }
}

/// The fields of an object setting that differ between `from` and `to`, as (dotted path, before,
/// after). Empty when either is not an object or nothing differs.
fn field_changes<'a>(from: &'a Value, to: &'a Value) -> Vec<(String, &'a Value, &'a Value)> {
    fn walk<'a>(
        path: &str,
        from: &'a Value,
        to: &'a Value,
        out: &mut Vec<(String, &'a Value, &'a Value)>,
    ) {
        match (from, to) {
            (Value::Object(a), Value::Object(b)) => {
                let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
                keys.sort();
                keys.dedup();
                for k in keys {
                    let (x, y) = (
                        a.get(k).unwrap_or(&Value::Null),
                        b.get(k).unwrap_or(&Value::Null),
                    );
                    let p = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    walk(&p, x, y, out);
                }
            }
            _ if from != to => out.push((path.to_owned(), from, to)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    if from.is_object() && to.is_object() {
        walk("", from, to, &mut out);
    }
    out
}

/// The card: its lines (the title, then one row per change) and the full text of any value too
/// long for its row. Every value is shown as one visible run, a long one cut in its row with a
/// mark and given whole under the rows, so no change is ever refused for being long.
fn card_lines(s: &Staged) -> (Vec<String>, Vec<String>) {
    let mut lines = vec![title(s)];
    let mut details: Vec<String> = Vec::new();
    let mut budget = DETAIL_BUDGET;
    if let Some((_, name)) = &s.person {
        lines.extend(wrapped(
            &visible(&format!(
                "For {name}'s own copy of the settings that are a person's"
            )),
            WRAP,
        ));
    }
    if let Some(p) = &s.hub_pairing {
        let fallback = if p.fallback.is_empty() {
            String::new()
        } else {
            format!(" (fallback {})", host_port(&p.fallback))
        };
        lines.extend(wrapped(
            &format!(
                "Pair with the hub at {}{fallback} as {} on {}",
                host_port(&p.address),
                p.person,
                p.machine
            ),
            WRAP,
        ));
        lines.extend(wrapped(
            &format!("One-time code read from the file {}", p.code_file),
            WRAP,
        ));
        lines.push(
            "Helm pairs only if the hub answers with the person and computer named here.".into(),
        );
        if !p.replaces.is_empty() {
            lines.extend(wrapped(
                &format!("This replaces the current pairing (as {}).", p.replaces),
                WRAP,
            ));
        }
    }
    if let Some((title, what)) = s.credentials_page.as_deref().and_then(credential_page) {
        lines.push(format!(
            "{title} opens in Settings, for you to type {what}."
        ));
    }
    if let Some(fill) = &s.fill {
        for (label, value) in [("Site", &fill.site), ("Email or user name", &fill.username)] {
            if !value.is_empty() {
                lines.extend(wrapped(&visible(&format!("{label}: {value}")), WRAP));
            }
        }
    }
    for (key, c) in &s.settings {
        if !c.lines.is_empty() {
            for l in &c.lines {
                lines.extend(wrapped(&visible(l), WRAP));
            }
            continue;
        }
        // A setting that is an object shows the fields that change, not the whole of it.
        let parts = field_changes(&c.from, &c.to);
        let rows: Vec<(String, &Value, &Value)> = if parts.is_empty() {
            vec![(name(key), &c.from, &c.to)]
        } else {
            parts
                .into_iter()
                .map(|(path, f, t)| (format!("{} {path}", name(key)), f, t))
                .collect()
        };
        for (name, f, t) in rows {
            let name = visible(&name);
            let (from, to) = (show(key, f), show(key, t));
            let ((sf, cut_f), (st, cut_t)) = (short(&from, ROW_VALUE), short(&to, ROW_VALUE));
            if cut_f || cut_t {
                lines.push(format!("{name}: {sf} \u{2192} {st} (in full below)"));
                full_text(&mut details, format!("{name} now:"), &from, &mut budget);
                full_text(&mut details, format!("{name} after:"), &to, &mut budget);
            } else {
                lines.push(format!("{name}: {from} \u{2192} {to}"));
            }
        }
    }
    (lines, details)
}

/// The kind's canonical target: the staged changes as this module built them, and their card.
/// Only [`stage`] files these requests (`app_request_allow` refuses applying kinds), so the
/// target here is always host-built; it is still parsed strictly.
fn canonical(_tx: &Transaction<'_>, _chat: &str, target: &Value) -> Result<Canonical, String> {
    let staged: Staged = serde_json::from_value(target.clone())
        .map_err(|_| "Stage these changes with app_stage_settings.".to_owned())?;
    let (lines, details) = card_lines(&staged);
    Ok(Canonical {
        target: serde_json::to_value(&staged).map_err(|e| e.to_string())?,
        summary: lines.join("\n"),
        fixed_form: String::new(),
        details,
    })
}

fn kind() -> AllowKind {
    AllowKind {
        id: KIND,
        label: "Change settings that need your approval",
        accepts_words: false,
        canonical,
    }
}

/// This module's allow kind, applied by Helm on Approve.
pub fn register_allow_kinds(k: &mut AllowKinds) {
    k.register_applying(kind(), Arc::new(SettingsApplier))
        .register_page(KIND, page);
}

// ---- staging ------------------------------------------------------------------------------

/// A path a chat may name: absolute on a drive or a share (`\\server\share\...`), with no `.` or
/// `..` part, not a device or verbatim path, and short enough to show whole.
pub(crate) fn plain_path(raw: &str, what: &str) -> Result<String, String> {
    let s = raw.trim();
    let bad =
        || format!("{what} must be an absolute path on this PC or a share, with no '..' part.");
    if s.is_empty() || s.chars().count() > MAX_PATH {
        return Err(format!(
            "{what} must be an absolute path of at most {MAX_PATH} characters."
        ));
    }
    let lead: String = s.chars().take(3).collect();
    if matches!(lead.as_str(), r"\\?" | r"\\." | "//?" | "//.") || s.chars().any(char::is_control) {
        return Err(bad());
    }
    let p = Path::new(s);
    if helm_platform::fs::check_plain_absolute(p).is_err()
        || p.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(bad());
    }
    Ok(s.to_owned())
}

/// Tests pair with a hub on a loopback port; they say so with this marker in their services.
#[cfg(test)]
pub(crate) struct AllowOwnHub;

fn own_hub_allowed(services: &Services) -> bool {
    #[cfg(test)]
    {
        services.get::<AllowOwnHub>().is_some()
    }
    #[cfg(not(test))]
    {
        let _ = services;
        false
    }
}

/// A person's or computer's name as the hub shows it.
fn plain_name(raw: &str, what: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() || s.chars().count() > MAX_NAME || s.chars().any(char::is_control) {
        return Err(format!("{what} must be 1-{MAX_NAME} characters."));
    }
    Ok(s.to_owned())
}

/// The code file at staging: metadata only (it is not opened).
fn code_file_looks_right(path: &str) -> Result<(), String> {
    let m = std::fs::symlink_metadata(path)
        .map_err(|_| "The code file could not be found.".to_owned())?;
    if helm_platform::fs::is_link_like(&m) || !m.is_file() {
        return Err("The code file must be a plain file, not a folder or a link.".into());
    }
    if m.len() > MAX_CODE_FILE {
        return Err("The code file holds more than a pairing code.".into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PairingArgs {
    address: String,
    #[serde(default)]
    fallback: Option<String>,
    code_file: String,
    person: String,
    machine: String,
}

/// Check the pairing a chat asked for against this PC. Changes nothing.
fn build_pairing(services: &Services, v: &Value) -> Result<Pairing, String> {
    // Never echo the input: it names the code file.
    let a: PairingArgs = serde_json::from_value(v.clone()).map_err(|_| {
        "hubPairing takes address, codeFile, person, machine and optionally fallback.".to_owned()
    })?;
    let address = config::normalize_url(&a.address)?;
    let fallback = match a
        .fallback
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        Some(f) => config::normalize_url(f)?,
        None => String::new(),
    };
    for url in [&address, &fallback] {
        if !url.is_empty() && config::is_own_address(url) && !own_hub_allowed(services) {
            return Err("The hub address is this PC itself (this includes a hub running in WSL or Docker on this PC). Pair with the hub on its own machine's address, not one served from here.".into());
        }
    }
    let code_file = plain_path(&a.code_file, "codeFile")?;
    code_file_looks_right(&code_file)?;
    let current = services
        .get::<helm_core::profile::Profile>()
        .zip(services.get::<helm_platform::Platform>())
        .map(|(p, pl)| config::load(&crate::credentials(&p, &pl)));
    let replaces = match current {
        Some(c) if c.usable() && !c.person_name.is_empty() => {
            format!("{} on {}", c.person_name, c.machine_name)
        }
        Some(c) if c.usable() => "a connection saved by hand".into(),
        _ => String::new(),
    };
    Ok(Pairing {
        address,
        fallback,
        code_file,
        person: plain_name(&a.person, "person")?,
        machine: plain_name(&a.machine, "machine")?,
        replaces,
    })
}

/// The page a chat asks the user to open to type a secret: only an id from the table, never a
/// value.
fn build_credentials(v: &Value) -> Result<(String, Option<Fill>), String> {
    let ids = || {
        CREDENTIALS
            .iter()
            .map(|(id, ..)| *id)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let shape = || {
        format!("credentials takes {{\"for\": <one of {}>}}, and for {PASSWORDS} also site and username, and nothing else: a secret is typed by the user, never staged.", ids())
    };
    let o = v.as_object().ok_or_else(shape)?;
    let id = o.get("for").and_then(Value::as_str).ok_or_else(shape)?;
    let extra: &[&str] = if id == PASSWORDS {
        &["for", "site", "username"]
    } else {
        &["for"]
    };
    if o.keys().any(|k| !extra.contains(&k.as_str())) {
        return Err(shape());
    }
    if credential_page(id).is_none() {
        return Err(format!("credentials for must be one of {}.", ids()));
    }
    let text = |k: &str| match o.get(k) {
        None => Ok(""),
        Some(v) => v.as_str().map(str::trim).ok_or_else(shape),
    };
    let mut fill = Fill::default();
    let typed = text("site")?;
    if !typed.is_empty() {
        fill.site = helm_logins::site::parse(typed)?.name;
    }
    let username = text("username")?;
    if username.chars().count() > 254 || username.chars().any(char::is_control) {
        return Err("username is an email or user name of at most 254 characters.".into());
    }
    fill.username = username.to_owned();
    Ok((id.to_owned(), Some(fill).filter(|f| *f != Fill::default())))
}

/// Check what the chat asked for against this PC and build the target. Changes nothing: the
/// settings are run through the writer inside a transaction that is rolled back.
fn build(
    services: &Services,
    events: &dyn EventSink,
    chat_id: &str,
    args: &Value,
) -> Result<Staged, String> {
    if services.get::<Database>().is_none() {
        return Err("Staging settings is not available here.".into());
    }
    let changes = args
        .get("changes")
        .and_then(Value::as_object)
        .ok_or("changes must be an object.")?;
    if changes.is_empty() {
        return Err("Stage at least one change.".into());
    }
    let special = |k: &str| k == PAIRING || k == CREDENTIALS_KEY;
    if changes.len() > MAX_SETTINGS + changes.keys().filter(|k| special(k)).count() {
        return Err(format!("Stage at most {MAX_SETTINGS} settings at once."));
    }
    let mut staged = Staged::default();
    if let Some(who) = args.get("person").and_then(Value::as_str) {
        let db = services
            .get::<Database>()
            .ok_or("Staging settings is not available here.")?;
        let found = db
            .snapshot(|tx| {
                use rusqlite::OptionalExtension;
                tx.query_row(
                    "SELECT id, name FROM profiles WHERE id = ?1 OR name = ?1 COLLATE NOCASE LIMIT 1",
                    [who.trim()],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()
            })
            .map_err(|e| e.to_string())?;
        staged.person = Some(found.ok_or_else(|| {
            format!("No person called {who:?}: the profiles key of app_get_settings lists them.")
        })?);
    }
    if let Some(v) = changes.get(PAIRING) {
        staged.hub_pairing = Some(build_pairing(services, v)?);
    }
    if let Some(v) = changes.get(CREDENTIALS_KEY) {
        let (page, fill) = build_credentials(v)?;
        staged.credentials_page = Some(page);
        staged.fill = fill;
    }
    let wanted: Vec<(String, Value)> = changes
        .iter()
        .filter(|(k, _)| !special(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if !wanted.is_empty() {
        let who = staged.person.as_ref().map(|p| p.0.as_str());
        let would = helm_hosttools::settings::apply_approved(
            services, events, chat_id, who, &wanted, false,
        )?;
        let mut unchanged: Vec<String> = Vec::new();
        for ((key, value), w) in wanted.iter().zip(would) {
            let lines = w.card.clone().unwrap_or_default();
            let from = effective(key, w.before.as_ref());
            let to = effective(key, w.after.as_ref());
            if from == to {
                unchanged.push(format!(
                    "{key} is already {}",
                    short(&show(key, &to), ROW_VALUE).0
                ));
            }
            staged.settings.insert(
                key.clone(),
                Change {
                    from,
                    to,
                    value: value.clone(),
                    lines,
                },
            );
        }
        if !unchanged.is_empty() {
            return Err(format!(
                "Nothing staged: {}. Leave out what is already set.",
                unchanged.join("; ")
            ));
        }
    }
    let (lines, details) = card_lines(&staged);
    let length = consent::applying_card_len(&lines.join("\n"), &details);
    if length > MAX_APPLYING_SUMMARY {
        // One card per call, and a card's "from" must still hold when it is approved: the rest
        // of one setting can only be staged after this part has been answered.
        return Err(format!(
            "the Approve card would hold {length} characters and shows at most {MAX_APPLYING_SUMMARY}, so the user could not see all of what they approve. Call app_stage_settings again with fewer changes in it (for chatEndChecks, fewer chats), and stage the rest the same way once Helm's note says that card was answered."
        ));
    }
    Ok(staged)
}

fn stage(ctx: &ToolCtx, args: Value) -> ToolResult {
    let refuse = |m: String| ToolError::refused(format!("[Helm] Nothing was staged: {m}"));
    let reason = args.get("reason").and_then(Value::as_str).unwrap_or("");
    let staged = build(
        &ctx.services,
        ctx.events.as_ref(),
        &ctx.caller_chat_id,
        &args,
    )
    .map_err(refuse)?;
    let (db, kinds) = match (
        ctx.services.get::<Database>(),
        ctx.services.get::<AllowKinds>(),
    ) {
        (Some(d), Some(k)) if k.applies_on_allow(KIND) => (d, k),
        _ => return Err(refuse("staging settings is not available here.".into())),
    };
    let target = serde_json::to_value(&staged).map_err(|e| ToolError::refused(e.to_string()))?;
    let r = consent::request(
        &db,
        &kinds,
        NewRequest {
            chat_id: &ctx.caller_chat_id,
            kind: KIND,
            target: &target,
            reason,
            evidence: "",
            grant_minutes: None,
            tool_use_id: ctx.tool_call_id.as_deref(),
        },
        helm_core::now_ms(),
    )
    .map_err(|r| refuse(r.0))?;
    ctx.events
        .emit(AppEvent::new("consent").with("chatId", ctx.caller_chat_id.clone()));
    if let Some(w) = ctx.services.get::<helm_consent::ConsentWake>() {
        w.0.notify_one();
    }
    Ok(json!({
        "requestId": r.id,
        "state": "pending",
        "changes": r.summary.lines().skip(1).collect::<Vec<_>>(),
        "note": format!("The user now sees an Approve card {} listing exactly these changes. Carry on with other work: Helm applies them whenever the user approves and sends you the outcome as a note. Do not call again or poll, and wait only for work that truly needs these settings.", helm_core::db::chain::card_place(&db, &ctx.caller_chat_id)),
    }))
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.blocking(
        ToolSpec::write(
            TOOL,
            "Stage the few changes that need the user's click, for Helm to apply when they Approve. This is the other half of app_update_settings: a setting is either changed there, or staged here. changes holds any settings that app_get_settings marks needsApproval (setting name: value, validated like app_update_settings; null restores a default), including a part of a key listed under needsApprovalParts (send the same value app_update_settings turned away); optionally hubPairing {address, fallback?, codeFile, person, machine}, which pairs this PC with the hub using the one-time code in codeFile (Helm reads it only when applying, and pairs only if the hub names that person and machine); and optionally credentials {for: <page>} (with site and username too for passwords), which carries no secret: on Approve Helm opens that page of Settings so the user types the secret there. Answers at once with pending; the user sees one Approve card listing every change, and the outcome reaches you as a note from Helm. Carry on with other work meanwhile. Use it only when the user asked for these changes.",
            json!({
                "type": "object",
                "properties": {
                    "changes": {
                        "type": "object",
                        "properties": {
                            "credentials": {
                                "type": "object",
                                "properties": {
                                    "for": {"type": "string", "enum": CREDENTIALS.iter().map(|(id, ..)| *id).collect::<Vec<_>>()},
                                    "site": {"type": "string", "maxLength": 2000, "description": "For passwords only: the site, filled in on the page."},
                                    "username": {"type": "string", "maxLength": 254, "description": "For passwords only: the email or user name, filled in on the page."}
                                },
                                "required": ["for"],
                                "additionalProperties": false
                            },
                            "hubPairing": {
                                "type": "object",
                                "properties": {
                                    "address": {"type": "string", "maxLength": 200},
                                    "fallback": {"type": "string", "maxLength": 200},
                                    "codeFile": {"type": "string", "maxLength": 260},
                                    "person": {"type": "string", "maxLength": 64},
                                    "machine": {"type": "string", "maxLength": 64}
                                },
                                "required": ["address", "codeFile", "person", "machine"],
                                "additionalProperties": false
                            }
                        },
                        "minProperties": 1,
                        "maxProperties": 18
                    },
                    "person": {"type": "string", "maxLength": 64, "description": "A profile name or id: the changes are for that person's own copy of the settings that belong to a person."},
                    "reason": {"type": "string", "minLength": 1, "maxLength": 1000}
                },
                "required": ["changes", "reason"],
                "additionalProperties": false
            }),
        )
        .large(),
        stage,
    );
}

// ---- applying -----------------------------------------------------------------------------

/// Read the code once: re-check the file, read at most one byte past the limit, and normalise.
/// Every error is fixed text: none echoes the file's contents.
fn read_code(path: &str) -> Result<String, String> {
    code_file_looks_right(path)?;
    let unreadable = || "The code file could not be read.".to_owned();
    let file =
        helm_platform::fs::open_regular_no_follow(Path::new(path)).map_err(|_| unreadable())?;
    let mut bytes = Vec::with_capacity(MAX_CODE_FILE as usize + 1);
    file.take(MAX_CODE_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable())?;
    if bytes.len() as u64 > MAX_CODE_FILE {
        return Err("The code file holds more than a pairing code.".into());
    }
    let text = String::from_utf8(bytes).map_err(|_| "The code file is not text.".to_owned())?;
    pair::normalize_code(&text).map_err(|_| "The code file does not hold a pairing code.".into())
}

/// Applies an approved `protected_settings` request.
pub struct SettingsApplier;

impl Applier for SettingsApplier {
    fn staged_with(&self) -> &'static str {
        TOOL
    }

    fn apply(&self, job: &ApplyJob<'_>) -> String {
        match serde_json::from_value::<Staged>(job.target.clone()) {
            Ok(s) => apply_staged(job.services, job.events, job.chat_id, &s),
            Err(_) => "Nothing changed: the staged changes could not be read.".into(),
        }
    }
}

fn apply_staged(
    services: &Arc<Services>,
    events: &Arc<dyn EventSink>,
    chat_id: &str,
    s: &Staged,
) -> String {
    let wanted: Vec<(String, Value)> = s
        .settings
        .iter()
        .map(|(k, c)| (k.clone(), c.value.clone()))
        .collect();
    // (a) Every check that changes nothing, again. The card showed each setting going from one
    // value to another: if either end is different now, the user approved something else.
    if !wanted.is_empty() {
        let would = match helm_hosttools::settings::apply_approved(
            services,
            events.as_ref(),
            chat_id,
            s.person.as_ref().map(|p| p.0.as_str()),
            &wanted,
            false,
        ) {
            Ok(w) => w,
            Err(why) => return format!("Nothing changed: {why}"),
        };
        for ((key, _), w) in wanted.iter().zip(&would) {
            let moved = s.settings.get(key).is_some_and(|c| {
                effective(key, w.before.as_ref()) != c.from
                    || effective(key, w.after.as_ref()) != c.to
            });
            if moved {
                return format!(
                    "Nothing changed: {} is not what the card showed any more. Stage it again.",
                    name(key)
                );
            }
        }
    }
    let code = match &s.hub_pairing {
        Some(p) => {
            if config::normalize_url(&p.address).is_err()
                || (!p.fallback.is_empty() && config::normalize_url(&p.fallback).is_err())
            {
                return "Nothing changed: the hub address is not valid.".into();
            }
            match read_code(&p.code_file) {
                Ok(c) => Some(c),
                Err(m) => return format!("Nothing changed: {m}"),
            }
        }
        None => None,
    };

    // (b) Pairing first; on any failure nothing else changes.
    let mut done: Vec<String> = Vec::new();
    if let (Some(p), Some(code)) = (&s.hub_pairing, code) {
        let paired = pair::pair_with(
            services,
            events,
            &p.address,
            &p.fallback,
            &code,
            Some((&p.person, &p.machine)),
        );
        drop(code);
        match paired {
            Ok(h) => {
                let mut line = format!("Paired as {} on {}", h.person_name, h.machine_name);
                line.push_str(if h.memory_server {
                    "; the shared-memory server is set up"
                } else {
                    "; the shared-memory server was not set up (add it in Settings > Hub)"
                });
                line.push_str(if h.profile_id.is_some() {
                    "; the home profile is linked."
                } else {
                    "; the home profile was not linked."
                });
                done.push(line);
            }
            Err(e) => {
                let spent = match e.code.as_str() {
                    "refused" | "mismatch" => " The code is used up: ask for a new one.",
                    _ => "",
                };
                return format!("Nothing changed: {}{spent}", e.message);
            }
        }
    }

    // (c) The settings together. A value that no longer matches the card's "from" is named in
    // the outcome, so the agent knows the card was read against something else.
    let mut drift: Vec<String> = Vec::new();
    if !wanted.is_empty() {
        match helm_hosttools::settings::apply_approved(
            services,
            events.as_ref(),
            chat_id,
            s.person.as_ref().map(|p| p.0.as_str()),
            &wanted,
            true,
        ) {
            Ok(applied) => {
                for a in applied {
                    let Some(c) = s.settings.get(&a.key) else {
                        continue;
                    };
                    let now = effective(&a.key, a.before.as_ref());
                    if now != c.from {
                        drift.push(format!(
                            "{} was {}, not {} as the card said.",
                            name(&a.key),
                            show(&a.key, &now),
                            show(&a.key, &c.from)
                        ));
                    }
                    done.push(format!(
                        "{} is now {}.",
                        name(&a.key),
                        show(&a.key, &effective(&a.key, a.after.as_ref()))
                    ));
                }
            }
            Err(why) => {
                log::warn!("staged settings: saving failed: {why}");
                let lead = if done.is_empty() {
                    "Nothing changed".to_owned()
                } else {
                    done.join(" ")
                };
                let names: Vec<String> = s.settings.keys().map(|k| name(k)).collect();
                return format!(
                    "{lead}; these did not change: {}. {why} Stage them again.",
                    names.join(", ")
                );
            }
        }
    }
    if let Some((title, what)) = s.credentials_page.as_deref().and_then(credential_page) {
        if let Some(id) = &s.credentials_page {
            let mut open = AppEvent::new("shell_open_settings").with("pane", id.clone());
            if let Some(fill) = &s.fill {
                open = open
                    .with("site", fill.site.clone())
                    .with("username", fill.username.clone());
            }
            events.emit(open);
        }
        done.push(format!(
            "Settings > {title} is open for the user to type {what}; it never comes back to this chat."
        ));
    }
    let mut out = format!("Applied. {}", done.join(" "));
    for d in drift {
        out.push(' ');
        out.push_str(&d);
    }
    if s.hub_pairing.is_some() {
        out.push_str(" The code file can be deleted.");
    }
    out
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;
