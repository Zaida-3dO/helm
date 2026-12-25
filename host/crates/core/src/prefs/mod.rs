//! Preferences.
//!
//! `preferences` maps a key to a JSON value. Writes are strict: the key must be classified, and the
//! generic writer accepts only [`GENERIC_ALLOWLIST`], validating each value. Reads are lenient: a
//! missing row or one whose JSON does not parse reads as `None`, which every reader maps to its
//! default.

pub mod classes;
mod store;

pub use classes::{classify, Access, PrefClass, PrefKey};

use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::de::DeserializeOwned;
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum PrefError {
    #[error("unknown preference")]
    UnknownPreference,
    #[error("unclassified preference key {0:?}")]
    Unclassified(String),
    #[error("invalid value for {key}: {why}")]
    Invalid {
        key: &'static str,
        why: &'static str,
    },
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
}

pub const SIDEBAR_VISIBLE: PrefKey = PrefKey::classified("sidebarVisible");
pub const INSPECTOR_VISIBLE: PrefKey = PrefKey::classified("inspectorVisible");
pub const SIDEBAR_WIDTH: PrefKey = PrefKey::classified("sidebarWidth");
pub const INSPECTOR_WIDTH: PrefKey = PrefKey::classified("inspectorWidth");
pub const SIDEBAR_VIEW: PrefKey = PrefKey::classified("sidebarView");
pub const TERMINAL_HEIGHT: PrefKey = PrefKey::classified("terminalHeight");
pub const THEME: PrefKey = PrefKey::classified("theme");
pub const COMPACT_SIDEBAR: PrefKey = PrefKey::classified("compactSidebar");
/// Settings > General text sizes (`{interface, response, review}`) and zoom (50 to 200, steps of 10).
pub const FONT_SIZES: PrefKey = PrefKey::classified("fontSizes");
pub const ZOOM_LEVEL: PrefKey = PrefKey::classified("zoomLevel");
/// Settings > Chat: how the composer sends ("mod-enter" or "enter").
pub const SEND_SHORTCUT: PrefKey = PrefKey::classified("sendShortcut");
/// Settings > MCP: whether chats load the user's own Claude Code MCP servers.
pub const NATIVE_MCP: PrefKey = PrefKey::classified("nativeMcp");
/// Settings > MCP: the master switch. Off, no chat loads any MCP server (default on).
pub const MCP_ENABLED: PrefKey = PrefKey::classified("mcpEnabled");
/// Settings > Devices: whether other devices, the user's own and the household's, may run chats
/// on this PC (on when unset).
pub const DEVICE_RUN_FROM_OTHERS: PrefKey = PrefKey::classified("deviceRunFromOthers");
/// The device whose chats New creates and the sidebar toggle shows (a device uid);
/// unset or null is this device.
pub const SELECTED_DEVICE: PrefKey = PrefKey::classified("selectedDevice");
/// Settings > Chat: whether agents may read the code editor's open file and selection.
pub const IDE_CONTEXT: PrefKey = PrefKey::classified("ideContext");
/// Settings > Runtime: whether the composer shows the permission-mode menu (off when missing).
pub const SHOW_PERMISSION_MENU: PrefKey = PrefKey::classified("showPermissionMenu");
/// Settings > Chat: whether sending a message scrolls the chat to the newest message (on when missing).
pub const SCROLL_ON_SEND: PrefKey = PrefKey::classified("scrollOnSend");
/// Settings > Chat: whether tapping Shift twice opens Go to file (on when missing).
pub const DOUBLE_SHIFT: PrefKey = PrefKey::classified("doubleShift");
/// Settings > Chat: whether a chat that has sent its completed report and gone quiet is archived
/// by Helm (on when missing).
pub const ARCHIVE_FINISHED_CHATS: PrefKey = PrefKey::classified("archiveFinishedChats");
/// Send behaviour. Stored as the keys that differ from the defaults, which
/// live in `helm-chats` (`send_behavior::HOME_DEFAULTS`); validated here by shape.
pub const SEND_BEHAVIOR: PrefKey = PrefKey::classified("sendBehavior");
/// The selected chat and project (`{chatId, projectId}`, each a string or null).
pub const SELECTION: PrefKey = PrefKey::classified("selection");
/// Colour mode: "system", "light" or "dark".
pub const APPEARANCE: PrefKey = PrefKey::classified("appearance");
/// Settings > General interface skin: "default" plus the named themes; each
/// comes in the light and dark form the `appearance` mode picks.
pub const INTERFACE_THEME: PrefKey = PrefKey::classified("interfaceTheme");
/// Settings > General interface sounds: `{enabled, volume (0 to 100), themed}`;
/// a missing field reads as its default. The renderer plays the cues.
pub const SOUNDS: PrefKey = PrefKey::classified("sounds");
/// Settings > Appearance motion level: "zen", "standard" or "brainrot", or `{version, mode, custom}`.
pub const DOPAMINE: PrefKey = PrefKey::classified("dopamine");
/// Per-effect animation overrides (an object); null follows the motion level.
pub const ANIMATION_CONTROLS: PrefKey = PrefKey::classified("animationControls");
/// Single theme effects switched on or off by id (see [`THEME_EFFECT_IDS`]).
pub const THEME_EFFECTS: PrefKey = PrefKey::classified("themeEffects");
/// Settings > Appearance: pause animations while the page scrolls (off when missing).
pub const PAUSE_ANIMATIONS_ON_SCROLL: PrefKey = PrefKey::classified("pauseAnimationsOnScroll");
/// Settings > Appearance > Colours: `{profileId | "default": {accentHue, tint, contrast}}`.
pub const CUSTOM_COLOURS: PrefKey = PrefKey::classified("customColours");
/// Settings > Appearance > Desktop pet: `{enabled, kind, size, bubble, position}`; null leaves it off.
pub const DESKTOP_PET: PrefKey = PrefKey::classified("desktopPet");
/// The user's key map: command id → chord, or null for a cleared binding.
pub const KEYBINDINGS: PrefKey = PrefKey::classified("keybindings");
/// Minutes without worker output before a running chat shows as stalled (1 to 1440, default 5).
pub const STALL_MINUTES: PrefKey = PrefKey::classified("stallMinutes");
/// Context size at which an idle chat is asked to roll over into a fresh one (0 to 2 000 000;
/// 0 switches it off). The default lives in `helm-chats` with the roll-over flow.
pub const ROLLOVER_TOKENS: PrefKey = PrefKey::classified("rolloverTokens");
/// The same size for single models: `{modelId: tokens}`. A model left out follows
/// [`ROLLOVER_TOKENS`]; a chat with a size of its own follows neither.
pub const ROLLOVER_TOKENS_BY_MODEL: PrefKey = PrefKey::classified("rolloverTokensByModel");
/// How many of our chats one local model server may carry at once (0 to 12, default 3;
/// 0 switches the cap off). A new local chat waits at its start while the cap is carried.
pub const LOCAL_CHAT_CAP: PrefKey = PrefKey::classified("localChatCap");
/// The percent of the Claude plan windows at which a new Claude chat waits for the window to
/// reset (0 to 100, default 95; 0 switches it off). The default lives in `helm-chats`.
pub const CLAUDE_HOLD_PCT: PrefKey = PrefKey::classified("claudeHoldPct");
/// Transcript element toggles: `{tokens, turnTime, fileChanges, timeline}` each
/// `shown` or `hidden`; strict on write, a missing key reads as shown.
pub const CHAT_ELEMENTS: PrefKey = PrefKey::classified("chatElements");
/// Composer autocomplete: `{enabled}`, off when missing.
pub const AUTOCOMPLETE: PrefKey = PrefKey::classified("autocomplete");
/// The idle-chat check: `{enabled, delayMinutes, prompt}`, on with a 15 minute delay when missing.
pub const TASK_TRIAGE: PrefKey = PrefKey::classified("taskTriage");
/// The model background jobs ask: `{claude, local}` each a name or null; the small default when missing.
pub const BACKGROUND_MODEL: PrefKey = PrefKey::classified("backgroundModel");
/// Settings > Chat: whether the title of a chat on a local model server may be made by Claude's
/// small model from that chat's first message alone (on when missing).
pub const TITLES_LOCAL_VIA_CLAUDE: PrefKey = PrefKey::classified("titlesLocalViaClaude");
/// Settings > General: the sidebar entries the user hides, by id.
pub const HIDDEN_SIDEBAR_ITEMS: PrefKey = PrefKey::classified("hiddenSidebarItems");
/// Settings > Chat: skill names hidden from the `/` menu, without a leading `$`.
pub const HIDDEN_SKILLS: PrefKey = PrefKey::classified("hiddenSkills");
/// Settings > Library: what happens when new items arrive — `off`, `notify` or `chat`.
pub const LIBRARY_ON_ARRIVAL: PrefKey = PrefKey::classified("libraryOnArrival");
/// The chat the Library's arrival note goes to (a chat id); unset means nowhere.
pub const LIBRARY_ARRIVAL_CHAT: PrefKey = PrefKey::classified("libraryArrivalChat");
/// Whether new Library items are fetched to this computer at once (on when missing).
pub const LIBRARY_PREFETCH: PrefKey = PrefKey::classified("libraryPrefetch");

