//! Which settings an agent may change, and how.
//!
//! Every setting (a preference key, or a key an extension owns) has exactly one [`Access`], and
//! it has two values and no third:
//!
//! - **Direct**: a chat changes it itself with `app_update_settings`, and the user sees a notice
//!   with Undo.
//! - **Approval(reason)**: a chat stages the change with `app_stage_settings`; it applies when
//!   the user clicks Approve on the card that lists exactly what changes. A chat can read these
//!   settings, and it never gets Undo for an approved change: only the user does. The reason is
//!   one line naming the danger, and the card shows it. The list is short on purpose: a test caps
//!   it, so adding to it is a deliberate decision.
//!
//! There is no class that means "only the user", and no function here that turns a chat away
//! without saying what to call next. [`route`] answers [`Route::Apply`] or [`Route::Stage`], and
//! [`stage_message`] is the one place that words the second.
//!
//! A preference key's access is its line in `helm_core::prefs::classes::CLASSIFIED`. The other
//! names (extension keys, and settings that live outside the preference table) are in [`NAMED`]
//! below, and leaving the access out there does not compile. A part of a Direct extension key
//! that needs approval is declared by the extension (`SettingsExtension::staged_parts`).

use crate::settings_ext::StagedPart;
use helm_core::prefs::classes::{classify, PrefClass, CLASSIFIED};
pub use helm_core::prefs::Access;

/// The most things that may need the user's click: the keys that always do (preference keys and
/// named ones), the parts of Direct keys that do (declared by their extensions), and the hub
/// pairing, counted together. Raising it is a decision, and the commit says why.
pub const MAX_APPROVALS: usize = 32;

/// The key a chat stages to ask the user to type a secret. It carries no secret: only which
/// credential, and Approve opens the Settings page where the user types it.
pub const CREDENTIALS_KEY: &str = "credentials";

/// The settings that are not preference keys, each with its access. Extension keys are listed
/// here. An approval entry carries its one-line reason through [`Access::approval`].
pub const NAMED: &[(&str, Access)] = &[
    // Extension keys a chat changes itself.
    ("repositories", Access::Direct),
    ("knowledge", Access::Direct),
    ("mcpUnencryptedServers", Access::Direct),
    ("webSearchInClaudeChats", Access::Direct),
    ("imageGeneration", Access::Direct),
    ("payAsYouGo", Access::Direct),
    ("telegram", Access::Direct),
    ("voice", Access::Direct),
    ("speaker", Access::Direct),
    ("telegramGroups", Access::Direct),
    ("localOllamaContext", Access::Direct),
    ("localKeepAliveMinutes", Access::Direct),
    ("localServersEnabled", Access::Direct),
    ("localSpeechReserveGb", Access::Direct),
    ("localToolsSetup", Access::Direct),
    ("localCompareModel", Access::Direct),
    ("localGameLiftMinutes", Access::Direct),
    ("localGames", Access::Direct),
    ("localRestartTask", Access::Direct),
    ("localPauseFile", Access::Direct),
    ("localHiddenModels", Access::Direct),
    ("localSourceModels", Access::Direct),
    ("localModelDetails", Access::Direct),
    // The Claude Code runtime switches (Settings > Runtime), kept in a file Helm's workers read.
    ("shellChanges", Access::Direct),
    ("lowPriority", Access::Direct),
    ("toolOutputCap", Access::Direct),
    ("subagentSoftTurns", Access::Direct),
    ("fastMode", Access::Direct),
    ("worktreeTools", Access::Direct),
    ("scheduleTools", Access::Direct),
    ("hiddenClaudeSkills", Access::Direct),
    ("hiddenClaudeConnectors", Access::Direct),
    ("shareHosts", Access::Direct),
    ("localServices", Access::Direct),
    ("schedulePrograms", Access::Direct),
    ("chatEndChecks", Access::Direct),
    ("subagentLimits", Access::Direct),
    ("subagentHardStop", Access::Direct),
    ("claudeAutoUpdate", Access::Direct),
    // Settings in a crate's own table.
    ("dictation", Access::Direct),
    ("browserServer", Access::Direct),
    ("afk", Access::Direct),
    ("gatekeeper", Access::Direct),
    ("actionButtons", Access::Direct),
    ("panelContext", Access::Direct),
    ("vaults", Access::Direct),
    ("worktrees", Access::Direct),
    ("profiles", Access::Direct),
    ("deviceName", Access::Direct),
    ("projectFields", Access::Direct),
    ("chatFields", Access::Direct),
    ("weekShare", Access::Direct),
    ("spanish", Access::Direct),
    ("spanishChat", Access::Direct),
    // Undo for a saved login a chat turned off or removed.
    ("savedLogins", Access::Direct),
    // The few a chat stages for the user to approve.
    (
        "workmode",
        Access::approval("It sets how much a chat may decide on its own, so you approve it."),
    ),
    (
        "skipPermissions",
        Access::approval("Chats would run with permissions bypassed, so you approve it."),
    ),
    (
        "claudeExecutable",
        Access::approval("Helm would run this program as Claude Code, so you approve it."),
    ),
    (
        "localServers",
        Access::approval(
            "A server's folder, preset or program and launch options make Helm start a program, so you approve them.",
        ),
    ),
    (
        "localModelScripts",
        Access::approval("A model's script makes Helm run a program, so you approve it."),
    ),
    (
        "boardAddress",
        Access::approval(
            "Helm sends the board's work records to this address, so you approve which one.",
        ),
    ),
    (
        "deleteProfile",
        Access::approval(
            "Removing a profile is for good and moves its chats to the home profile, so you approve it.",
        ),
    ),
    (
        CREDENTIALS_KEY,
        Access::approval(
            "A secret must never pass through a chat, so you type it yourself on the page this opens.",
        ),
    ),
];

