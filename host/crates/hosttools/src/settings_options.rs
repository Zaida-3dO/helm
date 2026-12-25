//! What each agent-visible setting accepts: its shape, its default, and a check that refuses a
//! wrong value with a sentence an agent can act on.
//!
//! `app_get_settings` reports [`describe`] under `options`, so an agent does not have to read the
//! app's source to learn that `sendShortcut` takes `enter` or `mod-enter`. `app_update_settings`
//! runs [`check`] before the write. `null` is never checked: it deletes the row, which restores the
//! default. The core's own validators (`helm_core::prefs::validate`) still run after this one.

use serde_json::{json, Map, Value};

/// A value's shape.
enum Kind {
    Bool,
    /// One of these strings.
    Choice(&'static [&'static str]),
    /// A whole number in `min..=max`, a multiple of `step` counted from `min`.
    Int {
        min: i64,
        max: i64,
        step: i64,
    },
    /// A whole number in `min..=max`, or null.
    IntOrNull {
        min: i64,
        max: i64,
    },
    /// A string of at most `max` bytes.
    Text {
        max: usize,
    },
    /// A skill name: a string of at most `max` bytes with no leading `$` (the `$` is how a skill
    /// is called in a message, not part of its name).
    SkillName {
        max: usize,
    },
    /// A string of at most `max` bytes or null.
    TextOrNull {
        max: usize,
    },
    /// A list of at most `max` items, each of kind `of`.
    List {
        of: &'static Kind,
        max: usize,
        distinct: bool,
    },
    /// An object that may hold any subset of these fields (and nothing else).
    Fields(&'static [(&'static str, &'static Kind)]),
    /// An object whose keys are among `keys` (or any key when empty) and whose values are `of`.
    Map {
        keys: &'static [&'static str],
        of: &'static Kind,
        max: usize,
    },
    /// An object with no checked fields (the owning feature validates it).
    AnyObject,
    /// Any one of these.
    Either(&'static [&'static Kind]),
}

const BOOL: Kind = Kind::Bool;
const STR_256: Kind = Kind::Text { max: 256 };
const ID_200: Kind = Kind::Text { max: 200 };
const SKILL_128: Kind = Kind::SkillName { max: 128 };
const KEEP_AWAKE_MODES: &[&str] = &["off", "busy", "always"];

/// Keys that no part of Helm reads yet: a value is stored and validated but changes nothing the
/// user can see. `describe` says so, so an agent does not report a change that did nothing.
const NOT_READ: &[&str] = &[
    "theme",
    "codeThemes",
    "fontFamilies",
    "animationControls",
    "themeEffects",
    "cursorTrail",
    "customCursors",
    "moveCompletedTasksToTop",
    "reviewWrap",
    "inspectorVisible",
    "inspectorWidth",
    "collapsedProjects",
    "expandedChats",
    "defaultHarness",
    "taskTriage",
    "tasks",
];

/// Object keys where an update that names some fields keeps the others, instead of replacing the
/// whole object.
const MERGED: &[&str] = &["fontSizes", "sounds", "desktopPet", "sendBehavior"];

/// What the tools say about an unread key.
const NOT_READ_NOTE: &str =
    "Nothing in Helm reads this setting yet, so changing it has no visible effect.";

/// What a setting is, its default (`null` when the default is Helm's built-in behaviour rather
/// than a stored value) and a sentence on what it does.
struct Entry {
    key: &'static str,
    kind: Kind,
    default: fn() -> Value,
    about: &'static str,
}

fn null() -> Value {
    Value::Null
}