/// Keys the generic `preference` op accepts. Every other key has its own feature operation.
/// The list starts with the layout keys and grows it
/// as features land.
pub const GENERIC_ALLOWLIST: &[PrefKey] = &[
    SIDEBAR_VISIBLE,
    INSPECTOR_VISIBLE,
    SIDEBAR_WIDTH,
    INSPECTOR_WIDTH,
    SIDEBAR_VIEW,
    TERMINAL_HEIGHT,
    THEME,
    COMPACT_SIDEBAR,
    FONT_SIZES,
    ZOOM_LEVEL,
    SEND_SHORTCUT,
    NATIVE_MCP,
    MCP_ENABLED,
    DEVICE_RUN_FROM_OTHERS,
    SELECTED_DEVICE,
    IDE_CONTEXT,
    SHOW_PERMISSION_MENU,
    MODEL_EFFORTS,
    TITLES_LOCAL_VIA_CLAUDE,
    SCROLL_ON_SEND,
    DOUBLE_SHIFT,
    ARCHIVE_FINISHED_CHATS,
    SEND_BEHAVIOR,
    SELECTION,
    APPEARANCE,
    INTERFACE_THEME,
    SOUNDS,
    KEYBINDINGS,
    STALL_MINUTES,
    ROLLOVER_TOKENS,
    ROLLOVER_TOKENS_BY_MODEL,
    LOCAL_CHAT_CAP,
    CHAT_ELEMENTS,
    AUTOCOMPLETE,
    TASK_TRIAGE,
    BACKGROUND_MODEL,
    HIDDEN_SIDEBAR_ITEMS,
    HIDDEN_SKILLS,
    LIBRARY_ON_ARRIVAL,
    LIBRARY_ARRIVAL_CHAT,
    LIBRARY_PREFETCH,
    DOPAMINE,
    ANIMATION_CONTROLS,
    THEME_EFFECTS,
    PAUSE_ANIMATIONS_ON_SCROLL,
    CUSTOM_COLOURS,
    DESKTOP_PET,
    // The person's own tick in Settings; a chat stages it for approval instead.
    PrefKey::classified("updateWithoutAsking"),
];

/// Settings > Runtime: the model, effort and reply length new chats start with, per profile:
/// `{profileId: {model, effort, responseVerbosity}}`, each field optional. A field a profile has
/// not set reads from `newChat` and `responseVerbosity`, which stay as the install-wide fallback.
pub const PROFILE_DEFAULTS: PrefKey = PrefKey::classified("profileDefaults");

/// The last effort each profile picked for each model: `{profileId: {model: effort}}`. A chat
/// switched to a model, or a model made the default for new chats, starts at its entry. With no
/// profile yet the entry sits under [`NO_PROFILE`].
pub const MODEL_EFFORTS: PrefKey = PrefKey::classified("modelEfforts");

/// The key of the install-wide entry in [`MODEL_EFFORTS`], for an install with no profile.
pub const NO_PROFILE: &str = "default";

/// A chat model that names a picture model; one can never be the default for new chats.
const PICTURE_MODEL_PREFIX: &str = "image/";

/// A size a chat may roll over at: 0 for never, and nothing below the context a fresh chat starts
/// with, where it would roll over every other turn.
fn rollover_tokens(value: &Value) -> bool {
    matches!(value.as_i64(), Some(0 | 50_000..=2_000_000))
}

/// Whether `id` can name a model in a map keyed by model.
fn model_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && !id.chars().any(char::is_control)
}

/// The most models one profile keeps a last effort for.
const MODEL_EFFORTS_EACH: usize = 128;

/// Whether `id` can key a profile's entry: 1 to 64 visible bytes.
fn usable_profile_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && !crate::hidden::has_hidden(id)
}