/// The secrets a person types in Settings: (the page's id, its title, what it holds). A staged
/// `credentials` change names one of the ids; on Approve Helm opens that page.
pub const CREDENTIALS: &[(&str, &str, &str)] = &[
    ("mcp", "MCP", "an MCP server's secret or sign-in"),
    ("passwords", "Passwords", "a website password"),
    ("localmodels", "Local models", "a local model server's key"),
    ("websearch", "Web search", "the web search key"),
    ("payg", "Pay as you go", "an OpenRouter or fal.ai key"),
    ("projects", "Projects", "the board's access token"),
    ("github", "GitHub", "the GitHub token"),
    ("hub", "Hub", "the hub connection's token"),
];

/// The names a key does not spell out for itself.
const NAMES: &[(&str, &str)] = &[
    ("agentSettingsAll", "Repository tools without asking"),
    ("claudeExecutable", "Claude Code program"),
    ("claudeWeekPct", "Claude week limit"),
    ("deleteProfile", "Remove a profile"),
    ("deviceRunFromOthers", "Running chats from other PCs"),
    ("ideContext", "Editor context"),
    ("localServers", "Local model servers"),
    ("localSpeechReserveGb", "Graphics memory kept for speech"),
    ("mcpEnabled", "MCP servers"),
    ("mcpUnencryptedServers", "Plain http for an MCP server"),
    ("nativeMcp", "Claude Code\u{2019}s own MCP servers"),
    ("newChatPermissionMode", "Permissions in new chats"),
    ("rolloverTokens", "Roll over size"),
    ("rolloverTokensByModel", "Roll over size by model"),
    ("savedLogins", "Saved passwords"),
    ("skipPermissions", "Chats run without permission checks"),
    ("stallMinutes", "Minutes before a chat may be stuck"),
    ("updateAutomatically", "Install updates automatically"),
    ("updateSource", "Update folder"),
    ("updateWithoutAsking", "Update Helm without asking"),
    ("vaults", "Obsidian vaults"),
    ("weekShare", "Share of Claude\u{2019}s week"),
    ("workmode", "How chats work"),
];

/// The name a setting goes by wherever a person reads it: one of [`NAMES`], else its key as
/// words (`sendBehavior` is "Send behavior").
pub fn name(key: &str) -> String {
    if let Some((_, name)) = NAMES.iter().find(|(k, _)| *k == key) {
        return (*name).to_owned();
    }
    let mut out = String::with_capacity(key.len() + 4);
    for c in key.chars() {
        if out.is_empty() {
            out.extend(c.to_uppercase());
        } else if c.is_uppercase() {
            out.push(' ');
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out.replace("Mcp", "MCP").replace(" mcp", " MCP")
}

/// Read-only facts listed beside the settings: they report, they are not set. What they report
/// is changed through the setting they come from, which their own text names.
pub const READ_ONLY: &[&str] = &["hubConnection", "devices"];

/// The access of a setting, or `None` when the name is no setting (an internal row, a read-only
/// fact, or nothing Helm knows: a typo).
pub fn access(key: &str) -> Option<Access> {
    match classify(key) {
        Some(PrefClass::Setting(a)) => Some(a),
        Some(PrefClass::Internal) => None,
        None => NAMED.iter().find(|(k, _)| *k == key).map(|(_, a)| *a),
    }
}

/// The one-line reason a setting needs approval, or `None` when a chat changes it directly.
pub fn reason(key: &str) -> Option<&'static str> {
    match access(key)? {
        Access::Approval(why) => Some(why),
        Access::Direct => None,
    }
}

/// The preference keys a chat changes itself.
pub fn direct_pref_keys() -> Vec<&'static str> {
    CLASSIFIED
        .iter()
        .filter(|(_, c)| matches!(c, PrefClass::Setting(Access::Direct)))
        .map(|(k, _)| *k)
        .collect()
}