const COLOUR_MODES: &[&str] = &["system", "light", "dark"];
const SIDEBAR_ITEMS: &[&str] = &[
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
const THEME_EFFECTS: &[&str] = helm_core::prefs::THEME_EFFECT_IDS;

const SIDEBAR_ITEM: Kind = Kind::Choice(SIDEBAR_ITEMS);
const FONT_SIZE_RESPONSE: Kind = Kind::Int {
    min: 11,
    max: 24,
    step: 1,
};
const FONT_SIZE_REVIEW: Kind = Kind::Int {
    min: 9,
    max: 20,
    step: 1,
};
const FONT_SIZE_INTERFACE: Kind = Kind::Int {
    min: 11,
    max: 20,
    step: 1,
};
const VOLUME: Kind = Kind::Int {
    min: 0,
    max: 100,
    step: 1,
};
const DELAY_MINUTES: Kind = Kind::Int {
    min: 0,
    max: 1440,
    step: 1,
};
const ACCENT_HUE: Kind = Kind::IntOrNull { min: 0, max: 359 };
const COLOUR_TINTS: Kind = Kind::Choice(&["none", "soft", "strong"]);
const COLOUR_CONTRASTS: Kind = Kind::Choice(&["standard", "more"]);
const SHOWN_OR_HIDDEN: Kind = Kind::Choice(&["shown", "hidden"]);
const CHORD: Kind = Kind::TextOrNull { max: 100 };
const LEVELS: Kind = Kind::Choice(&["zen", "standard", "brainrot"]);
const PET_KINDS: Kind = Kind::Choice(&["puffin", "crab", "lantern"]);
const PET_SIZES: Kind = Kind::Choice(&["s", "m", "l"]);
const ANY_OBJECT: Kind = Kind::AnyObject;
const ID_512: Kind = Kind::Text { max: 512 };
const NAME_OR_NULL: Kind = Kind::TextOrNull { max: 200 };
const ZERO: Kind = Kind::Int {
    min: 0,
    max: 0,
    step: 1,
};
const ROLLOVER_TOKENS: Kind = Kind::Int {
    min: 50_000,
    max: 2_000_000,
    step: 1,
};
const ROLLOVER_SIZE: Kind = Kind::Either(&[&ZERO, &ROLLOVER_TOKENS]);
const SEND_MODE: Kind = Kind::Choice(&["asap", "interrupt"]);
const WAIT_LIMIT: Kind = Kind::IntOrNull { min: 5, max: 3600 };
const LONG_COMMANDS: Kind = Kind::Choice(&["off", "warn", "redirect"]);

fn table() -> Vec<Entry> {
    vec![
        Entry {
            key: "theme",
            kind: Kind::Choice(COLOUR_MODES),
            default: || json!("system"),
            about: "Not read by Helm: the colour mode is the appearance setting. Change appearance instead.",
        },
        Entry {
            key: "appearance",
            kind: Kind::Choice(COLOUR_MODES),
            default: || json!("system"),
            about: "Colour mode. system follows the operating system's light or dark setting.",
        },
        Entry {
            key: "interfaceTheme",
            kind: Kind::Choice(&[
                "default",
                "retro-desktop",
                "team-chat",
                "browser",
                "terminal",
                "ide",
                "community",
                "forum",
                "encyclopedia",
            ]),
            default: || json!("default"),
            about: "The interface skin.",
        },
        Entry {
            key: "codeThemes",
            kind: Kind::AnyObject,
            default: null,
            about: "Code colour themes: {defaults: {light, dark}, languages: {...}}. Null uses the bundled themes.",
        },
        Entry {
            key: "fontSizes",
            kind: Kind::Fields(&[
                ("response", &FONT_SIZE_RESPONSE),
                ("review", &FONT_SIZE_REVIEW),
                ("interface", &FONT_SIZE_INTERFACE),
            ]),
            default: || json!({"response": 14, "review": 10, "interface": 13}),
            about: "Text sizes in pixels. Send only the sizes to change: the others keep their values.",
        },
        Entry {
            key: "fontFamilies",
            kind: Kind::Fields(&[("ui", &STR_256), ("code", &STR_256)]),
            default: || json!({"ui": "", "code": ""}),
            about: "Font names for the interface and for code; an empty string is the system font. Send the whole object: it replaces the stored one.",
        },
        Entry {
            key: "dopamine",
            kind: Kind::Either(&[&LEVELS, &ANY_OBJECT]),
            default: || json!("standard"),
            about: "How much motion and flair the interface shows: a level, or {version, mode, custom} for a custom set.",
        },
        Entry {
            key: "animationControls",
            kind: Kind::AnyObject,
            default: null,
            about: "Per-effect animation overrides. Null uses the level chosen by dopamine.",
        },
        Entry {
            key: "themeEffects",
            kind: Kind::Map {
                keys: THEME_EFFECTS,
                of: &BOOL,
                max: 16,
            },
            default: || json!({}),
            about: "Turns single theme effects on or off by id; an id left out follows the skin. Send the whole object.",
        },
        Entry {
            key: "cursorTrail",
            kind: Kind::Bool,
            default: || json!(true),
            about: "Allow the cursor trail effect.",
        },
        Entry {
            key: "customCursors",
            kind: Kind::Bool,
            default: || json!(true),
            about: "Allow custom cursors.",
        },
        Entry {
            key: "pauseAnimationsOnScroll",
            kind: Kind::Bool,
            default: || json!(false),
            about: "Pause animations while scrolling.",
        },
        Entry {
            key: "compactSidebar",
            kind: Kind::Bool,
            default: || json!(false),
            about: "A denser sidebar.",
        },
        Entry {
            key: "hiddenSidebarItems",
            kind: Kind::List {
                of: &SIDEBAR_ITEM,
                max: 9,
                distinct: true,
            },
            default: || json!([]),
            about: "Sidebar entries to hide, by id. An empty list shows them all. Helm's sidebar has newChat, search and attention; the other ids are accepted and ignored.",
        },
        Entry {
            key: "moveCompletedTasksToTop",
            kind: Kind::Bool,
            default: || json!(false),
            about: "Show completed tasks at the top of the task list.",
        },
        Entry {
            key: "reviewWrap",
            kind: Kind::Bool,
            default: || json!(true),
            about: "Wrap long lines in diffs and review views.",
        },
        Entry {
            key: "zoomLevel",
            kind: Kind::Int {
                min: 50,
                max: 200,
                step: 10,
            },
            default: || json!(100),
            about: "Interface zoom as a percentage, in steps of 10.",
        },
        Entry {
            key: "sounds",
            kind: Kind::Fields(&[
                ("enabled", &BOOL),
                ("volume", &VOLUME),
                ("themed", &BOOL),
                ("cues", &BOOL),
                ("focused", &BOOL),
            ]),
            default: || {
                json!({"enabled": true, "volume": 45, "themed": true, "cues": false, "focused": false})
            },
            about: "Interface sounds: enabled and volume (0 to 100) cover the chimes when a chat finishes or needs you; themed picks the two-note chimes over one plain beep; cues adds small sounds for sending and clicking (off by default); focused also plays the chimes while Helm is in front (off by default). The quiet motion level (dopamine zen) silences everything. Send only the fields to change: the others keep their values.",
        },
        Entry {
            key: "customColours",
            kind: Kind::Fields(&[
                ("accentHue", &ACCENT_HUE),
                ("tint", &COLOUR_TINTS),
                ("contrast", &COLOUR_CONTRASTS),
            ]),
            default: || json!({"accentHue": null, "tint": "none", "contrast": "standard"}),
            about: "Your own colours, on top of any skin, for the profile this chat belongs to: accentHue is the accent's hue in degrees (0 red, 25 orange, 145 green, 235 blue, 285 violet; null uses the skin's own), tint washes the background with that hue, contrast more raises text contrast. Send only the fields to change. Colours are always adjusted to stay readable.",
        },
        Entry {
            key: "keepAwake",
            kind: Kind::Choice(KEEP_AWAKE_MODES),
            default: || json!("busy"),
            about: "Keep the computer from sleeping: \"busy\" while a chat runs or a saved schedule \
                    is close to due (the default), \"always\" while Helm is open, or \"off\".",
        },
        Entry {
            key: "hiddenSkills",
            kind: Kind::List {
                of: &SKILL_128,
                max: 512,
                distinct: true,
            },
            default: || json!([]),
            about: "Skill names to hide from the skills list, without a leading $.",
        },
        Entry {
            key: "sidebarVisible",
            kind: Kind::Bool,
            default: || json!(true),
            about: "Whether the sidebar is shown.",
        },
        Entry {
            key: "inspectorVisible",
            kind: Kind::Bool,
            default: || json!(false),
            about: "Whether the side panel is shown.",
        },
        Entry {
            key: "sidebarWidth",
            kind: Kind::Int {
                min: 200,
                max: 4096,
                step: 1,
            },
            default: || json!(480),
            about: "Sidebar width in pixels.",
        },
        Entry {
            key: "inspectorWidth",
            kind: Kind::Int {
                min: 280,
                max: 4096,
                step: 1,
            },
            default: || json!(370),
            about: "Side panel width in pixels.",
        },
        Entry {
            key: "collapsedProjects",
            kind: Kind::List {
                of: &ID_200,
                max: 4096,
                distinct: false,
            },
            default: || json!([]),
            about: "Project ids collapsed in the sidebar. An empty list leaves them all expanded.",
        },
        Entry {
            key: "expandedChats",
            kind: Kind::List {
                of: &ID_200,
                max: 500,
                distinct: false,
            },
            default: || json!([]),
            about: "Chat ids whose sub-chats are expanded in the sidebar.",
        },
        Entry {
            key: "sendShortcut",
            kind: Kind::Choice(&["enter", "mod-enter"]),
            default: || json!("mod-enter"),
            about: "How the composer sends. enter sends on Enter (Shift+Enter is a new line); mod-enter sends on Ctrl+Enter (Enter is a new line). Takes effect at once.",
        },
        Entry {
            key: "defaultHarness",
            kind: Kind::Choice(&["claude", "codex"]),
            default: || json!("claude"),
            about: "The agent a new chat starts with. Only Claude Code runs chats today.",
        },
        Entry {
            key: "newChat",
            kind: Kind::AnyObject,
            default: null,
            about: "New-chat defaults: {harness, provider, model, effort}. Null uses each harness's own default.",
        },
        Entry {
            key: "autocomplete",
            kind: Kind::Fields(&[("enabled", &BOOL)]),
            default: || json!({"enabled": false}),
            about: "Composer autocomplete: {enabled: true or false}.",
        },
        Entry {
            key: "taskTriage",
            kind: Kind::Fields(&[
                ("enabled", &BOOL),
                ("delayMinutes", &DELAY_MINUTES),
                ("prompt", &Kind::TextOrNull { max: 8000 }),
            ]),
            default: || json!({"enabled": true, "delayMinutes": 15, "prompt": null}),
            about: "Task triage: {enabled, delayMinutes, prompt}. A null prompt is the built-in one. Send the whole object: it replaces the stored one.",
        },
        Entry {
            key: "chatElements",
            kind: Kind::Map {
                keys: &["tokens", "turnTime", "fileChanges", "timeline"],
                of: &SHOWN_OR_HIDDEN,
                max: 4,
            },
            default: || json!({}),
            about: "Which transcript elements show: ids tokens, turnTime, fileChanges, timeline, each shown or hidden. An id left out is shown. Send the whole object.",
        },
        Entry {
            key: "desktopPet",
            kind: Kind::Fields(&[
                ("enabled", &BOOL),
                ("kind", &PET_KINDS),
                ("size", &PET_SIZES),
                ("bubble", &BOOL),
            ]),
            default: null,
            about: "The desktop pet, a small companion on the desktop that reacts to the user's chats: enabled shows it (off by default), kind is puffin, crab or lantern, size is s, m or l, bubble turns its speech bubble on or off. Send only the fields to change: the others keep their values. Where the pet sits is not stored as a setting: it is wherever the user drags it. The pet rests under the quiet motion level and when motion is reduced.",
        },
        Entry {
            key: "projectsMode",
            kind: Kind::Bool,
            default: || json!(false),
            about: "Projects mode (repositories and the task board). Chats see its extra tools from their next launch.",
        },
        Entry {
            key: "tasks",
            kind: Kind::AnyObject,
            default: null,
            about: "The task-board connection. Change it only when the user explicitly asks.",
        },
        Entry {
            key: "keybindings",
            kind: Kind::Map {
                keys: &[],
                of: &CHORD,
                max: 500,
            },
            default: || json!({}),
            about: "Keyboard shortcuts as {commandId: chord}; a null chord clears that shortcut. A chord Windows or the web view keeps (Alt+F4, F12, anything with the Windows key...) and one chord given to two commands are refused.",
        },
        Entry {
            key: "sidebarView",
            kind: Kind::Choice(&["projects", "activity"]),
            default: || json!("projects"),
            about: "How the sidebar lists chats: by project, or by recent activity.",
        },
        Entry {
            key: "terminalHeight",
            kind: Kind::Int {
                min: 80,
                max: 4096,
                step: 1,
            },
            default: null,
            about: "Terminal dock height in pixels. Null uses Helm's own height.",
        },
        Entry {
            key: "stallMinutes",
            kind: Kind::Int {
                min: 1,
                max: 1440,
                step: 1,
            },
            default: || json!(5),
            about: "Minutes without output before a running chat shows as stalled.",
        },
        Entry {
            key: "localChatCap",
            kind: Kind::Int {
                min: 0,
                max: 12,
                step: 1,
            },
            default: || json!(3),
            about: "How many chats one local model server carries at once before new ones wait their turn. 0 switches the limit off.",
        },
        Entry {
            key: "claudeHoldPct",
            kind: Kind::Int {
                min: 0,
                max: 100,
                step: 1,
            },
            default: || json!(95),
            about: "Percent used at which new Claude turns wait for the plan window to reopen. 0 switches the hold off.",
        },
        Entry {
            key: "scrollOnSend",
            kind: Kind::Bool,
            default: || json!(true),
            about: "Scroll the chat to the newest message when the user sends one.",
        },
        Entry {
            key: "doubleShift",
            kind: Kind::Bool,
            default: || json!(true),
            about: "Tapping Shift twice opens Go to file.",
        },
        Entry {
            key: "archiveFinishedChats",
            kind: Kind::Bool,
            default: || json!(true),
            about: "Helm archives a chat that has sent its completed report and been quiet for ten minutes. Chats waiting on anything, pinned chats and the open chat are left alone.",
        },
        Entry {
            key: "sendBehavior",
            kind: Kind::Fields(&[
                ("mode", &SEND_MODE),
                ("showChoices", &BOOL),
                ("waitLimitSeconds", &WAIT_LIMIT),
                ("toolStop", &BOOL),
                ("longCommands", &LONG_COMMANDS),
            ]),
            default: || {
                json!({"mode": "asap", "showChoices": true, "waitLimitSeconds": 30, "toolStop": true, "longCommands": "redirect"})
            },
            about: "How the user's own messages reach a running agent: mode asap sends at the next safe point and interrupt stops the agent first; showChoices offers the choice when a message is sent mid-turn; waitLimitSeconds (5 to 3600, or null for no limit) is how long a message waits; toolStop shows a per-tool Stop; longCommands (off, warn or redirect) says what happens to a shell command that runs long. Send only the fields to change: the others keep their values.",
        },
        Entry {
            key: "responseVerbosity",
            kind: Kind::Choice(&["low", "medium", "high"]),
            default: || json!("low"),
            about: "How long the agent's replies are, for chats that have not set their own.",
        },
        Entry {
            key: "notifications",
            kind: Kind::Choice(&["off", "native"]),
            default: || json!("off"),
            about: "Where notices about the user's chats appear: off, or native (system toasts).",
        },
        Entry {
            key: "dictationMic",
            kind: Kind::Fields(&[("uid", &ID_512), ("name", &STR_256)]),
            default: null,
            about: "The microphone dictation listens on: {uid, name} of a capture device. Null uses the system default.",
        },
        Entry {
            key: "defaultBoard",
            kind: Kind::Text { max: 200 },
            default: null,
            about: "The board chats with no other home are shown on: an open board's id, or \"ask\" to ask each time. Null uses the board named Life Admin.",
        },
        Entry {
            key: "libraryOnArrival",
            kind: Kind::Choice(&["off", "notify", "chat"]),
            default: || json!("off"),
            about: "What happens when new items arrive in the household library: off, a notice in the window, or one note in the chat named by Library arrival chat.",
        },
        Entry {
            key: "libraryArrivalChat",
            kind: Kind::TextOrNull { max: 200 },
            default: null,
            about: "The chat the library's arrival note goes to (a chat's id). Null means the note has nowhere to go.",
        },
        Entry {
            key: "libraryPrefetch",
            kind: Kind::Bool,
            default: || json!(true),
            about: "Whether new library items of 25 MB or less are fetched to this computer at once, so the photo just sent from the phone is already here.",
        },
        Entry {
            key: "globalHotkey",
            kind: Kind::Text { max: 64 },
            default: || json!("Ctrl+Alt+H"),
            about: "The system-wide shortcut that opens Helm from any app, such as \"Ctrl+Alt+H\": at least one modifier (F1 to F24 may stand alone) and one key. An empty string turns it off.",
        },
        Entry {
            key: "terminalShell",
            kind: Kind::Choice(&["pwsh", "powershell", "gitbash"]),
            default: || json!("pwsh"),
            about: "The shell the terminal dock runs: pwsh (PowerShell 7), powershell (Windows PowerShell) or gitbash.",
        },
        Entry {
            key: "backgroundModel",
            kind: Kind::Fields(&[("claude", &NAME_OR_NULL), ("local", &NAME_OR_NULL)]),
            default: null,
            about: "The model background jobs ask (titles, autocomplete, the idle check): {claude, local}, each a model name or null for the small default. They read the words of every chat.",
        },
        Entry {
            key: "titlesLocalViaClaude",
            kind: Kind::Bool,
            default: || json!(true),
            about: "Whether the title of a chat on a local model server may be made by Claude's background model (Haiku unless one is named in Background model). Only the one message the title is made from (the first, or the first after a greeting) is sent. Off, such a chat is named only by the local background model, or keeps the start of that message.",
        },
        Entry {
            key: "ideContext",
            kind: Kind::Bool,
            default: || json!(false),
            about: "Whether agents may read the code editor's open file and selection.",
        },
        Entry {
            key: "showPermissionMenu",
            kind: Kind::Bool,
            default: || json!(false),
            about: "Whether the composer shows the permission-mode menu (Bypass permissions, Asks permission, Accept edits, Plan mode). Off by default: chats then start in the mode set for new chats and stay there.",
        },
        Entry {
            key: "modelEfforts",
            kind: Kind::AnyObject,
            default: || json!({}),
            about: "The last effort (low, medium, high, xhigh or max) each profile picked for each model, as {profileId: {model: effort}}. Choosing a model in a chat, or making it the default, starts at its entry; the picker keeps it up to date, so change it only when the user asks. Send the whole object.",
        },
        Entry {
            key: "newChatPermissionMode",
            kind: Kind::Choice(&["bypassPermissions", "default", "acceptEdits"]),
            default: null,
            about: "The permission mode chats the user starts from the new-chat page begin in. Null starts them in the launch mode.",
        },
        Entry {
            key: "nativeMcp",
            kind: Kind::Bool,
            default: || json!(true),
            about: "Whether chats load the user's own Claude Code MCP servers.",
        },
        Entry {
            key: "mcpEnabled",
            kind: Kind::Bool,
            default: || json!(true),
            about: "The MCP master switch. Off, no chat loads any MCP server.",
        },
        Entry {
            key: "updateSource",
            kind: Kind::TextOrNull { max: 260 },
            default: null,
            about: "The folder Helm looks in for a newer installer: an existing absolute folder (a drive path or a share), not a link. Null turns the folder off.",
        },
        Entry {
            key: "updateWithoutAsking",
            kind: Kind::Bool,
            default: || json!(false),
            about: "Whether chats may install a newer Helm from the update folder (app_update install) without the person's say-so in that chat. Off by default.",
        },
        Entry {
            key: "githubPrView",
            kind: Kind::Fields(&[("enabled", &BOOL)]),
            default: || json!({"enabled": false}),
            about: "Whether Helm reads and writes GitHub for the user, in the pull request view: {enabled: true or false}.",
        },
        Entry {
            key: "householdSharing",
            kind: Kind::Fields(&[("chats", &BOOL), ("transcripts", &BOOL), ("messages", &BOOL)]),
            default: || json!({"chats": false, "transcripts": false, "messages": false}),
            about: "What other people in the household may see of this install's chats: chats lists them, transcripts reads them (needs chats), messages sends to them (needs transcripts). A switch counts only while the one before it is on.",
        },
        Entry {
            key: "deviceRunFromOthers",
            kind: Kind::Bool,
            default: || json!(true),
            about: "Whether the user's other devices may run chats on this PC.",
        },
        Entry {
            key: "rolloverTokens",
            kind: ROLLOVER_SIZE,
            default: null,
            about: "The context size, in tokens, at which an idle chat is asked to roll over into a fresh one: 0 switches it off, otherwise 50000 to 2000000. Null uses Helm's own size. One chat's own size: app_chat (update, rolloverTokens).",
        },
        Entry {
            key: "rolloverTokensByModel",
            kind: Kind::Map {
                keys: &[],
                of: &ROLLOVER_SIZE,
                max: 128,
            },
            default: || json!({}),
            about: "The roll-over size of single models, as {modelId: tokens}; a model left out follows rolloverTokens. Send the whole object.",
        },
        Entry {
            key: "agentSettingsAll",
            kind: Kind::Bool,
            default: || json!(false),
            about: "Whether chats may use the tools that act on the user's repositories without asking (the same switch as Settings > General, Chats can change all settings).",
        },
    ]
}

fn quoted(items: &[&str]) -> String {
    let q: Vec<String> = items.iter().map(|s| format!("\"{s}\"")).collect();
    match q.len() {
        0 => String::new(),
        1 => q[0].clone(),
        n => format!("{} or {}", q[..n - 1].join(", "), q[n - 1]),
    }
}

impl Kind {
    /// The shape as JSON, for `app_get_settings`.
    fn describe(&self) -> Value {
        match self {
            Kind::Bool => json!({"type": "boolean"}),
            Kind::Choice(c) => json!({"type": "enum", "allowed": c}),
            Kind::Int { min, max, step } => {
                let mut o = json!({"type": "integer", "min": min, "max": max});
                if *step > 1 {
                    o["step"] = json!(step);
                }
                o
            }
            Kind::IntOrNull { min, max } => {
                json!({"type": "integer or null", "min": min, "max": max})
            }
            Kind::Text { max } => json!({"type": "string", "maxLength": max}),
            Kind::SkillName { max } => {
                json!({"type": "string", "maxLength": max, "note": "no leading $"})
            }
            Kind::TextOrNull { max } => json!({"type": "string or null", "maxLength": max}),
            Kind::List { of, max, distinct } => {
                let mut o = json!({"type": "list", "items": of.describe(), "maxItems": max});
                if *distinct {
                    o["distinct"] = json!(true);
                }
                o
            }
            Kind::Fields(f) => {
                let fields: Map<String, Value> = f
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.describe()))
                    .collect();
                json!({"type": "object", "fields": fields, "note": "any of these fields; no others"})
            }
            Kind::Map { keys, of, max } => {
                let mut o = json!({"type": "object", "values": of.describe(), "maxEntries": max});
                if !keys.is_empty() {
                    o["keys"] = json!(keys);
                }
                o
            }
            Kind::AnyObject => json!({"type": "object"}),
            Kind::Either(k) => json!({"oneOf": k.iter().map(|k| k.describe()).collect::<Vec<_>>()}),
        }
    }

    /// What the value must be, as a phrase after "must be".
    fn expect(&self) -> String {
        match self {
            Kind::Bool => "true or false".into(),
            Kind::Choice(c) => format!("one of {}", quoted(c)),
            Kind::Int { min, max, step } if *step > 1 => {
                format!("a whole number from {min} to {max} in steps of {step}")
            }
            Kind::Int { min, max, .. } => format!("a whole number from {min} to {max}"),
            Kind::IntOrNull { min, max } => {
                format!("a whole number from {min} to {max}, or null")
            }
            Kind::Text { max } => format!("text of at most {max} bytes"),
            Kind::SkillName { max } => {
                format!("a skill name of at most {max} bytes, without a leading $")
            }
            Kind::TextOrNull { max } => format!("text of at most {max} bytes, or null"),
            Kind::List { max, .. } => format!("a list of at most {max} items"),
            Kind::Fields(f) => {
                let names: Vec<&str> = f.iter().map(|(k, _)| *k).collect();
                format!("an object with only these fields: {}", names.join(", "))
            }
            Kind::Map { keys: [], .. } => "an object".into(),
            Kind::Map { keys, .. } => format!("an object keyed by {}", quoted(keys)),
            Kind::AnyObject => "an object".into(),
            Kind::Either(k) => k
                .iter()
                .map(|k| k.expect())
                .collect::<Vec<_>>()
                .join(" or "),
        }
    }

    /// `Err(problem)` names the offending path and what it must be.
    fn check(&self, path: &str, v: &Value) -> Result<(), String> {
        let bad =
            |k: &Kind| -> Result<(), String> { Err(format!("{path} must be {}.", k.expect())) };
        match self {
            Kind::Bool if v.is_boolean() => Ok(()),
            Kind::Bool => bad(self),
            Kind::Choice(c) => match v.as_str() {
                Some(s) if c.contains(&s) => Ok(()),
                _ => bad(self),
            },
            Kind::Int { min, max, step } => match v.as_i64() {
                Some(n) if (*min..=*max).contains(&n) && (n - min) % step == 0 => Ok(()),
                _ => bad(self),
            },
            Kind::IntOrNull { min, max } => match v {
                Value::Null => Ok(()),
                _ => match v.as_i64() {
                    Some(n) if (*min..=*max).contains(&n) => Ok(()),
                    _ => bad(self),
                },
            },
            Kind::Text { max } => match v.as_str() {
                Some(s) if s.len() <= *max && !s.chars().any(char::is_control) => Ok(()),
                _ => bad(self),
            },
            Kind::SkillName { max } => match v.as_str() {
                Some(s) if s.starts_with('$') => Err(format!(
                    "{path} must not start with $: write the name without it, {:?} rather than {s:?}.",
                    s.trim_start_matches('$')
                )),
                Some(s) if !s.is_empty() && s.len() <= *max && !s.chars().any(char::is_control) => {
                    Ok(())
                }
                _ => bad(self),
            },
            Kind::TextOrNull { max } => match v {
                Value::Null => Ok(()),
                Value::String(s) if !s.is_empty() && s.len() <= *max => Ok(()),
                _ => bad(self),
            },
            Kind::List { of, max, distinct } => {
                let Some(items) = v.as_array() else {
                    return bad(self);
                };
                if items.len() > *max {
                    return bad(self);
                }
                for (i, item) in items.iter().enumerate() {
                    of.check(&format!("{path}[{i}]"), item)?;
                    if *distinct && items[..i].contains(item) {
                        return Err(format!("{path} lists {item} more than once."));
                    }
                }
                Ok(())
            }
            Kind::Fields(fields) => {
                let Some(o) = v.as_object() else {
                    return bad(self);
                };
                for (k, val) in o {
                    match fields.iter().find(|(name, _)| *name == k.as_str()) {
                        Some((_, kind)) => kind.check(&format!("{path}.{k}"), val)?,
                        None => {
                            let names: Vec<&str> = fields.iter().map(|(n, _)| *n).collect();
                            return Err(format!(
                                "{path} has no field {k:?}; its fields are {}.",
                                names.join(", ")
                            ));
                        }
                    }
                }
                Ok(())
            }
            Kind::Map { keys, of, max } => {
                let Some(o) = v.as_object() else {
                    return bad(self);
                };
                if o.len() > *max {
                    return Err(format!("{path} has more than {max} entries."));
                }
                for (k, val) in o {
                    if !keys.is_empty() && !keys.contains(&k.as_str()) {
                        return Err(format!(
                            "{path} has no entry {k:?}; the ids are {}.",
                            quoted(keys)
                        ));
                    }
                    of.check(&format!("{path}.{k}"), val)?;
                }
                Ok(())
            }
            Kind::AnyObject if v.is_object() => Ok(()),
            Kind::AnyObject => bad(self),
            Kind::Either(kinds) => {
                if kinds.iter().any(|k| k.check(path, v).is_ok()) {
                    Ok(())
                } else {
                    bad(self)
                }
            }
        }
    }
}