/// The profile a new chat and the Runtime settings belong to right now: the one the sidebar
/// shows, else the home profile (while it shows all of them). `None` before profiles exist.
pub fn acting_profile(conn: &Connection) -> Option<String> {
    match read(conn, "activeProfile") {
        Some(Value::String(id)) if id != "all" && usable_profile_id(&id) => Some(id),
        _ => conn
            .query_row("SELECT id FROM profiles WHERE is_home = 1", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .ok()
            .flatten()
            .filter(|id| usable_profile_id(id)),
    }
}

/// One field of a profile's entry in [`PROFILE_DEFAULTS`], when that profile has set it. A stored
/// `null` is a choice too (a model of "Claude Code's own default"), so it is returned as `Some`.
pub fn profile_default(conn: &Connection, profile: Option<&str>, field: &str) -> Option<Value> {
    read(conn, PROFILE_DEFAULTS.name())?
        .get(profile?)?
        .get(field)
        .cloned()
}

/// Save fields of one profile's entry in [`PROFILE_DEFAULTS`]: its other fields and every other
/// profile's entry stay as they are.
pub fn set_profile_defaults(
    tx: &Transaction<'_>,
    profile: &str,
    fields: &[(&str, Value)],
) -> Result<(), PrefError> {
    if !usable_profile_id(profile) {
        return Err(PrefError::Invalid {
            key: "profileDefaults",
            why: "profile keys must be 1 to 64 visible bytes",
        });
    }
    let mut all = match read(tx, PROFILE_DEFAULTS.name()) {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    let mut entry = match all.remove(profile) {
        Some(Value::Object(e)) => e,
        _ => serde_json::Map::new(),
    };
    for (k, v) in fields {
        entry.insert((*k).to_owned(), v.clone());
    }
    all.insert(profile.to_owned(), Value::Object(entry));
    set(tx, PROFILE_DEFAULTS, &Value::Object(all))
}

/// The theme effects `themeEffects` can switch, by id.
pub const THEME_EFFECT_IDS: &[&str] = &[
    "trail",
    "cursors",
    "cursorGlow",
    "edgeLights",
    "particles",
    "gloss",
    "frames",
    "typing",
    "results",
];

/// The stored value, or `None` when the row is missing or its JSON does not parse.
pub fn read(conn: &Connection, key: &str) -> Option<Value> {
    let raw: Option<String> = conn
        .query_row("SELECT value FROM preferences WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()
        .ok()
        .flatten();
    raw.and_then(|s| serde_json::from_str(&s).ok())
        .map(|v| migrate_legacy(key, v))
}

/// The ids the interface skins had before they were renamed, and what each is called now.
const LEGACY_SKINS: [(&str, &str); 7] = [
    ("windows-xp", "retro-desktop"),
    ("slack", "team-chat"),
    ("chrome", "browser"),
    ("intellij", "ide"),
    ("discord", "community"),
    ("reddit", "forum"),
    ("wikipedia", "encyclopedia"),
];

/// A stored value written before a rename, moved to its current form; anything else passes
/// through. Applied when a value is read and when one is written, so a chosen skin never resets.
fn migrate_legacy(key: &str, value: Value) -> Value {
    if key == "interfaceTheme" {
        if let Some(new) = value
            .as_str()
            .and_then(|s| LEGACY_SKINS.iter().find(|(old, _)| *old == s))
        {
            return Value::String(new.1.to_string());
        }
    }
    value
}

/// The stored value as `T`, or `default` when missing, unparseable or the wrong shape.
pub fn get_or<T: DeserializeOwned>(conn: &Connection, key: PrefKey, default: T) -> T {
    read(conn, key.name())
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or(default)
}

/// Generic validation; other keys are validated by their owning feature.
pub fn validate(key: PrefKey, value: &Value) -> Result<(), PrefError> {
    let k = key.name();
    let int_in = |lo: i64, hi: i64, why: &'static str| match value.as_i64() {
        Some(n) if (lo..=hi).contains(&n) => Ok(()),
        _ => Err(PrefError::Invalid { key: k, why }),
    };
    match k {
        "sidebarView" => match value.as_str() {
            Some("projects" | "activity") => Ok(()),
            _ => Err(PrefError::Invalid {
                key: k,
                why: "must be projects or activity",
            }),
        },
        "sidebarVisible" | "inspectorVisible" | "compactSidebar" => {
            if value.is_boolean() {
                Ok(())
            } else {
                Err(PrefError::Invalid {
                    key: k,
                    why: "must be true or false",
                })
            }
        }
        "nativeMcp" | "mcpEnabled" | "ideContext" | "titlesLocalViaClaude" | "scrollOnSend"
        | "doubleShift" | "archiveFinishedChats" | "pauseAnimationsOnScroll"
        | "deviceRunFromOthers" | "updateWithoutAsking" | "libraryPrefetch"
        | "showPermissionMenu" => {
            if value.is_boolean() {
                Ok(())
            } else {
                Err(PrefError::Invalid {
                    key: k,
                    why: "must be true or false",
                })
            }
        }
        "libraryOnArrival" => match value.as_str() {
            Some("off" | "notify" | "chat") => Ok(()),
            _ => Err(PrefError::Invalid {
                key: k,
                why: "must be off, notify or chat",
            }),
        },
        "libraryArrivalChat" => match value {
            Value::String(s) if s.len() <= 200 => Ok(()),
            _ => Err(PrefError::Invalid {
                key: k,
                why: "must be a chat id of at most 200 bytes",
            }),
        },
        "zoomLevel" => match value.as_i64() {
            Some(n) if (50..=200).contains(&n) && n % 10 == 0 => Ok(()),
            _ => Err(PrefError::Invalid {
                key: k,
                why: "must be 50 to 200 in steps of 10",
            }),
        },
        "sendShortcut" => match value.as_str() {
            Some("enter" | "mod-enter") => Ok(()),
            _ => Err(PrefError::Invalid {
                key: k,
                why: "must be enter or mod-enter",
            }),
        },
        "fontSizes" => match value.as_object() {
            Some(m)
                if m.iter().all(|(name, v)| match (name.as_str(), v.as_i64()) {
                    ("interface", Some(n)) => (11..=20).contains(&n),
                    ("response", Some(n)) => (11..=24).contains(&n),
                    ("review", Some(n)) => (9..=20).contains(&n),
                    _ => false,
                }) =>
            {
                Ok(())
            }
            _ => Err(PrefError::Invalid {
                key: k,
                why: "maps interface (11-20), response (11-24) and review (9-20) to whole sizes",
            }),
        },
        "selectedDevice" => {
            if value.is_null()
                || value
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s.len() <= 200)
            {
                Ok(())
            } else {
                Err(PrefError::Invalid {
                    key: k,
                    why: "must be null or a device id of 1 to 200 bytes",
                })
            }
        }
        "sidebarWidth" => int_in(200, 4096, "must be 200 to 4096"),
        "inspectorWidth" => int_in(280, 4096, "must be 280 to 4096"),
        "terminalHeight" => int_in(80, 4096, "must be 80 to 4096"),
        "stallMinutes" => int_in(1, 1440, "must be 1 to 1440"),
        "rolloverTokens" if rollover_tokens(value) => Ok(()),
        "rolloverTokens" => Err(PrefError::Invalid {
            key: k,
            why: "must be 0 (switched off) or 50000 to 2000000",
        }),
        "rolloverTokensByModel" => match value.as_object() {
            Some(m) if m.len() <= 128 && m.iter().all(|(id, n)| model_id(id) && rollover_tokens(n)) => {
                Ok(())
            }
            _ => Err(PrefError::Invalid {
                key: k,
                why: "must be {model id: 0 (never) or 50000 to 2000000}, at most 128 models",
            }),
        },
        "localChatCap" => int_in(0, 12, "must be 0 to 12"),
        "claudeHoldPct" => int_in(0, 100, "must be 0 to 100 (0 switches it off)"),
        "autocomplete" => match value.as_object() {
            Some(m) if m.len() == 1 && m.get("enabled").is_some_and(Value::is_boolean) => Ok(()),
            _ => Err(PrefError::Invalid {
                key: k,
                why: "is {enabled: true or false}",
            }),
        },
        "taskTriage" => match value.as_object() {
            Some(m)
                if m.iter().all(|(k, v)| match k.as_str() {
                    "enabled" => v.is_boolean(),
                    "delayMinutes" => v.as_i64().is_some_and(|n| (0..=1440).contains(&n)),
                    "prompt" => v.is_null() || v.as_str().is_some_and(|s| s.len() <= 8000),
                    _ => false,
                }) =>
            {
                Ok(())
            }
            _ => Err(PrefError::Invalid {
                key: k,
                why: "is {enabled, delayMinutes (0 to 1440), prompt (text or null)}",
            }),
        },
        "backgroundModel" => match value.as_object() {
            Some(m)
                if m.iter().all(|(k, v)| match k.as_str() {
                    "claude" | "local" => {
                        v.is_null()
                            || v.as_str()
                                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 200)
                    }
                    _ => false,
                }) =>
            {
                Ok(())
            }
            _ => Err(PrefError::Invalid {
                key: k,
                why: "is {claude (a name or null), local (a name or null)}",
            }),
        },
        "chatElements" => match value.as_object() {
            Some(m)
                if m.iter().all(|(k, v)| {
                    matches!(
                        k.as_str(),
                        "tokens" | "turnTime" | "fileChanges" | "timeline"
                    ) && matches!(v.as_str(), Some("shown" | "hidden"))
                }) =>
            {
                Ok(())
            }
            _ => Err(PrefError::Invalid {
                key: k,
                why: "maps tokens, turnTime, fileChanges and timeline to shown or hidden",
            }),
        },
        "sendBehavior" => validate_send_behavior(value),
        "hiddenSidebarItems" => validate_name_list(
            value,
            "hiddenSidebarItems",
            9,
            |n| SIDEBAR_ITEM_IDS.contains(&n),
            "lists sidebar entries by id, each once",
        ),
        "hiddenSkills" => validate_name_list(
            value,
            "hiddenSkills",
            512,
            |n| !n.is_empty() && n.len() <= 128 && !n.starts_with('$'),
            "lists skill names without a leading $, each once",
        ),
        "dictationMic" => match value.as_object() {
            Some(m)
                if m.len() == 2
                    && m.get("uid")
                        .and_then(Value::as_str)
                        .is_some_and(|u| !u.is_empty() && u.len() <= 512)
                    && m.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.len() <= 256) =>
            {
                Ok(())
            }
            _ => Err(PrefError::Invalid {
                key: k,
                why: "is {uid (1 to 512 bytes), name (at most 256 bytes)}",
            }),
        },
        "globalHotkey" => match value.as_str() {
            Some(s) if s.len() <= 64 => Ok(()),
            _ => Err(PrefError::Invalid {
                key: k,
                why: "must be a shortcut of at most 64 bytes, or empty",
            }),
        },
        "selection" => validate_selection(value),
        "appearance" => match value.as_str() {
            Some("system" | "light" | "dark") => Ok(()),
            _ => Err(PrefError::Invalid {
                key: k,
                why: "must be system, light or dark",
            }),
        },
        "interfaceTheme" => match value.as_str() {
            Some(
                "default" | "retro-desktop" | "team-chat" | "browser" | "terminal" | "ide"
                | "community" | "forum" | "encyclopedia",
            ) => Ok(()),
            _ => Err(PrefError::Invalid {
                key: k,
                why: "must be default, retro-desktop, team-chat, browser, terminal, ide, \
                      community, forum or encyclopedia",
            }),
        },
        "sounds" => match value.as_object() {
            Some(m)
                if m.iter().all(|(name, v)| match (name.as_str(), v) {
                    ("enabled" | "themed" | "cues" | "focused", Value::Bool(_)) => true,
                    ("volume", v) => v.as_i64().is_some_and(|n| (0..=100).contains(&n)),
                    _ => false,
                }) =>
            {
                Ok(())
            }
            _ => Err(PrefError::Invalid {
                key: k,
                why: "takes enabled, themed, cues and focused (true/false) and volume (a whole number 0 to 100)",
            }),
        },
        "dopamine" => validate_dopamine(value),
        "themeEffects" => validate_theme_effects(value),
        "animationControls" => {
            if value.is_object() {
                Ok(())
            } else {
                Err(PrefError::Invalid {
                    key: k,
                    why: "must be an object",
                })
            }
        }
        "customColours" => validate_custom_colours(value),
        "profileDefaults" => validate_profile_defaults(value),
        "newChat" => match value.get("model").and_then(Value::as_str) {
            Some(m) if m.trim().starts_with(PICTURE_MODEL_PREFIX) => Err(PrefError::Invalid {
                key: k,
                why: "a picture model cannot be the default for new chats",
            }),
            _ => Ok(()),
        },
        "modelEfforts" => validate_model_efforts(value),
        "desktopPet" => validate_desktop_pet(value),
        "keybindings" => validate_keybindings(value),
        _ => Ok(()),
    }
}