/// The preference keys a chat stages for the user to approve.
pub fn approval_pref_keys() -> Vec<&'static str> {
    CLASSIFIED
        .iter()
        .filter(|(_, c)| matches!(c, PrefClass::Setting(Access::Approval(_))))
        .map(|(k, _)| *k)
        .collect()
}

/// Every key a chat stages: the approval preference keys and the approval named keys.
pub fn approval_keys() -> Vec<&'static str> {
    approval_pref_keys()
        .into_iter()
        .chain(
            NAMED
                .iter()
                .filter(|(_, a)| matches!(a, Access::Approval(_)))
                .map(|(k, _)| *k),
        )
        .collect()
}

/// How a chat's change goes: applied by the chat, or staged for the user. There is no third way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// The chat applies it, with a notice and Undo.
    Apply,
    /// The chat stages it. `part` is the part of the key that needs it (none: the whole key).
    Stage {
        part: Option<&'static str>,
        reason: &'static str,
    },
}

/// The one decision. `touched` is the staged part of an extension key that the change would alter.
pub fn route(access: Access, touched: Option<&StagedPart>) -> Route {
    match access {
        Access::Approval(reason) => Route::Stage { part: None, reason },
        Access::Direct => match touched {
            Some(p) => Route::Stage {
                part: Some(p.path),
                reason: p.reason,
            },
            None => Route::Apply,
        },
    }
}

/// What a chat is told when its change needs approval: nothing was changed, and the exact next
/// call. This is the only chat-facing text for the approval case.
pub fn stage_message(key: &str, part: Option<&str>, reason: &str) -> String {
    let place = match part {
        Some(p) => format!("{key}.{p}"),
        None => key.to_owned(),
    };
    format!(
        "{place} needs the user's approval, so nothing was changed. Stage it instead: call app_stage_settings with changes {{\"{key}\": <the value you tried>}} and a reason, and the user clicks Approve on one card; the outcome reaches you as a note. {reason}"
    )
}

/// What a chat is told when it stages a setting it can change itself: the call to make instead.
pub fn direct_message(key: &str) -> String {
    format!(
        "{key} needs no approval: change it yourself with app_update_settings (changes {{\"{key}\": <value>}}); the user sees a notice with Undo."
    )
}

/// What a chat is told for a name that is no setting at all (a typo, or an internal row).
pub fn not_a_setting(key: &str) -> String {
    let shown: String = key.chars().take(64).collect();
    if key == "workingMode" {
        return "workingMode is kept behind the workmode key: read and stage workmode ({app: run or check_in}, or {board: {id, mode}}).".to_owned();
    }
    format!("{shown} is not a Helm setting: app_get_settings lists the ones that exist.")
}