fn entry(key: &str) -> Option<Entry> {
    table().into_iter().find(|e| e.key == key)
}

/// The keys the table covers, for the test that pins it against the agent-visible list.
pub fn keys() -> Vec<&'static str> {
    table().iter().map(|e| e.key).collect()
}

/// `{type..., default, about}` for one key, or `None` when the table has no entry for it.
pub fn describe(key: &str) -> Option<Value> {
    let e = entry(key)?;
    let mut o = e.kind.describe();
    o["default"] = (e.default)();
    if NOT_READ.contains(&key) {
        o["hasEffect"] = json!(false);
        o["about"] = json!(format!("{NOT_READ_NOTE} {}", e.about));
    } else {
        o["about"] = json!(e.about);
    }
    if MERGED.contains(&key) || key == COLOURS_KEY {
        o["merge"] = json!(true);
    }
    Some(o)
}

/// The key holding each profile's own colours.
pub const COLOURS_KEY: &str = "customColours";

/// The profile entry used when no profile is chosen, or all of them are shown.
pub const DEFAULT_PROFILE: &str = "default";

/// The stored `customColours` after an update to one profile's entry. The update's fields are
/// merged into that profile's stored entry, and every other profile keeps its own. `null` removes
/// the profile's entry, and an empty map comes back as `null` so the row is deleted.
pub fn merge_colours(stored: Option<&Value>, update: &Value, profile: &str) -> Value {
    let mut map = match stored {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    match update.as_object() {
        Some(new) => {
            let mut entry = match map.get(profile) {
                Some(Value::Object(e)) => e.clone(),
                _ => Map::new(),
            };
            for (k, v) in new {
                entry.insert(k.clone(), v.clone());
            }
            map.insert(profile.to_owned(), Value::Object(entry));
        }
        None => {
            map.remove(profile);
        }
    }
    if map.is_empty() {
        Value::Null
    } else {
        Value::Object(map)
    }
}

/// True when nothing in Helm reads `key` yet.
pub fn is_not_read(key: &str) -> bool {
    NOT_READ.contains(&key)
}

/// The value to store for an update. A key in [`MERGED`] keeps the fields the update leaves out:
/// they come from the stored value, or from the default while none is stored. Any other key, and
/// `null`, are stored as sent. The update has already passed [`check`].
pub fn to_store(key: &str, stored: Option<&Value>, update: &Value) -> Value {
    // Where the pet sits is the user's: a chat restoring the pet's defaults leaves it there.
    if key == "desktopPet" && update.is_null() {
        if let Some(position) = stored.and_then(|s| s.get("position")) {
            return json!({ "position": position });
        }
    }
    let (true, Some(new)) = (MERGED.contains(&key), update.as_object()) else {
        return update.clone();
    };
    let mut base = match stored {
        Some(Value::Object(o)) => o.clone(),
        _ => entry(key)
            .and_then(|e| (e.default)().as_object().cloned())
            .unwrap_or_default(),
    };
    for (k, v) in new {
        base.insert(k.clone(), v.clone());
    }
    Value::Object(base)
}

/// Refuse a value of the wrong shape, naming what the key takes and its default. `null` always
/// passes: it restores the default. A key with no entry is left to the core's validator.
pub fn check(key: &str, v: &Value) -> Result<(), String> {
    if v.is_null() {
        return Ok(());
    }
    let Some(e) = entry(key) else { return Ok(()) };
    e.kind.check(key, v).map_err(|why| {
        let d = (e.default)();
        let default = if d.is_null() {
            "its default is Helm's own behaviour".to_owned()
        } else {
            format!("its default is {d}")
        };
        format!("{why} ({default}; send null to restore it.)")
    })?;
    // A shortcut a chat sets gets the checks the Settings page applies to the user's own.
    if key == "keybindings" {
        crate::keybindings::check(v)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_allow::{approval_pref_keys, direct_pref_keys};

    #[test]
    fn every_agent_key_has_an_entry_and_nothing_else_does() {
        let mut have = keys();
        have.sort_unstable();
        // The keys a chat changes itself and the ones it may stage: both are checked here.
        let mut want = direct_pref_keys();
        want.extend(approval_pref_keys());
        want.sort_unstable();
        assert_eq!(have, want);
    }

    #[test]
    fn every_default_passes_its_own_check() {
        for k in keys() {
            let d = (entry(k).unwrap().default)();
            assert_eq!(check(k, &d), Ok(()), "{k}");
        }
    }

    #[test]
    fn send_shortcut_reports_its_values_and_refuses_others() {
        let d = describe("sendShortcut").unwrap();
        assert_eq!(d["allowed"], json!(["enter", "mod-enter"]));
        assert_eq!(d["default"], "mod-enter");
        assert_eq!(check("sendShortcut", &json!("enter")), Ok(()));
        let e = check("sendShortcut", &json!("ctrl-enter")).unwrap_err();
        assert!(e.contains("\"enter\" or \"mod-enter\""), "{e}");
        assert!(e.contains("default is \"mod-enter\""), "{e}");
        assert!(check("sendShortcut", &json!(true)).is_err());
    }

    #[test]
    fn null_restores_the_default_for_every_key() {
        for k in keys() {
            assert_eq!(check(k, &Value::Null), Ok(()), "{k}");
        }
    }

    #[test]
    fn numbers_lists_and_objects_are_checked() {
        assert!(check("zoomLevel", &json!(110)).is_ok());
        assert!(check("zoomLevel", &json!(115)).is_err());
        assert!(check("zoomLevel", &json!(300)).is_err());
        assert!(check("zoomLevel", &json!("100")).is_err());
        assert!(check("sidebarWidth", &json!(10))
            .unwrap_err()
            .contains("200 to 4096"));
        assert!(check("hiddenSidebarItems", &json!(["search", "saved"])).is_ok());
        let e = check("hiddenSidebarItems", &json!(["search", "nope"])).unwrap_err();
        assert!(e.contains("hiddenSidebarItems[1]"), "{e}");
        assert!(check("hiddenSidebarItems", &json!(["search", "search"])).is_err());
        assert!(check("sounds", &json!({"volume": 30})).is_ok());
        let e = check("sounds", &json!({"volume": 300})).unwrap_err();
        assert!(e.contains("sounds.volume"), "{e}");
        let e = check("sounds", &json!({"loud": true})).unwrap_err();
        assert!(e.contains("no field"), "{e}");
        assert!(check("chatElements", &json!({"tokens": "hidden"})).is_ok());
        assert!(check("chatElements", &json!({"tokens": "off"})).is_err());
        assert!(check("taskTriage", &json!({"prompt": null, "delayMinutes": 0})).is_ok());
        assert!(check("dopamine", &json!("zen")).is_ok());
        assert!(check("dopamine", &json!({"version": 1})).is_ok());
        assert!(check("dopamine", &json!("calm")).is_err());
        assert!(check("sounds", &json!({"cues": true, "focused": false})).is_ok());
        assert!(check("sounds", &json!({"cues": "on"})).is_err());
        // The pet: its look and switches, never where it sits.
        let look = json!({"enabled": true, "kind": "crab", "size": "l"});
        assert!(check("desktopPet", &look).is_ok());
        assert!(check("desktopPet", &json!({"kind": "gull"})).is_err());
        assert!(check("desktopPet", &json!({"position": {"x": 1, "y": 2}}))
            .unwrap_err()
            .contains("no field"));
        // Own colours: a hue from 0 to 359 or null, and the tint and contrast words.
        assert!(check("customColours", &json!({"accentHue": 4})).is_ok());
        assert!(check(
            "customColours",
            &json!({"accentHue": null, "tint": "strong"})
        )
        .is_ok());
        assert!(check("customColours", &json!({"contrast": "more"})).is_ok());
        let e = check("customColours", &json!({"accentHue": 360})).unwrap_err();
        assert!(
            e.contains("customColours.accentHue must be a whole number from 0 to 359, or null"),
            "{e}"
        );
        assert!(check("customColours", &json!({"accentHue": 12.5})).is_err());
        assert!(check("customColours", &json!({"tint": "heavy"})).is_err());
        assert!(check("customColours", &json!({"contrast": "high"})).is_err());
        assert!(check("customColours", &json!({"colour": "red"}))
            .unwrap_err()
            .contains("no field"));
    }

    #[test]
    fn own_colours_merge_into_one_profiles_entry() {
        let stored = json!({"default": {"accentHue": 4}, "p-1": {"tint": "soft"}});
        let merged = merge_colours(Some(&stored), &json!({"contrast": "more"}), "p-1");
        assert_eq!(
            merged,
            json!({"default": {"accentHue": 4}, "p-1": {"tint": "soft", "contrast": "more"}})
        );
        assert_eq!(
            merge_colours(None, &json!({"accentHue": 18}), "default"),
            json!({"default": {"accentHue": 18}})
        );
        // Null clears one profile's entry; the last one leaving deletes the row.
        assert_eq!(
            merge_colours(Some(&stored), &Value::Null, "p-1"),
            json!({"default": {"accentHue": 4}})
        );
        assert_eq!(
            merge_colours(Some(&json!({"default": {}})), &Value::Null, "default"),
            Value::Null
        );
        assert_eq!(describe("customColours").unwrap()["merge"], true);
    }

    #[test]
    fn a_shortcut_a_chat_sets_gets_the_reserved_and_doubled_chord_checks() {
        assert!(check("keybindings", &json!({"panel.toggle": "Ctrl+B", "x": null})).is_ok());
        let e = check("keybindings", &json!({"a": "Alt+F4"})).unwrap_err();
        assert!(e.contains("belongs to Windows"), "{e}");
        let e = check("keybindings", &json!({"a": "Ctrl+K", "b": "mod+k"})).unwrap_err();
        assert!(e.contains("given to both"), "{e}");
    }

    #[test]
    fn a_skill_name_with_a_leading_dollar_is_refused() {
        assert!(check("hiddenSkills", &json!(["review", "deploy-check"])).is_ok());
        let e = check("hiddenSkills", &json!(["review", "$deploy"])).unwrap_err();
        assert!(e.contains("hiddenSkills[1] must not start with $"), "{e}");
        assert!(e.contains("\"deploy\" rather than \"$deploy\""), "{e}");
        assert!(check("hiddenSkills", &json!([""])).is_err());
        assert!(check("hiddenSkills", &json!(["a", "a"])).is_err());
    }

    #[test]
    fn font_sizes_and_sounds_merge_and_other_objects_replace() {
        let stored = json!({"response": 16, "review": 10, "interface": 13});
        let merged = to_store("fontSizes", Some(&stored), &json!({"interface": 15}));
        assert_eq!(
            merged,
            json!({"response": 16, "review": 10, "interface": 15})
        );
        // Nothing stored: the default fills the fields the update leaves out.
        let merged = to_store("sounds", None, &json!({"volume": 30}));
        assert_eq!(
            merged,
            json!({"enabled": true, "volume": 30, "themed": true, "cues": false, "focused": false})
        );
        // Null still restores the default, and a non-merged key is replaced whole.
        assert_eq!(to_store("sounds", Some(&stored), &Value::Null), Value::Null);
        let tt = json!({"enabled": false, "delayMinutes": 5, "prompt": null});
        let old = json!({"enabled": true, "delayMinutes": 15, "prompt": "x"});
        assert_eq!(to_store("taskTriage", Some(&old), &tt), tt);
        // The pet keeps the position the user dragged it to when a chat changes anything else.
        let pet = json!({"enabled": false, "kind": "puffin", "position": {"x": 40, "y": 60}});
        assert_eq!(
            to_store("desktopPet", Some(&pet), &json!({"enabled": true})),
            json!({"enabled": true, "kind": "puffin", "position": {"x": 40, "y": 60}})
        );
        // Restoring its defaults keeps that position too.
        assert_eq!(
            to_store("desktopPet", Some(&pet), &Value::Null),
            json!({"position": {"x": 40, "y": 60}})
        );
        assert_eq!(
            to_store("desktopPet", Some(&json!({"enabled": true})), &Value::Null),
            Value::Null
        );
        assert_eq!(describe("sounds").unwrap()["merge"], true);
        assert!(describe("taskTriage").unwrap().get("merge").is_none());
    }

    #[test]
    fn keys_nothing_reads_say_so_and_the_others_do_not() {
        for k in NOT_READ {
            assert!(keys().contains(k), "{k} is not an agent key");
            let d = describe(k).unwrap();
            assert_eq!(d["hasEffect"], false, "{k}");
            assert!(
                d["about"].as_str().unwrap().starts_with(NOT_READ_NOTE),
                "{k}"
            );
            assert!(is_not_read(k));
        }
        for k in [
            "appearance",
            "interfaceTheme",
            "sounds",
            "sendShortcut",
            "zoomLevel",
            "keepAwake",
            "chatElements",
            "dopamine",
            "pauseAnimationsOnScroll",
            "customColours",
            "desktopPet",
        ] {
            assert!(describe(k).unwrap().get("hasEffect").is_none(), "{k}");
            assert!(!is_not_read(k));
        }
    }

    #[test]
    fn describe_carries_a_default_and_an_about_for_every_key() {
        for k in keys() {
            let d = describe(k).unwrap();
            assert!(d.get("default").is_some(), "{k}");
            assert!(!d["about"].as_str().unwrap().is_empty(), "{k}");
            assert!(d.get("type").is_some() || d.get("oneOf").is_some(), "{k}");
        }
    }
}