/// `dopamine` is a level name, or a document `{version, mode, custom}` whose fields are optional.
fn validate_dopamine(value: &Value) -> Result<(), PrefError> {
    let bad = |why: &'static str| PrefError::Invalid {
        key: "dopamine",
        why,
    };
    if matches!(value.as_str(), Some("zen" | "standard" | "brainrot")) {
        return Ok(());
    }
    let Some(map) = value.as_object() else {
        return Err(bad(
            "must be zen, standard, brainrot or {version, mode, custom}",
        ));
    };
    for (k, v) in map {
        let ok = match k.as_str() {
            "version" => v.as_u64().is_some(),
            "mode" => matches!(v.as_str(), Some("zen" | "standard" | "brainrot" | "custom")),
            "custom" => v.is_object(),
            _ => return Err(bad("has an unknown key")),
        };
        if !ok {
            return Err(bad("has a value of the wrong kind"));
        }
    }
    Ok(())
}

/// `themeEffects` maps known effect ids to true or false.
fn validate_theme_effects(value: &Value) -> Result<(), PrefError> {
    let fine = value.as_object().is_some_and(|m| {
        m.iter()
            .all(|(id, v)| THEME_EFFECT_IDS.contains(&id.as_str()) && v.is_boolean())
    });
    if fine {
        Ok(())
    } else {
        Err(PrefError::Invalid {
            key: "themeEffects",
            why: "maps known effect ids to true or false",
        })
    }
}