/// What no text a chat reads may say: each is a dead end that sends the chat to the user instead
/// of to a call it can make.
#[cfg(test)]
pub(crate) const DEAD_ENDS: &[&str] = &[
    "yours to change only",
    "ask the user to change",
    "ask the user to do it",
    "ask the user to restore",
    "ask the user to remove",
    "ask the user to mute",
    "ask the user to set",
    "ask the user to sign",
    "ask the user:",
    "user's to change",
    "is not a setting chats can change",
    "can only be chosen by the user",
    "the user adds one in",
    "the user turns it on in",
    "the user signs one in",
    "only the user can set it",
    "only the user can clear it",
    "set by the user in settings",
    "are theirs to do",
    "the user removes the rest",
    "user-only",
    "only the user can",
    "only the user may",
    "is the user's to",
    "is the user's, in settings",
    "only for a chat you created",
    "only a chat you created",
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// Every name Helm knows as a setting, with its access.
    fn every_setting() -> Vec<(&'static str, Access)> {
        CLASSIFIED
            .iter()
            .filter_map(|(k, c)| match c {
                PrefClass::Setting(a) => Some((*k, *a)),
                PrefClass::Internal => None,
            })
            .chain(NAMED.iter().copied())
            .collect()
    }

    /// Every setting resolves to Apply or Stage, the stage text names the key and the next call,
    /// and nothing is listed twice.
    #[test]
    fn every_setting_is_applied_or_staged_and_never_refused() {
        let mut seen = std::collections::HashSet::new();
        for (k, a) in every_setting() {
            assert!(seen.insert(k), "{k} is listed twice");
            assert_eq!(access(k), Some(a), "{k}");
            match route(a, None) {
                Route::Apply => assert_eq!(a, Access::Direct, "{k}"),
                Route::Stage { part, reason } => {
                    let said = stage_message(k, part, reason);
                    assert!(
                        said.contains("app_stage_settings") && said.contains(k),
                        "{said}"
                    );
                    assert!(
                        reason.ends_with('.') && reason.len() <= Access::MAX_REASON,
                        "{k}"
                    );
                    for dead in DEAD_ENDS {
                        assert!(!said.to_lowercase().contains(dead), "{said}");
                    }
                }
            }
        }
        for k in READ_ONLY {
            assert!(seen.insert(k) && access(k).is_none(), "{k}");
        }
        // A part of a Direct key that needs approval stages too, naming the part.
        let part = StagedPart::new("approvals", "It can approve things for you.");
        match route(Access::Direct, Some(&part)) {
            Route::Stage {
                part: Some("approvals"),
                reason,
            } => {
                assert!(stage_message("telegram", Some("approvals"), reason)
                    .contains("telegram.approvals"))
            }
            other => panic!("{other:?}"),
        }
        assert!(direct_message("appearance").contains("app_update_settings"));
        assert!(not_a_setting("selection").contains("not a Helm setting"));
        assert!(access("nonsense").is_none() && access("hubConnection").is_none());
        assert!(
            access("selection").is_none(),
            "internal rows are no setting"
        );
    }

    /// The approval list stays short and each entry names its danger. Adding one means raising
    /// the cap, which is a decision.
    #[test]
    fn the_approval_list_is_short_and_each_entry_says_why() {
        let keys = approval_keys();
        assert!(keys.len() < MAX_APPROVALS, "{keys:?}");
        for k in &keys {
            assert!(
                reason(k).is_some_and(|w| !w.is_empty() && w.ends_with('.')),
                "{k}"
            );
        }
        for must in [
            "agentSettingsAll",
            "workmode",
            "skipPermissions",
            "credentials",
        ] {
            assert!(keys.contains(&must), "{must}");
        }
        // Tuning is Direct, and so is what the old tiers held back.
        for k in [
            "appearance",
            "keybindings",
            "fastMode",
            "localGames",
            "rolloverTokens",
            "rolloverTokensByModel",
        ] {
            assert_eq!(access(k), Some(Access::Direct), "{k}");
        }
        assert!(direct_pref_keys().len() > 3 * keys.len());
        for (id, title, what) in CREDENTIALS {
            assert!(!id.is_empty() && !title.is_empty() && !what.is_empty());
        }
    }

    fn files(dir: &Path, want: &dyn Fn(&str) -> bool, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if path.is_dir() {
                if !["target", "tests", "gen", "node_modules", "generated", "dev"]
                    .contains(&name.as_str())
                {
                    files(&path, want, out);
                }
            } else if want(&name) {
                out.push(path);
            }
        }
    }

    /// The non-test part of a Rust source: whole `#[cfg(test)]` items are dropped.
    fn without_tests(src: &str) -> String {
        let lines: Vec<&str> = src.lines().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < lines.len() {
            if lines[i].trim_start().starts_with("#[cfg(test)]") && !lines[i].starts_with(' ') {
                // Skip the attributes, then the item: to the closing brace at column 0, or the `;`.
                i += 1;
                while i < lines.len() && lines[i].trim_start().starts_with("#[") {
                    i += 1;
                }
                while i < lines.len() {
                    let l = lines[i];
                    i += 1;
                    if l == "}" || l.ends_with(';') {
                        break;
                    }
                }
                continue;
            }
            out.push_str(lines[i]);
            out.push('\n');
            i += 1;
        }
        out
    }

    fn sources() -> (Vec<PathBuf>, Vec<PathBuf>) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..");
        let mut rust = Vec::new();
        files(
            &root.join("host"),
            &|n| n.ends_with(".rs") && n != "tests.rs" && !n.ends_with("_tests.rs"),
            &mut rust,
        );
        let mut ui = Vec::new();
        files(
            &root.join("ui").join("src"),
            &|n| {
                (n.ends_with(".ts") || n.ends_with(".tsx"))
                    && !n.contains(".test.")
                    && !n.ends_with(".d.ts")
            },
            &mut ui,
        );
        assert!(
            rust.len() > 100 && ui.len() > 50,
            "the scan found too few files: wrong root?"
        );
        (rust, ui)
    }

    /// A setting is there because something uses it: its name, or the constant that stands for
    /// it, appears in the app outside the lists that declare and describe settings. One that is
    /// only declared would tell a chat it changed something when nothing did.
    #[test]
    fn every_setting_is_used_by_something() {
        let (rust, ui) = sources();
        let lists = [
            "core/src/prefs/classes.rs",
            "core/src/prefs/mod.rs",
            "hosttools/src/settings_options.rs",
            "hosttools/src/settings_allow.rs",
        ];
        let mut declared = String::new();
        let mut used = String::new();
        for f in rust.iter().chain(ui.iter()) {
            let raw = std::fs::read_to_string(f).unwrap();
            if f.ends_with(lists[1]) {
                declared = raw;
            } else if !lists.iter().any(|l| f.ends_with(l)) {
                used.push_str(&without_tests(&raw));
            }
        }
        // The file that declares the constants also has functions the rest of the app calls: a
        // constant used in one counts, one that is only declared and allowed does not.
        let (head, tail) = declared.split_once("pub const GENERIC_ALLOWLIST").unwrap();
        let tail = tail.split_once("\n];").unwrap().1;
        let functions: String = without_tests(&format!("{head}{tail}"))
            .lines()
            .filter(|l| !l.starts_with("pub const ") && !l.trim_start().starts_with("//"))
            .map(|l| format!("{l}\n"))
            .collect();
        let words: std::collections::HashSet<&str> = used
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .chain(functions.split(|c: char| !c.is_alphanumeric() && c != '_'))
            .collect();
        let constant = |key: &str| {
            let call = format!("PrefKey::classified(\"{key}\")");
            let before = &declared[..declared.find(&call)?];
            before.rsplit("pub const ").next()?.split(':').next()
        };
        let unused: Vec<&str> = helm_core::prefs::classes::CLASSIFIED
            .iter()
            .map(|(k, _)| *k)
            .filter(|k| {
                !used.contains(&format!("\"{k}\""))
                    && !used.contains(&format!("'{k}'"))
                    && !constant(k).is_some_and(|c| words.contains(c))
            })
            .collect();
        assert!(unused.is_empty(), "settings nothing uses: {unused:?}");
    }

    /// No text anywhere in the app tells a chat to ask the user to do what it could not: the
    /// only alternative to changing a setting is staging it. This reads every non-test Rust and
    /// interface source, so writing a dead end again fails here.
    #[test]
    fn no_source_text_sends_a_chat_to_the_user_instead_of_a_call() {
        let (rust, ui) = sources();
        let mut found = Vec::new();
        for f in rust.iter().chain(ui.iter()) {
            // This file lists the phrases it forbids.
            if f.ends_with("hosttools/src/settings_allow.rs") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(f) else {
                continue;
            };
            let text = if f.extension().is_some_and(|e| e == "rs") {
                without_tests(&raw)
            } else {
                raw
            };
            // Comments are for readers of the code, not for chats: only text that can be said to
            // a chat is scanned. A stop for a blocker is how a chat is told to work, not a setting
            // it is turned away from.
            let low = text
                .lines()
                .filter(|l| {
                    let t = l.trim_start();
                    !(t.starts_with("//") || t.starts_with("/*") || t.starts_with('*'))
                })
                .collect::<Vec<_>>()
                .join("\n")
                .to_lowercase()
                .replace("blocker only the user can", "");
            for dead in DEAD_ENDS {
                if low.contains(dead) {
                    found.push(format!("{}: {dead}", f.display()));
                }
            }
        }
        assert!(
            found.is_empty(),
            "text that sends a chat to the user:\n{}",
            found.join("\n")
        );
        // The scanner itself: a dropped test module hides its text, a live line does not.
        let src = "fn a() { \"yours to change only\" }\n#[cfg(test)]\nmod tests {\n    \"ask the user to change it\"\n}\n";
        let kept = without_tests(src);
        assert!(kept.contains("yours to change only") && !kept.contains("ask the user"));
    }
}