/// `customColours`: at most 16 entries keyed by a profile id (or "default") of 1 to 64 bytes; each
/// entry holds only `accentHue` (0 to 359 or null), `tint` and `contrast`.
fn validate_custom_colours(value: &Value) -> Result<(), PrefError> {
    let bad = |why: &'static str| PrefError::Invalid {
        key: "customColours",
        why,
    };
    let Some(map) = value.as_object() else {
        return Err(bad("must be an object keyed by profile"));
    };
    if map.len() > 16 {
        return Err(bad("has more than 16 entries"));
    }
    for (profile, entry) in map {
        if profile.is_empty() || profile.len() > 64 || crate::hidden::has_hidden(profile) {
            return Err(bad("profile keys must be 1 to 64 visible bytes"));
        }
        let Some(fields) = entry.as_object() else {
            return Err(bad("each entry must be {accentHue, tint, contrast}"));
        };
        for (name, v) in fields {
            let ok = match name.as_str() {
                "accentHue" => v.is_null() || v.as_i64().is_some_and(|n| (0..=359).contains(&n)),
                "tint" => matches!(v.as_str(), Some("none" | "soft" | "strong")),
                "contrast" => matches!(v.as_str(), Some("standard" | "more")),
                _ => return Err(bad("an entry has only accentHue, tint and contrast")),
            };
            if !ok {
                return Err(bad(
                    "accentHue is 0 to 359 or null, tint is none, soft or strong, contrast is standard or more",
                ));
            }
        }
    }
    Ok(())
}

/// `profileDefaults`: at most 16 entries keyed by a profile id of 1 to 64 bytes; each entry holds
/// only `model` (a name of at most 200 bytes, or null for Claude Code's own default), `effort` (a
/// word of at most 16 bytes) and `responseVerbosity` (low, medium or high). The host checks an
/// effort against the catalogue when it saves one.
fn validate_profile_defaults(value: &Value) -> Result<(), PrefError> {
    let bad = |why: &'static str| PrefError::Invalid {
        key: "profileDefaults",
        why,
    };
    let Some(map) = value.as_object() else {
        return Err(bad("must be an object keyed by profile"));
    };
    if map.len() > 16 {
        return Err(bad("has more than 16 entries"));
    }
    for (profile, entry) in map {
        if !usable_profile_id(profile) {
            return Err(bad("profile keys must be 1 to 64 visible bytes"));
        }
        let Some(fields) = entry.as_object() else {
            return Err(bad("each entry must be {model, effort, responseVerbosity}"));
        };
        for (name, v) in fields {
            let ok = match name.as_str() {
                "model" => {
                    v.is_null()
                        || v.as_str().is_some_and(|m| {
                            m.len() <= 200
                                && !m.chars().any(char::is_control)
                                && !m.trim().starts_with(PICTURE_MODEL_PREFIX)
                        })
                }
                "effort" => v.as_str().is_some_and(|e| !e.is_empty() && e.len() <= 16),
                "responseVerbosity" => matches!(v.as_str(), Some("low" | "medium" | "high")),
                _ => return Err(bad("an entry has only model, effort and responseVerbosity")),
            };
            if !ok {
                return Err(bad(
                    "model is a name or null, effort is a short word, responseVerbosity is low, medium or high",
                ));
            }
        }
    }
    Ok(())
}

/// The last effort `profile` picked for each model, by model id (empty when none).
pub fn model_efforts(
    conn: &Connection,
    profile: Option<&str>,
) -> std::collections::BTreeMap<String, String> {
    read(conn, MODEL_EFFORTS.name())
        .as_ref()
        .and_then(|all| all.get(profile.unwrap_or(NO_PROFILE)))
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// Remember `effort` as the last one `profile` picked for `model`; other models and other
/// profiles keep theirs. A profile that would hold too many models drops another one.
pub fn set_model_effort(
    tx: &Transaction<'_>,
    profile: Option<&str>,
    model: &str,
    effort: &str,
) -> Result<(), PrefError> {
    let who = profile.unwrap_or(NO_PROFILE);
    if !usable_profile_id(who) {
        return Err(PrefError::Invalid {
            key: "modelEfforts",
            why: "profile keys must be 1 to 64 visible bytes",
        });
    }
    let mut all = match read(tx, MODEL_EFFORTS.name()) {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    let mut entry = match all.remove(who) {
        Some(Value::Object(e)) => e,
        _ => serde_json::Map::new(),
    };
    entry.insert(model.to_owned(), Value::String(effort.to_owned()));
    while entry.len() > MODEL_EFFORTS_EACH {
        let Some(first) = entry.keys().find(|k| k.as_str() != model).cloned() else {
            break;
        };
        entry.remove(&first);
    }
    all.insert(who.to_owned(), Value::Object(entry));
    set(tx, MODEL_EFFORTS, &Value::Object(all))
}

/// `modelEfforts`: at most 16 entries keyed by a profile id of 1 to 64 bytes; each holds up to 128
/// models (a name of at most 200 bytes) with an effort that is a short lowercase word. The host
/// checks an effort against the catalogue when it saves one.
fn validate_model_efforts(value: &Value) -> Result<(), PrefError> {
    let bad = |why: &'static str| PrefError::Invalid {
        key: "modelEfforts",
        why,
    };
    let Some(map) = value.as_object() else {
        return Err(bad("must be an object keyed by profile"));
    };
    if map.len() > 16 {
        return Err(bad("has more than 16 entries"));
    }
    for (profile, entry) in map {
        if !usable_profile_id(profile) {
            return Err(bad("profile keys must be 1 to 64 visible bytes"));
        }
        let Some(models) = entry.as_object() else {
            return Err(bad("each entry must be {model: effort}"));
        };
        if models.len() > MODEL_EFFORTS_EACH {
            return Err(bad("an entry has more than 128 models"));
        }
        for (model, effort) in models {
            let effort_ok = effort.as_str().is_some_and(|e| {
                !e.is_empty() && e.len() <= 16 && e.bytes().all(|b| b.is_ascii_lowercase())
            });
            if !model_id(model) || !effort_ok {
                return Err(bad(
                    "models are names of at most 200 bytes, efforts are short lowercase words",
                ));
            }
        }
    }
    Ok(())
}

/// `desktopPet`: `enabled` and `bubble` are true or false, `kind` is puffin, crab or lantern, `size`
/// is s, m or l, and `position` is null or the window's top-left corner in screen pixels. Each
/// field is optional; a missing one reads as its default.
fn validate_desktop_pet(value: &Value) -> Result<(), PrefError> {
    let bad = |why: &'static str| PrefError::Invalid {
        key: "desktopPet",
        why,
    };
    let Some(map) = value.as_object() else {
        return Err(bad("must be an object"));
    };
    let coordinate = |v: Option<&Value>| {
        v.and_then(Value::as_i64)
            .is_some_and(|n| (-100_000..=100_000).contains(&n))
    };
    for (name, v) in map {
        let ok = match name.as_str() {
            "enabled" | "bubble" => v.is_boolean(),
            "kind" => matches!(v.as_str(), Some("puffin" | "crab" | "lantern")),
            "size" => matches!(v.as_str(), Some("s" | "m" | "l")),
            "position" => {
                v.is_null()
                    || v.as_object().is_some_and(|p| {
                        p.len() == 2 && coordinate(p.get("x")) && coordinate(p.get("y"))
                    })
            }
            _ => return Err(bad("has an unknown key")),
        };
        if !ok {
            return Err(bad(
                "takes enabled and bubble (true/false), kind (puffin, crab or lantern), size (s, m or l) and position ({x, y} or null)",
            ));
        }
    }
    Ok(())
}

/// `keybindings`: at most 500 entries, ids and chords of at most 100 bytes; a null chord is a
/// cleared binding, and none may hold an invisible or direction-changing character. Chord grammar
/// and conflicts are checked by the UI's registry (and, for a chat's change, by the settings tool).
fn validate_keybindings(value: &Value) -> Result<(), PrefError> {
    let bad = |why: &'static str| PrefError::Invalid {
        key: "keybindings",
        why,
    };
    let Some(map) = value.as_object() else {
        return Err(bad("must be an object"));
    };
    if map.len() > 500 {
        return Err(bad("has more than 500 entries"));
    }
    for (k, v) in map {
        let ok_chord = v.is_null() || v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 100);
        if k.is_empty() || k.len() > 100 || !ok_chord {
            return Err(bad("entries must map an id to a chord or null"));
        }
        if crate::hidden::has_hidden(k) || v.as_str().is_some_and(crate::hidden::has_hidden) {
            return Err(bad(
                "ids and chords cannot hold invisible or direction-changing characters",
            ));
        }
    }
    Ok(())
}

/// `selection` is `{chatId, projectId}`; each is null or an id of at most 200 bytes.
fn validate_selection(value: &Value) -> Result<(), PrefError> {
    let bad = |why: &'static str| PrefError::Invalid {
        key: "selection",
        why,
    };
    let Some(map) = value.as_object() else {
        return Err(bad("must be an object"));
    };
    for (k, v) in map {
        if !matches!(k.as_str(), "chatId" | "projectId") {
            return Err(bad("has an unknown key"));
        }
        let ok = v.is_null() || v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 200);
        if !ok {
            return Err(bad("ids must be null or 1 to 200 bytes"));
        }
    }
    Ok(())
}

/// The sidebar entries that can be hidden.
const SIDEBAR_ITEM_IDS: &[&str] = &[
    "newChat",
    "search",
    "swarm",
    "attention",
    "tasks",
    "saved",
    "schedules",
    "archived",
    "coder",
];

/// A list of distinct strings, at most `max` long, each accepted by `ok`.
fn validate_name_list(
    value: &Value,
    key: &'static str,
    max: usize,
    ok: impl Fn(&str) -> bool,
    why: &'static str,
) -> Result<(), PrefError> {
    let bad = PrefError::Invalid { key, why };
    let Some(items) = value.as_array() else {
        return Err(bad);
    };
    let mut seen = std::collections::HashSet::new();
    let fine = items.len() <= max
        && items
            .iter()
            .all(|v| v.as_str().is_some_and(|n| ok(n) && seen.insert(n)));
    if fine {
        Ok(())
    } else {
        Err(bad)
    }
}

/// `sendBehavior` holds a subset of its five keys; unknown keys are refused.
fn validate_send_behavior(value: &Value) -> Result<(), PrefError> {
    let bad = |why: &'static str| PrefError::Invalid {
        key: "sendBehavior",
        why,
    };
    let Some(map) = value.as_object() else {
        return Err(bad("must be an object"));
    };
    for (k, v) in map {
        let ok = match k.as_str() {
            // "queue" is a retired choice; it is still accepted so an old stored value is not an error
            // (it reads as "asap").
            "mode" => matches!(v.as_str(), Some("queue" | "asap" | "interrupt")),
            "showChoices" | "toolStop" => v.is_boolean(),
            "waitLimitSeconds" => {
                v.is_null() || v.as_u64().is_some_and(|n| (5..=3600).contains(&n))
            }
            "longCommands" => matches!(v.as_str(), Some("off" | "warn" | "redirect")),
            _ => return Err(bad("has an unknown key")),
        };
        if !ok {
            return Err(bad("has a value out of range"));
        }
    }
    Ok(())
}

/// Write a known key through the single writer. `Value::Null` deletes the row.
pub fn set(tx: &Transaction<'_>, key: PrefKey, value: &Value) -> Result<(), PrefError> {
    if value.is_null() {
        return store::delete_row(tx, key.name());
    }
    let value = &migrate_legacy(key.name(), value.clone());
    validate(key, value)?;
    store::put_row(tx, key.name(), value)
}

/// The generic writer behind the `preference` op: allowlisted keys only.
pub fn set_generic(tx: &Transaction<'_>, key: &str, value: &Value) -> Result<PrefKey, PrefError> {
    let key = GENERIC_ALLOWLIST
        .iter()
        .copied()
        .find(|k| k.name() == key)
        .ok_or(PrefError::UnknownPreference)?;
    set(tx, key, value)?;
    Ok(key)
}

/// Write a dynamic or otherwise runtime-named key. Unclassified keys are refused by the writer
/// (a panic in debug builds).
pub fn set_raw(tx: &Transaction<'_>, key: &str, value: &Value) -> Result<(), PrefError> {
    if value.is_null() {
        store::delete_row(tx, key)
    } else {
        store::put_row(tx, key, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{tests::temp_db, MigrationRegistry};
    use serde_json::json;

    #[test]
    fn round_trip_and_delete() {
        let (_d, db) = temp_db(&MigrationRegistry::new());
        db.write(|tx| set(tx, SIDEBAR_WIDTH, &json!(320))).unwrap();
        let w: i64 = db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(get_or(tx, SIDEBAR_WIDTH, 0)))
            .unwrap();
        assert_eq!(w, 320);
        db.write(|tx| set(tx, SIDEBAR_WIDTH, &Value::Null)).unwrap();
        let w: i64 = db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(get_or(tx, SIDEBAR_WIDTH, 250)))
            .unwrap();
        assert_eq!(w, 250);
    }

    #[test]
    fn bad_json_reads_as_the_default() {
        let (_d, db) = temp_db(&MigrationRegistry::new());
        // Plant a corrupt row directly (simulating an older or damaged profile).
        db.write(|tx| {
            tx.execute(
                "INSERT INTO preferences(key, value) VALUES ('sidebarWidth', '{not json')",
                [],
            )
        })
        .unwrap();
        let w: i64 = db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(get_or(tx, SIDEBAR_WIDTH, 250)))
            .unwrap();
        assert_eq!(w, 250);
        db.write(|tx| set(tx, SIDEBAR_WIDTH, &json!(300))).unwrap();
        // A readable row of the wrong shape also falls back.
        let wrong_shape: bool = db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(get_or(tx, SIDEBAR_WIDTH, false)))
            .unwrap();
        assert!(!wrong_shape);
    }

    #[test]
    fn generic_writer_refuses_unknown_keys_and_bad_values() {
        let (_d, db) = temp_db(&MigrationRegistry::new());
        let r = db.write(|tx| set_generic(tx, "agentSettingsAll", &json!(true)));
        assert!(matches!(r, Err(PrefError::UnknownPreference)));
        let r = db.write(|tx| set_generic(tx, "sidebarWidth", &json!(10)));
        assert!(matches!(r, Err(PrefError::Invalid { .. })));
        let r = db.write(|tx| set_generic(tx, "sidebarView", &json!("tree")));
        assert!(matches!(r, Err(PrefError::Invalid { .. })));
        assert!(db
            .write(|tx| set_generic(tx, "sidebarView", &json!("activity")))
            .is_ok());
    }

    #[test]
    fn settings_general_chat_and_mcp_keys_save_through_the_generic_writer() {
        let (_d, db) = temp_db(&MigrationRegistry::new());
        for (key, ok, bad) in [
            ("zoomLevel", json!(130), json!(125)),
            ("sendShortcut", json!("enter"), json!("ctrl-enter")),
            ("nativeMcp", json!(false), json!("no")),
            ("mcpEnabled", json!(false), json!("no")),
            ("selectedDevice", json!("dev-7"), json!(42)),
            ("selectedDevice", Value::Null, json!("")),
            ("ideContext", json!(true), json!(1)),
            ("showPermissionMenu", json!(true), json!("yes")),
            (
                "modelEfforts",
                json!({"p-1": {"opus": "high", "local/s/m": "low"}}),
                json!({"p-1": {"opus": "HIGH"}}),
            ),
            ("modelEfforts", json!({"p-1": {}}), json!({"": {}})),
            ("modelEfforts", json!({}), json!({"p-1": "high"})),
            ("titlesLocalViaClaude", json!(false), json!("no")),
            ("scrollOnSend", json!(false), json!("no")),
            ("doubleShift", json!(false), json!("no")),
            ("archiveFinishedChats", json!(false), json!("no")),
            ("rolloverTokens", json!(180_000), json!("soon")),
            ("rolloverTokens", json!(0), json!(2_000_001)),
            ("rolloverTokens", json!(50_000), json!(49_999)),
            ("rolloverTokens", json!(0), json!(1)),
            (
                "rolloverTokensByModel",
                json!({"opus": 600_000, "local/s/m": 0}),
                json!({"opus": 1}),
            ),
            ("rolloverTokensByModel", json!({}), json!({"": 300_000})),
            ("rolloverTokensByModel", json!({}), json!(300_000)),
            (
                "fontSizes",
                json!({"interface": 14, "response": 16}),
                json!({"interface": 40}),
            ),
            (
                "sounds",
                json!({"volume": 30, "enabled": false}),
                json!({"volume": 101}),
            ),
            ("sounds", json!({"themed": false}), json!({"loud": true})),
            ("sounds", json!({}), json!({"volume": 45.5})),
            (
                "sounds",
                json!({"cues": true, "focused": false}),
                json!({"cues": 1}),
            ),
            ("dopamine", json!("zen"), json!("calm")),
            (
                "dopamine",
                json!({"version": 1, "mode": "custom", "custom": {}}),
                json!({"mode": "loud"}),
            ),
            ("dopamine", json!({}), json!(5)),
            (
                "themeEffects",
                json!({"trail": true, "gloss": false}),
                json!({"sparkle": true}),
            ),
            ("themeEffects", json!({}), json!({"trail": "yes"})),
            ("animationControls", json!({"typing": "off"}), json!([1])),
            ("pauseAnimationsOnScroll", json!(true), json!("yes")),
            (
                "customColours",
                json!({
                    "default": {"accentHue": 4, "tint": "soft", "contrast": "more"},
                    "p-1": {"accentHue": null}
                }),
                json!({"default": {"accentHue": 360}}),
            ),
            ("customColours", json!({"default": {}}), json!({"": {}})),
            (
                "customColours",
                json!({}),
                json!({"default": {"tint": "heavy"}}),
            ),
            (
                "customColours",
                json!({"default": {"accentHue": 0}}),
                json!({"default": {"accent": 4}}),
            ),
            (
                "customColours",
                json!({}),
                Value::Object([("x".repeat(65), json!({}))].into_iter().collect()),
            ),
            ("customColours", json!({}), json!([1])),
            (
                "desktopPet",
                json!({"enabled": true, "kind": "crab", "size": "l", "bubble": false, "position": {"x": -20, "y": 40}}),
                json!({"kind": "gull"}),
            ),
            (
                "desktopPet",
                json!({"position": null}),
                json!({"position": {"x": 1}}),
            ),
            ("desktopPet", json!({}), json!({"enabled": "yes"})),
            ("desktopPet", json!({"size": "s"}), json!({"roams": true})),
        ] {
            assert!(db.write(|tx| set_generic(tx, key, &ok)).is_ok(), "{key}");
            let r = db.write(|tx| set_generic(tx, key, &bad));
            assert!(matches!(r, Err(PrefError::Invalid { .. })), "{key} {bad}");
        }
        // Sixteen profiles' colours fit; a seventeenth does not.
        let many = |n: usize| {
            Value::Object(
                (0..n)
                    .map(|i| (format!("p{i}"), json!({"accentHue": i})))
                    .collect(),
            )
        };
        assert!(db
            .write(|tx| set_generic(tx, "customColours", &many(16)))
            .is_ok());
        let r = db.write(|tx| set_generic(tx, "customColours", &many(17)));
        assert!(matches!(r, Err(PrefError::Invalid { .. })));
        let z = db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(read(tx, "zoomLevel")))
            .unwrap();
        assert_eq!(z, Some(json!(130)));
    }

    #[test]
    fn profile_defaults_are_kept_per_profile_and_validated() {
        let (_d, db) = temp_db(&MigrationRegistry::new());
        let acting = || {
            db.snapshot(|tx| Ok::<_, rusqlite::Error>(acting_profile(tx)))
                .unwrap()
        };
        let field = |p: Option<&str>, f: &str| {
            db.snapshot(|tx| Ok::<_, rusqlite::Error>(profile_default(tx, p, f)))
                .unwrap()
        };
        // No profiles table and none chosen: nobody is acting, so nothing is per profile.
        assert_eq!(acting(), None);
        db.write(|tx| {
            tx.execute_batch(
                "CREATE TABLE profiles (id TEXT PRIMARY KEY, is_home INTEGER NOT NULL DEFAULT 0);
                 INSERT INTO profiles(id, is_home) VALUES ('home', 1), ('other', 0);",
            )
        })
        .unwrap();
        assert_eq!(acting().as_deref(), Some("home"));
        for (chosen, want) in [("other", "other"), ("all", "home"), ("", "home")] {
            db.write(|tx| set_raw(tx, "activeProfile", &json!(chosen)))
                .unwrap();
            assert_eq!(acting().as_deref(), Some(want), "{chosen:?}");
        }
        // Saving one profile's field keeps its other fields and the other profiles' entries.
        db.write(|tx| {
            set_profile_defaults(
                tx,
                "home",
                &[("model", json!("opus")), ("effort", json!("high"))],
            )?;
            set_profile_defaults(tx, "other", &[("model", Value::Null)])?;
            set_profile_defaults(tx, "home", &[("responseVerbosity", json!("high"))])
        })
        .unwrap();
        assert_eq!(field(Some("home"), "model"), Some(json!("opus")));
        assert_eq!(field(Some("home"), "effort"), Some(json!("high")));
        assert_eq!(
            field(Some("home"), "responseVerbosity"),
            Some(json!("high"))
        );
        assert_eq!(
            field(Some("other"), "model"),
            Some(Value::Null),
            "a chosen default is kept"
        );
        assert_eq!(field(Some("other"), "effort"), None);
        assert_eq!(field(Some("nobody"), "model"), None);
        assert_eq!(field(None, "model"), None);
        // The shape is checked.
        for bad in [
            json!([]),
            json!({"p": "opus"}),
            json!({"p": {"colour": "red"}}),
            json!({"p": {"effort": ""}}),
            json!({"p": {"responseVerbosity": "loud"}}),
            json!({"p": {"model": 3}}),
            json!({"": {"model": "opus"}}),
        ] {
            let r = db.write(|tx| set(tx, PROFILE_DEFAULTS, &bad));
            assert!(matches!(r, Err(PrefError::Invalid { .. })), "{bad}");
        }
        let r = db.write(|tx| set_profile_defaults(tx, &"p".repeat(65), &[("model", json!("a"))]));
        assert!(matches!(r, Err(PrefError::Invalid { .. })));
    }

    #[test]
    fn appearance_themes_and_keybindings_are_generic_and_validated() {
        let (_d, db) = temp_db(&MigrationRegistry::new());
        assert!(db
            .write(|tx| set_generic(tx, "appearance", &json!("dark")))
            .is_ok());
        let r = db.write(|tx| set_generic(tx, "appearance", &json!("sepia")));
        assert!(matches!(r, Err(PrefError::Invalid { .. })));
        for ok in ["default", "team-chat", "encyclopedia", "slack"] {
            assert!(
                db.write(|tx| set_generic(tx, "interfaceTheme", &json!(ok)))
                    .is_ok(),
                "{ok}"
            );
        }
        // (null stays out of this list: like every key, a null interfaceTheme clears it.)
        for bad in [json!("dracula"), json!(7), json!("team-chat ")] {
            let r = db.write(|tx| set_generic(tx, "interfaceTheme", &bad));
            assert!(matches!(r, Err(PrefError::Invalid { .. })), "{bad}");
        }
        // An old id is stored under its new name; a row already stored under the old one reads as the new.
        db.write(|tx| set_generic(tx, "interfaceTheme", &json!("windows-xp")))
            .unwrap();
        let stored = db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(read(tx, "interfaceTheme")))
            .unwrap();
        assert_eq!(stored, Some(json!("retro-desktop")));
        db.write(|tx| {
            tx.execute(
                "UPDATE preferences SET value = '\"wikipedia\"' WHERE key = 'interfaceTheme'",
                [],
            )
        })
        .unwrap();
        let stored = db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(read(tx, "interfaceTheme")))
            .unwrap();
        assert_eq!(stored, Some(json!("encyclopedia")));
        let ok = json!({"settings.toggle": "Ctrl+,", "panel.toggle": null});
        assert!(db.write(|tx| set_generic(tx, "keybindings", &ok)).is_ok());
        for bad in [
            json!([]),
            json!({"a": 5}),
            json!({"a": ""}),
            json!({"": "Ctrl+K"}),
            json!({"a": "Ctrl+\u{200b}K"}),
            json!({"a": "Ctrl+K\u{202e}"}),
            json!({"panel\u{2066}.toggle": "Ctrl+K"}),
        ] {
            let r = db.write(|tx| set_generic(tx, "keybindings", &bad));
            assert!(matches!(r, Err(PrefError::Invalid { .. })), "{bad}");
        }
    }

    #[test]
    fn hidden_lists_are_generic_and_validated() {
        let (_d, db) = temp_db(&MigrationRegistry::new());
        for (key, ok, bad) in [
            (
                "hiddenSidebarItems",
                json!(["search", "archived"]),
                json!(["search", "nope"]),
            ),
            ("hiddenSidebarItems", json!([]), json!(["search", "search"])),
            (
                "hiddenSkills",
                json!(["review", "deploy-check"]),
                json!(["$deploy"]),
            ),
            ("hiddenSkills", json!([]), json!([""])),
            ("hiddenSkills", json!(["a"]), json!("a")),
        ] {
            assert!(db.write(|tx| set_generic(tx, key, &ok)).is_ok(), "{key}");
            let r = db.write(|tx| set_generic(tx, key, &bad));
            assert!(matches!(r, Err(PrefError::Invalid { .. })), "{key} {bad}");
        }
    }

    #[test]
    fn selection_is_generic_and_validated() {
        let (_d, db) = temp_db(&MigrationRegistry::new());
        let ok = json!({"chatId": "c1", "projectId": null});
        assert!(db.write(|tx| set_generic(tx, "selection", &ok)).is_ok());
        for bad in [
            json!("c1"),
            json!({"chatId": 5}),
            json!({"chatId": ""}),
            json!({"chatId": "x".repeat(201)}),
            json!({"other": "x"}),
        ] {
            let r = db.write(|tx| set_generic(tx, "selection", &bad));
            assert!(matches!(r, Err(PrefError::Invalid { .. })), "{bad}");
        }
    }

    #[test]
    fn send_behavior_refuses_unknown_keys_and_bad_values() {
        let (_d, db) = temp_db(&MigrationRegistry::new());
        let ok = json!({"mode": "queue", "waitLimitSeconds": null, "toolStop": false});
        assert!(db.write(|tx| set_generic(tx, "sendBehavior", &ok)).is_ok());
        for bad in [
            json!({"mode": "sideways"}),
            json!({"waitLimitSeconds": 4}),
            json!({"waitLimitSeconds": 3601}),
            json!({"longCommands": "loud"}),
            json!({"toolStop": "yes"}),
            json!({"colour": "red"}),
            json!([1]),
        ] {
            let r = db.write(|tx| set_generic(tx, "sendBehavior", &bad));
            assert!(matches!(r, Err(PrefError::Invalid { .. })), "{bad}");
        }
        assert!(db
            .write(|tx| set_generic(tx, "sendBehavior", &json!({"waitLimitSeconds": 5})))
            .is_ok());
    }

    #[test]
    #[should_panic(expected = "unclassified preference key")]
    fn writing_an_unclassified_key_panics_in_debug() {
        let (_d, db) = temp_db(&MigrationRegistry::new());
        let _ = db.write(|tx| set_raw(tx, "neverClassified", &json!(1)));
    }

    #[test]
    fn dynamic_keys_are_writable() {
        let (_d, db) = temp_db(&MigrationRegistry::new());
        db.write(|tx| set_raw(tx, "autocompleteBudget:chat-1", &json!([1, 2])))
            .unwrap();
        let v = db.snapshot(|tx| Ok::<_, rusqlite::Error>(read(tx, "autocompleteBudget:chat-1")));
        assert_eq!(v.unwrap(), Some(json!([1, 2])));
    }
}
