//! The local-model settings record, in this crate's own `local_model_settings` table.
//!
//! It holds the list of servers (name, kind, address, whether it is switched on) and the few
//! numbers and switches around them. Read **leniently**, each field on its own, so a bad value
//! falls back to its default; written **strictly**, so a bad save is refused whole with a message
//! that names the field. Keys are not here: they live in the credential store.
//!
//! **Addresses are loopback only.** A server's address must be `http://` and name this machine
//! (`127.0.0.1`, `localhost` or `[::1]`), because a key is sent to it and a worker is pointed at
//! it. [`check_base_url`] is the one check, used on save, on read and again before any request.

use helm_chats::types::{ChatSource, LocalServerKind};
use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use ts_rs::TS;

pub const STRATA_URL: &str = "http://127.0.0.1:18731";
pub const OLLAMA_URL: &str = "http://127.0.0.1:11434";
/// llama-server's own default address.
pub const LLAMACPP_URL: &str = "http://127.0.0.1:8080";

pub const MAX_SERVERS: usize = 8;
pub const MIN_CONTEXT: u32 = 8192;
pub const MAX_CONTEXT: u32 = 262_144;
pub const DEFAULT_CONTEXT: u32 = 65_536;
pub const MIN_KEEP_ALIVE: u32 = 1;
pub const MAX_KEEP_ALIVE: u32 = 240;
pub const DEFAULT_KEEP_ALIVE: u32 = 15;
pub const MIN_STRATA_GB: u32 = 1;
pub const MAX_STRATA_GB: u32 = 256;
pub const DEFAULT_STRATA_GB: u32 = 12;
/// Graphics memory (GB) kept free for speech-to-text when a model loads. 0 keeps none.
pub const MIN_SPEECH_RESERVE_GB: u32 = 0;
pub const MAX_SPEECH_RESERVE_GB: u32 = 24;
pub const DEFAULT_SPEECH_RESERVE_GB: u32 = 2;

/// The most chats that may work on one server at once, as its own cap setting (0 switches the
/// cap off; leaving it unset follows the `localChatCap` preference).
pub const MAX_CHAT_CAP: u32 = 12;

/// Games that unload local models while they run: at most this many, each 1 to 100 characters.
pub const MAX_GAMES: usize = 20;
pub const MAX_GAME_NAME: usize = 100;
/// Minutes after a listed game closes before local models come back.
pub const MIN_GAME_LIFT: u32 = 1;
pub const MAX_GAME_LIFT: u32 = 60;
pub const DEFAULT_GAME_LIFT: u32 = 5;
/// Names the user gave local models: at most this many, each 1 to 40 characters.
pub const MAX_ALIASES: usize = 64;

/// How many names the hide list holds.
pub const MAX_HIDDEN: usize = 64;
/// How many models each source's list holds.
pub const MAX_SOURCE_MODELS: usize = 4;
/// How many models may have a script, and how long one script may be (characters).
pub const MAX_SCRIPTS: usize = 32;
pub const MAX_SCRIPT: usize = 4_000;

pub const MAX_ALIAS: usize = 40;
/// The longest "best for" line a model may carry (characters): one short line in the picker.
pub const MAX_BEST_FOR: usize = 80;
/// The longest a model id may be, as a key of the names.
const MAX_MODEL_ID: usize = 300;
/// How large a chat a model still works well with, as the user states it (tokens). A save cannot
/// measure each model's own window here, so this is the outer bound — the same top the global
/// roll-over size allows.
pub const MIN_COMFORT: u64 = 1_000;
pub const MAX_COMFORT: u64 = 2_000_000;
/// The largest context a model can hold, as the user states it (tokens), when its server does not
/// say or says too little (a model stretched past its native length).
pub const MIN_CEILING: u64 = 4_096;
pub const MAX_CEILING: u64 = 2_000_000;
/// Models that may carry a comfort size, a suggested step-up or a largest context at all: each
/// of those maps holds at most this many keys.
pub const MAX_FIT: usize = 64;
/// The longest a restart task name and a pause file path may be.
pub const MAX_TASK: usize = 200;
pub const MAX_PAUSE_FILE: usize = 500;

/// The longest a Strata folder path or a preset name may be.
pub const MAX_FOLDER: usize = 500;
pub const MAX_PRESET: usize = 60;
/// The preset Strata is started with when the settings name none.
pub const DEFAULT_PRESET: &str = "Solo";
/// The graphics memory (GB) a llama.cpp server may be said to need.
pub const MIN_NEED_GB: u32 = 1;
pub const MAX_NEED_GB: u32 = 256;

/// Which tools a local chat is offered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ToolsSetup {
    /// Claude Code's own MCP servers are off; Helm's own tools stay. A small model copes better
    /// with a short tool list.
    #[default]
    Lean,
    /// As a Claude chat.
    Full,
}

/// The Claude model local usage is priced against ("what this would have cost on Claude").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum CompareModel {
    Opus,
    #[default]
    Sonnet,
    Haiku,
}

impl CompareModel {
    pub fn key(self) -> &'static str {
        match self {
            Self::Opus => "opus",
            Self::Sonnet => "sonnet",
            Self::Haiku => "haiku",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "opus" => Some(Self::Opus),
            "sonnet" => Some(Self::Sonnet),
            "haiku" => Some(Self::Haiku),
            _ => None,
        }
    }
}

/// One entry of a source's model list: a model to open a chat on, and the effort it runs at when
/// the list gives one. The model is a Claude model id or a local model id
/// (`local/<server>/<model>`); the effort, when set, is one of the five standard levels.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SourceEntry {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// The five per-source model lists: the models each place a chat starts from opens on, in order of
/// preference. A new chat of a source opens on the first entry already loaded on the graphics
/// card, else the first installed or startable, else the new-chat default. Empty lists keep the
/// new-chat default, as before the lists existed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SourceModels {
    /// Chats started in the app itself.
    #[serde(default)]
    pub app: Vec<SourceEntry>,
    /// Chats started from Telegram.
    #[serde(default)]
    pub telegram: Vec<SourceEntry>,
    /// Chats started from a room's speakers.
    #[serde(default)]
    pub speakers: Vec<SourceEntry>,
    /// Chats started from the phone's voice line.
    #[serde(default)]
    pub voice: Vec<SourceEntry>,
    /// Chats a schedule starts.
    #[serde(default)]
    pub schedules: Vec<SourceEntry>,
}

impl SourceModels {
    /// The list of one source, in order.
    pub fn get(&self, source: ChatSource) -> &Vec<SourceEntry> {
        match source {
            ChatSource::App => &self.app,
            ChatSource::Telegram => &self.telegram,
            ChatSource::Speakers => &self.speakers,
            ChatSource::Voice => &self.voice,
            ChatSource::Schedules => &self.schedules,
        }
    }

    /// Append an entry to one source's list (building a cleaned list).
    fn push(&mut self, source: ChatSource, entry: SourceEntry) {
        match source {
            ChatSource::App => self.app.push(entry),
            ChatSource::Telegram => self.telegram.push(entry),
            ChatSource::Speakers => self.speakers.push(entry),
            ChatSource::Voice => self.voice.push(entry),
            ChatSource::Schedules => self.schedules.push(entry),
        }
    }

    /// Whether no source lists any model.
    pub fn is_empty(&self) -> bool {
        self.app.is_empty()
            && self.telegram.is_empty()
            && self.speakers.is_empty()
            && self.voice.is_empty()
            && self.schedules.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub id: String,
    pub name: String,
    pub kind: LocalServerKind,
    pub base_url: String,
    pub enabled: bool,
    /// The model to offer when a Strata server does not list its models, or a llama.cpp server is
    /// not running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Strata and llama.cpp: Helm may start the server itself when a chat needs it and it is not
    /// running (a llama.cpp server also needs its program and model file named).
    #[serde(default = "yes")]
    pub auto_start: bool,
    /// Strata only: the install folder to start from. None is the standard one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Strata only: the preset to launch with. None is [`DEFAULT_PRESET`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// How many of our chats may work on this server at once before their turns queue at their
    /// start. None follows the global default (`localChatCap`); 0 switches the cap off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_cap: Option<u32>,
    /// llama.cpp only: the full path of the server program Helm starts. None: Helm only talks to
    /// whatever answers at the address and never starts or stops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// llama.cpp only: the full path of the `.gguf` model file it serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_file: Option<String>,
    /// llama.cpp only: the full path of a smaller `.gguf` draft model, for faster answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_file: Option<String>,
    /// llama.cpp only: the launch options, one line (see [`crate::llama`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    /// llama.cpp only: the graphics memory (GB) it takes. None: the model files' size and half
    /// again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub need_gb: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalSettings {
    pub servers: Vec<Server>,
    /// Ollama's context window for Helm's variant of a model, in tokens.
    pub ollama_context: u32,
    /// How long Ollama keeps a model loaded after a turn, in minutes.
    pub keep_alive_minutes: u32,
    /// Memory (GB) a Strata model needs, for the check before it loads.
    pub strata_need_gb: u32,
    /// Memory (GB) a model load leaves free for speech-to-text, so dictation and the voice line's
    /// transcription still fit beside a local model.
    pub speech_reserve_gb: u32,
    pub tools: ToolsSetup,
    pub compare_with: CompareModel,
    /// Process names (`game.exe`) that unload local models while they run. Empty: nothing is
    /// watched.
    pub games: Vec<String>,
    /// The names the user gave models, by model id (`local/<server>/<model>`). A model with none
    /// goes by its default name (`names::default_alias`).
    pub aliases: BTreeMap<String, String>,
    /// How large a chat each model still works well with, in tokens, by model id. Unset means 70%
    /// of the model's window — today's rule for calling a local chat large. A value above the
    /// model's real window only delays the banner; it never breaks anything.
    #[serde(default)]
    pub comfort: BTreeMap<String, u64>,
    /// The other local model to suggest when a chat outgrows this one, by model id — set by hand,
    /// never guessed from window sizes or display names. Unset means no suggestion: the banner
    /// keeps Roll over only.
    #[serde(default)]
    pub step_up: BTreeMap<String, String>,
    /// The largest context each model can hold, in tokens, by model id, set by hand. A move of a
    /// chat to the model is refused only past this. Unset means the larger of the model's
    /// training maximum and the window its server runs with, as the server last said.
    #[serde(default)]
    pub ceilings: BTreeMap<String, u64>,
    /// The one line under each model in the picker saying what it is best for, by model id. A
    /// model with none goes by its family's line (`names::default_best_for`), else a plain one.
    #[serde(default)]
    pub best_for: BTreeMap<String, String>,
    /// Names kept out of every model picker: a model's name as its server gives it, its name in
    /// the app, or its full id. The models stay listed on the Local models page, marked hidden.
    #[serde(default)]
    pub hidden: Vec<String>,
    /// The models each place a chat starts from opens on, in order of preference, by source: the
    /// first entry already loaded on the graphics card, else the first installed or startable, else
    /// the new-chat default. Empty lists use the new-chat model like any other chat.
    #[serde(default)]
    pub source_models: SourceModels,
    /// A script to run before Helm checks memory for a model that has to be loaded, and one when
    /// the last chat working on it finishes a turn, by model id. Empty means none. Running a program is why a chat only stages a change.
    #[serde(default)]
    pub scripts: BTreeMap<String, ModelScripts>,
    /// Minutes after the last listed game closes before local models come back.
    pub game_lift_minutes: u32,
    /// A Windows scheduled task that restarts a model server: ended while local models are
    /// unloaded, started again after. A chat only stages it, for the user to approve.
    pub restart_task: Option<String>,
    /// A file written while local models are unloaded, for the user's own restart script to
    /// check. A chat only stages it, for the user to approve.
    pub pause_file: Option<String>,
}

/// The two scripts of one model. Either may be empty: nothing runs for an empty one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelScripts {
    /// Run before Helm's own memory check, when a chat's turn needs the model loaded.
    #[serde(default)]
    pub before: String,
    /// Run when the last chat working on the model has finished a turn.
    #[serde(default)]
    pub after: String,
}

impl ModelScripts {
    pub fn is_empty(&self) -> bool {
        self.before.trim().is_empty() && self.after.trim().is_empty()
    }
}

pub fn kind_name(k: LocalServerKind) -> &'static str {
    match k {
        LocalServerKind::Strata => "strata",
        LocalServerKind::Ollama => "ollama",
        LocalServerKind::Llamacpp => "llamacpp",
    }
}

pub fn default_url(k: LocalServerKind) -> &'static str {
    match k {
        LocalServerKind::Strata => STRATA_URL,
        LocalServerKind::Ollama => OLLAMA_URL,
        LocalServerKind::Llamacpp => LLAMACPP_URL,
    }
}

pub fn default_servers() -> Vec<Server> {
    [LocalServerKind::Strata, LocalServerKind::Ollama]
        .into_iter()
        .map(|kind| Server {
            id: kind_name(kind).to_owned(),
            name: match kind {
                LocalServerKind::Strata => "Strata",
                LocalServerKind::Ollama => "Ollama",
                LocalServerKind::Llamacpp => "llama.cpp",
            }
            .to_owned(),
            kind,
            base_url: default_url(kind).to_owned(),
            enabled: true,
            model: None,
            auto_start: true,
            folder: None,
            preset: None,
            chat_cap: None,
            program: None,
            model_file: None,
            draft_file: None,
            args: None,
            need_gb: None,
        })
        .collect()
}

impl Default for LocalSettings {
    fn default() -> Self {
        Self {
            servers: default_servers(),
            ollama_context: DEFAULT_CONTEXT,
            keep_alive_minutes: DEFAULT_KEEP_ALIVE,
            strata_need_gb: DEFAULT_STRATA_GB,
            speech_reserve_gb: DEFAULT_SPEECH_RESERVE_GB,
            tools: ToolsSetup::Lean,
            compare_with: CompareModel::Sonnet,
            games: Vec::new(),
            aliases: BTreeMap::new(),
            game_lift_minutes: DEFAULT_GAME_LIFT,
            restart_task: None,
            pause_file: None,
            comfort: BTreeMap::new(),
            step_up: BTreeMap::new(),
            ceilings: BTreeMap::new(),
            best_for: BTreeMap::new(),
            hidden: Vec::new(),
            source_models: SourceModels::default(),
            scripts: BTreeMap::new(),
        }
    }
}

// ---- the address rule -----------------------------------------------------------------------

/// The address in its plain form (`http://127.0.0.1:18731`, no path), or why it is refused.
pub fn check_base_url(raw: &str) -> Result<String, String> {
    let refuse = |why: &str| {
        Err(format!("{why} A local server's address must be http:// followed by 127.0.0.1, localhost or [::1], and a port."))
    };
    let raw = raw.trim();
    let Some(rest) = raw
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("http://"))
        .map(|_| &raw[7..])
    else {
        return refuse("That address does not start with http://.");
    };
    if rest.contains(['@', '?', '#', '\\', ' ']) {
        return refuse("That address has parts a local server's does not.");
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if !(path.is_empty() || path == "/") {
        return refuse("That address has a path.");
    }
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let Some((h, after)) = inner.split_once(']') else {
            return refuse("That address is not valid.");
        };
        (format!("[{h}]"), after.strip_prefix(':'))
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p)),
            None => (authority.to_owned(), None),
        }
    };
    let host = host.to_ascii_lowercase();
    if !matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]") {
        return refuse("That address is not on this machine.");
    }
    let port = match port {
        None => 80,
        Some(p) => match p.parse::<u16>() {
            Ok(n) if n > 0 => n,
            _ => return refuse("That port is not valid."),
        },
    };
    Ok(format!("http://{host}:{port}"))
}

// ---- reading and writing --------------------------------------------------------------------

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS local_model_settings (
             id     INTEGER PRIMARY KEY CHECK (id = 1),
             value  TEXT NOT NULL
         );",
    )
}

pub fn load(tx: &Transaction<'_>) -> rusqlite::Result<LocalSettings> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT value FROM local_model_settings WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .map(|v| read_lenient(&v))
        .unwrap_or_default())
}

pub fn store(tx: &Transaction<'_>, s: &LocalSettings) -> rusqlite::Result<()> {
    let v = serde_json::to_string(s).expect("settings serialise");
    tx.execute(
        "INSERT INTO local_model_settings (id, value) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET value = excluded.value",
        [v],
    )?;
    Ok(())
}

/// Once, on the first start of a Helm that knows llama.cpp servers: a server with the id
/// `glimmer` saved as a Strata one becomes a llama.cpp server. Before llama.cpp servers existed,
/// a llama.cpp server running a Glimmer model could only be saved as a Strata one, and a save
/// cannot change a server's kind. Its id, name, address, switch, start-when-needed flag, model
/// name and chat cap stay (and its key, which is stored by id); the Strata folder and preset go.
/// The launch fields stay empty, so Helm only talks to it until they are filled in. Every other
/// server, and every other value in the record, is left exactly as stored.
pub fn move_glimmer_to_llamacpp(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT value FROM local_model_settings WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(mut v) = raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
        return Ok(());
    };
    let Some(list) = v.get_mut("servers").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    let mut moved = false;
    for e in list.iter_mut().filter_map(Value::as_object_mut) {
        if e.get("id").and_then(Value::as_str) == Some("glimmer")
            && e.get("kind").and_then(Value::as_str) == Some("strata")
        {
            e.insert("kind".into(), json!("llamacpp"));
            e.remove("folder");
            e.remove("preset");
            moved = true;
        }
    }
    if moved {
        tx.execute(
            "UPDATE local_model_settings SET value = ?1 WHERE id = 1",
            [v.to_string()],
        )?;
    }
    Ok(())
}

/// Server ids no server may take. `image` is what a picture chat stores where a local chat keeps
/// its server's id, so a server with that id would be mistaken for the picture models; the same
/// goes for what a chat on a pay-as-you-go model stores.
pub const RESERVED_IDS: &[&str] = &[
    helm_chats::local::PICTURE_PROVIDER,
    helm_chats::local::PAID_PROVIDER,
];

fn id_ok(id: &str) -> bool {
    !RESERVED_IDS.contains(&id)
        && !id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
}

fn kind_of(v: &Value) -> Option<LocalServerKind> {
    match v.as_str()? {
        "strata" => Some(LocalServerKind::Strata),
        "ollama" => Some(LocalServerKind::Ollama),
        "llamacpp" => Some(LocalServerKind::Llamacpp),
        _ => None,
    }
}

fn plain_text(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
}

/// An absolute path on this machine (`C:\...` or `C:/...`). A relative folder would mean whatever
/// folder the launcher happens to start in, and a network path is not a local install.
fn full_local_path(f: &str) -> bool {
    let b = f.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

/// A full path to a file on this machine: a drive path, or on Linux a path from `/`.
fn full_file_path(f: &str) -> bool {
    plain_text(f, MAX_FOLDER) && (full_local_path(f) || (!cfg!(windows) && f.starts_with('/')))
}

fn ends_with_ci(f: &str, ext: &str) -> bool {
    f.len() >= ext.len()
        && f.is_char_boundary(f.len() - ext.len())
        && f[f.len() - ext.len()..].eq_ignore_ascii_case(ext)
}

/// A server program Helm may start: a full path to a real program. Command files and scripts are
/// refused (they would run through a shell), and on Windows it must be an `.exe`. The image
/// generation settings hold ComfyUI's program to the same rule.
pub fn program_ok(f: &str) -> bool {
    full_file_path(f)
        && ![".cmd", ".bat", ".ps1", ".vbs", ".js", ".sh"]
            .iter()
            .any(|e| ends_with_ci(f, e))
        && (!cfg!(windows) || ends_with_ci(f, ".exe"))
}

/// A model file: a full path to a `.gguf` file.
fn gguf_ok(f: &str) -> bool {
    full_file_path(f) && ends_with_ci(f, ".gguf")
}

/// A game as the list holds it: a bare process name, `.exe` added when it is missing. `None` for
/// a name with a path in it, control characters, or the wrong length.
pub fn game_name(raw: &str) -> Option<String> {
    let g = raw.trim();
    if !plain_text(g, MAX_GAME_NAME) || g.contains(['/', '\\', ':']) {
        return None;
    }
    Some(if g.to_ascii_lowercase().ends_with(".exe") {
        g.to_owned()
    } else {
        format!("{g}.exe")
    })
}

/// The list with bad names and repeats (in any case) left out.
fn game_list<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for g in names.filter_map(game_name) {
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&g)) {
            out.push(g);
        }
    }
    out
}

fn alias_key_ok(k: &str) -> bool {
    k.starts_with("local/") && plain_text(k, MAX_MODEL_ID)
}

fn alias_ok(a: &str) -> bool {
    plain_text(a, MAX_ALIAS)
}

/// A comfort size in its range. The window bound is kept at read and use (a value over the model's
/// window only delays the banner); here it is the outer bound.
fn comfort_ok(n: u64) -> bool {
    (MIN_COMFORT..=MAX_COMFORT).contains(&n)
}

/// A "best for" line: one line of text, up to [`MAX_BEST_FOR`] characters.
fn best_for_ok(a: &str) -> bool {
    plain_text(a, MAX_BEST_FOR)
}

/// A largest context in its range.
fn ceiling_ok(n: u64) -> bool {
    (MIN_CEILING..=MAX_CEILING).contains(&n)
}

/// A step-up target: a local model id that is not the model asking for the suggestion.
fn step_up_ok(id: &str, target: &str) -> bool {
    alias_key_ok(target) && target != id
}

/// A name for the hide list: one line, trimmed.
fn hidden_name(raw: &str) -> Option<String> {
    let n = raw.trim();
    plain_text(n, MAX_MODEL_ID).then(|| n.to_owned())
}

/// The list with bad names and repeats (in any case, and with or without a trailing `:latest`)
/// left out.
fn hidden_list<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in names.filter_map(hidden_name) {
        if !out.iter().any(|x| same_name(x, &n)) {
            out.push(n);
        }
    }
    out
}

/// The old routine-work list with what is not a local model id, and repeats, left out. Only the
/// one-time migration on read still uses it: that list becomes the starting list of the automatic
/// sources.
fn routine_list<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in ids.map(str::trim) {
        if alias_key_ok(id)
            && helm_chats::local::split(id).is_some()
            && !out.iter().any(|x| x == id)
        {
            out.push(id.to_owned());
        }
    }
    out
}

/// A model id a source list may name: a local model id (`local/<server>/<model>`) that is well
/// formed, or a Claude model id (any plain text that is not a malformed local id). Never a picture
/// model (`image/<id>`): a chat from these places would send its messages to ComfyUI word for word.
/// Never a pay-as-you-go one either: these chats open by themselves.
fn source_model_ok(m: &str) -> bool {
    let m = m.trim();
    if !plain_text(m, MAX_MODEL_ID)
        || m.starts_with(helm_chats::local::PICTURE_PREFIX)
        || m.starts_with(helm_chats::local::PAID_PREFIX)
    {
        return false;
    }
    if m.starts_with(helm_chats::local::PREFIX) {
        return helm_chats::local::split(m).is_some();
    }
    true
}

/// One source's list as a read finds it: each entry is a model (a bare string, or an object with a
/// `model` and an optional `effort`), bad entries drop on their own, repeats go, and at most
/// [`MAX_SOURCE_MODELS`] stay. An effort that is not one of the five drops its whole entry.
fn source_entries(list: &[Value]) -> Vec<SourceEntry> {
    let mut out: Vec<SourceEntry> = Vec::new();
    for e in list {
        let (model, effort) = match e {
            Value::String(s) => (s.as_str(), None),
            Value::Object(_) => {
                let model = e.get("model").and_then(Value::as_str).unwrap_or("");
                let raw_effort = e.get("effort").and_then(Value::as_str);
                // An effort that is not one of the five drops the entry rather than guessing.
                if e.get("effort").is_some()
                    && !raw_effort.is_some_and(helm_chats::catalogue::is_effort)
                {
                    continue;
                }
                (model, raw_effort.map(str::to_owned))
            }
            _ => continue,
        };
        let model = model.trim();
        if !source_model_ok(model) || out.iter().any(|x| x.model == model) {
            continue;
        }
        out.push(SourceEntry {
            model: model.to_owned(),
            effort,
        });
    }
    out.truncate(MAX_SOURCE_MODELS);
    out
}

/// A source list as a save gives it, checked: each entry's model is a Claude id or a local id whose
/// server is set up, each effort is one of the five, at most [`MAX_SOURCE_MODELS`] per source and
/// no repeats. The first problem refuses, naming the source and the field.
fn check_source_models(sm: &SourceModels, servers: &[Server]) -> Result<SourceModels, String> {
    let mut out = SourceModels::default();
    for (source, list) in [
        (ChatSource::App, &sm.app),
        (ChatSource::Telegram, &sm.telegram),
        (ChatSource::Speakers, &sm.speakers),
        (ChatSource::Voice, &sm.voice),
        (ChatSource::Schedules, &sm.schedules),
    ] {
        let name = source.key();
        if list.len() > MAX_SOURCE_MODELS {
            return Err(format!(
                "At most {MAX_SOURCE_MODELS} models can be listed for {name}."
            ));
        }
        for e in list {
            let m = e.model.trim();
            if m.starts_with(helm_chats::local::PICTURE_PREFIX) {
                return Err(format!(
                    "A picture model cannot be listed for {name}: picture chats are only started in the app, by picking the picture model for a new chat."
                ));
            }
            if m.starts_with(helm_chats::local::PAID_PREFIX) {
                return Err(format!(
                    "A pay-as-you-go model cannot be listed for {name}: each of its answers costs money, so it is picked for one chat at a time."
                ));
            }
            if !source_model_ok(m) {
                return Err(format!(
                    "A model listed for {name} must be a Claude model id or a local model id (local/<server>/<model>), not \"{}\".",
                    e.model.chars().take(60).collect::<String>()
                ));
            }
            if let Some(eff) = e.effort.as_deref() {
                if !helm_chats::catalogue::is_effort(eff) {
                    return Err(format!(
                        "An effort listed for {name} must be low, medium, high, xhigh or max, not \"{}\".",
                        eff.chars().take(20).collect::<String>()
                    ));
                }
            }
            if let Some((server, _)) = helm_chats::local::split(m) {
                if !servers.iter().any(|x| x.id == server) {
                    let ids: Vec<&str> = servers.iter().map(|x| x.id.as_str()).collect();
                    return Err(format!(
                        "There is no local model server \"{server}\" for a model listed for {name}. The servers are {}.",
                        ids.join(", ")
                    ));
                }
            }
            if !out.get(source).iter().any(|x| x.model == m) {
                out.push(
                    source,
                    SourceEntry {
                        model: m.to_owned(),
                        effort: e.effort.clone(),
                    },
                );
            }
        }
    }
    Ok(out)
}

fn same_name(a: &str, b: &str) -> bool {
    norm_name(a) == norm_name(b)
}

pub(crate) fn norm_name(n: &str) -> String {
    let n = n.trim().to_lowercase();
    n.strip_suffix(":latest").map(str::to_owned).unwrap_or(n)
}

impl LocalSettings {
    /// Whether the hide list names this model: by its id, the name its server gives it, or the
    /// name the app shows for it.
    pub fn hides(&self, id: &str, model: &str, shown: &str) -> bool {
        self.hidden
            .iter()
            .any(|h| same_name(h, id) || same_name(h, model) || same_name(h, shown))
    }

    /// The scripts of a model, matched on its server and its name without `:latest`. `None`
    /// when it has none, or both are empty.
    pub fn scripts_for(&self, server_id: &str, model: &str) -> Option<&ModelScripts> {
        self.scripts
            .iter()
            .find(|(id, _)| {
                helm_chats::local::split(id)
                    .is_some_and(|(s, m)| s == server_id && norm_name(m) == norm_name(model))
            })
            .map(|(_, v)| v)
            .filter(|v| !v.is_empty())
    }
}

/// A script's text: up to [`MAX_SCRIPT`] characters, line breaks and tabs allowed, no other
/// control character.
fn script_ok(t: &str) -> bool {
    t.chars().count() <= MAX_SCRIPT
        && !t
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

fn task_ok(t: &str) -> bool {
    plain_text(t, MAX_TASK) && !t.contains('"')
}

fn pause_file_ok(f: &str) -> bool {
    plain_text(f, MAX_PAUSE_FILE) && full_local_path(f)
}

fn int_in(v: &Value, lo: u32, hi: u32) -> Option<u32> {
    let n = v.as_u64()?;
    (n >= u64::from(lo) && n <= u64::from(hi)).then_some(n as u32)
}

/// A llama.cpp server's text field, when it is there, non-empty and passes `ok`.
fn llama_text(e: &Map<String, Value>, field: &str, ok: fn(&str) -> bool) -> Option<String> {
    if e.get("kind").and_then(Value::as_str) != Some("llamacpp") {
        return None;
    }
    e.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty() && ok(t))
        .map(str::to_owned)
}

/// Every field on its own; a server with a bad address gets its kind's default address.
pub fn read_lenient(v: &Value) -> LocalSettings {
    let mut s = LocalSettings::default();
    let Some(o) = v.as_object() else { return s };
    if let Some(list) = o.get("servers").and_then(Value::as_array) {
        let mut seen: Vec<Server> = Vec::new();
        for e in list.iter().take(MAX_SERVERS) {
            let Some(e) = e.as_object() else { continue };
            let (Some(id), Some(kind)) = (
                e.get("id").and_then(Value::as_str).filter(|i| id_ok(i)),
                e.get("kind").and_then(kind_of),
            ) else {
                continue;
            };
            if seen.iter().any(|x| x.id == id) {
                continue;
            }
            let name = e
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| plain_text(n, 60))
                .unwrap_or(id)
                .to_owned();
            let base_url = e
                .get("baseUrl")
                .and_then(Value::as_str)
                .and_then(|u| check_base_url(u).ok())
                .unwrap_or_else(|| default_url(kind).to_owned());
            seen.push(Server {
                id: id.to_owned(),
                name,
                kind,
                base_url,
                enabled: e.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                model: e
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|m| plain_text(m, 200))
                    .map(str::to_owned),
                auto_start: e.get("autoStart").and_then(Value::as_bool).unwrap_or(true),
                folder: e
                    .get("folder")
                    .and_then(Value::as_str)
                    .filter(|f| plain_text(f, MAX_FOLDER))
                    .map(str::to_owned),
                preset: e
                    .get("preset")
                    .and_then(Value::as_str)
                    .filter(|p| plain_text(p, MAX_PRESET))
                    .map(str::to_owned),
                chat_cap: e.get("chatCap").and_then(|v| int_in(v, 0, MAX_CHAT_CAP)),
                program: llama_text(e, "program", program_ok),
                model_file: llama_text(e, "modelFile", gguf_ok),
                draft_file: llama_text(e, "draftFile", gguf_ok),
                args: llama_text(e, "args", |a| crate::llama::check_args(a).is_ok()),
                need_gb: e
                    .get("needGb")
                    .and_then(|v| int_in(v, MIN_NEED_GB, MAX_NEED_GB))
                    .filter(|_| kind == LocalServerKind::Llamacpp),
            });
        }
        s.servers = seen;
    }
    if let Some(n) = o
        .get("ollamaContext")
        .and_then(|v| int_in(v, MIN_CONTEXT, MAX_CONTEXT))
    {
        s.ollama_context = n;
    }
    if let Some(n) = o
        .get("keepAliveMinutes")
        .and_then(|v| int_in(v, MIN_KEEP_ALIVE, MAX_KEEP_ALIVE))
    {
        s.keep_alive_minutes = n;
    }
    if let Some(n) = o
        .get("strataNeedGb")
        .and_then(|v| int_in(v, MIN_STRATA_GB, MAX_STRATA_GB))
    {
        s.strata_need_gb = n;
    }
    if let Some(n) = o
        .get("speechReserveGb")
        .and_then(|v| int_in(v, MIN_SPEECH_RESERVE_GB, MAX_SPEECH_RESERVE_GB))
    {
        s.speech_reserve_gb = n;
    }
    if let Some(t) = o
        .get("tools")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
    {
        s.tools = t;
    }
    if let Some(c) = o
        .get("compareWith")
        .and_then(Value::as_str)
        .and_then(CompareModel::parse)
    {
        s.compare_with = c;
    }
    if let Some(list) = o.get("games").and_then(Value::as_array) {
        s.games = game_list(list.iter().filter_map(Value::as_str));
        s.games.truncate(MAX_GAMES);
    }
    if let Some(map) = o.get("aliases").and_then(Value::as_object) {
        s.aliases = map
            .iter()
            .filter_map(|(k, v)| Some((k.as_str(), v.as_str()?.trim())))
            .filter(|(k, v)| alias_key_ok(k) && alias_ok(v))
            .take(MAX_ALIASES)
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
    }
    if let Some(map) = o.get("comfort").and_then(Value::as_object) {
        s.comfort = map
            .iter()
            .filter_map(|(k, v)| {
                let n = v.as_u64()?;
                (alias_key_ok(k) && comfort_ok(n)).then(|| (k.to_owned(), n))
            })
            .take(MAX_FIT)
            .collect();
    }
    if let Some(map) = o.get("bestFor").and_then(Value::as_object) {
        s.best_for = map
            .iter()
            .filter_map(|(k, v)| Some((k.as_str(), v.as_str()?.trim())))
            .filter(|(k, v)| alias_key_ok(k) && best_for_ok(v))
            .take(MAX_ALIASES)
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
    }
    if let Some(map) = o.get("ceilings").and_then(Value::as_object) {
        s.ceilings = map
            .iter()
            .filter_map(|(k, v)| {
                let n = v.as_u64()?;
                (alias_key_ok(k) && ceiling_ok(n)).then(|| (k.to_owned(), n))
            })
            .take(MAX_FIT)
            .collect();
    }
    if let Some(map) = o.get("stepUp").and_then(Value::as_object) {
        s.step_up = map
            .iter()
            .filter_map(|(k, v)| Some((k.as_str(), v.as_str()?.trim())))
            .filter(|(k, v)| alias_key_ok(k) && step_up_ok(k, v))
            .take(MAX_FIT)
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
    }
    if let Some(list) = o.get("hidden").and_then(Value::as_array) {
        s.hidden = hidden_list(list.iter().filter_map(Value::as_str));
        s.hidden.truncate(MAX_HIDDEN);
    }
    if let Some(obj) = o.get("sourceModels").and_then(Value::as_object) {
        if let Some(list) = obj.get("app").and_then(Value::as_array) {
            s.source_models.app = source_entries(list);
        }
        if let Some(list) = obj.get("telegram").and_then(Value::as_array) {
            s.source_models.telegram = source_entries(list);
        }
        if let Some(list) = obj.get("speakers").and_then(Value::as_array) {
            s.source_models.speakers = source_entries(list);
        }
        if let Some(list) = obj.get("voice").and_then(Value::as_array) {
            s.source_models.voice = source_entries(list);
        }
        if let Some(list) = obj.get("schedules").and_then(Value::as_array) {
            s.source_models.schedules = source_entries(list);
        }
    } else if let Some(list) = o.get("routine").and_then(Value::as_array) {
        // One-time migration on read: the old routine-work list becomes the starting list of
        // every automatic source, with no effort. The app's list starts empty, so app chats keep
        // today's behaviour until the user lists models for them.
        let ids: Vec<SourceEntry> = routine_list(list.iter().filter_map(Value::as_str))
            .into_iter()
            .map(|model| SourceEntry {
                model,
                effort: None,
            })
            .collect();
        s.source_models.telegram = ids.clone();
        s.source_models.speakers = ids.clone();
        s.source_models.voice = ids.clone();
        s.source_models.schedules = ids;
    }
    if let Some(map) = o.get("scripts").and_then(Value::as_object) {
        s.scripts = map
            .iter()
            .filter_map(|(k, v)| {
                let text = |f: &str| v.get(f).and_then(Value::as_str).unwrap_or_default();
                let one = ModelScripts {
                    before: text("before").to_owned(),
                    after: text("after").to_owned(),
                };
                (alias_key_ok(k)
                    && script_ok(&one.before)
                    && script_ok(&one.after)
                    && !one.is_empty())
                .then(|| (k.to_owned(), one))
            })
            .take(MAX_SCRIPTS)
            .collect();
    }
    if let Some(n) = o
        .get("gameLiftMinutes")
        .and_then(|v| int_in(v, MIN_GAME_LIFT, MAX_GAME_LIFT))
    {
        s.game_lift_minutes = n;
    }
    s.restart_task = o
        .get("restartTask")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| task_ok(t))
        .map(str::to_owned);
    s.pause_file = o
        .get("pauseFile")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|f| pause_file_ok(f))
        .map(str::to_owned);
    s
}

/// One server as a save names it: an empty or missing `id` makes a new server.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub kind: LocalServerKind,
    pub base_url: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default = "yes")]
    pub auto_start: bool,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub chat_cap: Option<u32>,
    #[serde(default)]
    pub program: Option<String>,
    #[serde(default)]
    pub model_file: Option<String>,
    #[serde(default)]
    pub draft_file: Option<String>,
    #[serde(default)]
    pub args: Option<String>,
    #[serde(default)]
    pub need_gb: Option<u32>,
}

impl ServerInput {
    /// The input that saves `s` unchanged.
    pub fn from_server(s: &Server) -> Self {
        Self {
            id: Some(s.id.clone()),
            name: s.name.clone(),
            kind: s.kind,
            base_url: s.base_url.clone(),
            enabled: s.enabled,
            model: s.model.clone(),
            auto_start: s.auto_start,
            folder: s.folder.clone(),
            preset: s.preset.clone(),
            chat_cap: s.chat_cap,
            program: s.program.clone(),
            model_file: s.model_file.clone(),
            draft_file: s.draft_file.clone(),
            args: s.args.clone(),
            need_gb: s.need_gb,
        }
    }
}

fn yes() -> bool {
    true
}

/// The id a new server gets: its name, lower-cased with dashes, made unique.
fn fresh_id(name: &str, taken: &[String]) -> String {
    let mut base: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    base = base.trim_matches('-').chars().take(24).collect();
    if base.is_empty() {
        base = "server".into();
    }
    let mut id = base.clone();
    let mut n = 1;
    while taken.contains(&id) || RESERVED_IDS.contains(&id.as_str()) {
        n += 1;
        id = format!("{base}-{n}");
    }
    id
}

/// What a save may change. `servers` replaces the whole list; the rest change one value each.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Changes {
    pub servers: Option<Vec<ServerInput>>,
    pub ollama_context: Option<u32>,
    pub keep_alive_minutes: Option<u32>,
    pub strata_need_gb: Option<u32>,
    pub speech_reserve_gb: Option<u32>,
    pub tools: Option<ToolsSetup>,
    pub compare_with: Option<CompareModel>,
    /// Replaces the whole list.
    pub games: Option<Vec<String>>,
    /// Model id to name: sets those names and leaves the others. Empty text clears a name.
    pub aliases: Option<BTreeMap<String, String>>,
    /// Model id to the chat size it works well up to, in tokens: sets those and leaves the
    /// others. 0 clears one.
    pub comfort: Option<BTreeMap<String, u64>>,
    /// Model id to the other model suggested when a chat outgrows it: sets those and leaves the
    /// others. Empty text clears one.
    pub step_up: Option<BTreeMap<String, String>>,
    /// Model id to the largest context it can hold, in tokens: sets those and leaves the others.
    /// 0 clears one.
    pub ceilings: Option<BTreeMap<String, u64>>,
    /// Model id to the line saying what it is best for: sets those and leaves the others. Empty
    /// text clears one.
    pub best_for: Option<BTreeMap<String, String>>,
    /// Replaces the whole hide list.
    pub hidden: Option<Vec<String>>,
    /// Replaces the whole set of per-source model lists. All five sources are given together; a
    /// source left out of the object is emptied, so a caller that changes one source sends the
    /// other four as they are.
    pub source_models: Option<SourceModels>,
    /// Model id to its scripts: sets those and leaves the others. Two empty scripts clear one.
    pub scripts: Option<BTreeMap<String, ModelScripts>>,
    pub game_lift_minutes: Option<u32>,
    /// Empty text clears it.
    pub restart_task: Option<String>,
    /// Empty text clears it.
    pub pause_file: Option<String>,
}

/// A llama.cpp server's own fields as a save gives them.
#[derive(Default)]
struct LlamaFields {
    program: Option<String>,
    model_file: Option<String>,
    draft_file: Option<String>,
    args: Option<String>,
    need_gb: Option<u32>,
}

/// The llama.cpp fields of a save checked, each refusal naming its field. Other kinds keep none
/// of them.
fn check_llama(e: &ServerInput) -> Result<LlamaFields, String> {
    if e.kind != LocalServerKind::Llamacpp {
        return Ok(LlamaFields::default());
    }
    let text = |v: &Option<String>| {
        v.as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
    };
    let program = text(&e.program);
    if program.as_deref().is_some_and(|p| !program_ok(p)) {
        return Err(if cfg!(windows) {
            "the program must be a full path to the server's .exe on this machine, like C:\\llama.cpp\\llama-server.exe (not a .cmd, .bat or script).".to_owned()
        } else {
            "the program must be a full path to the server program on this machine (not a script)."
                .to_owned()
        });
    }
    let model_file = text(&e.model_file);
    if model_file.as_deref().is_some_and(|f| !gguf_ok(f)) {
        return Err("the model file must be a full path to a .gguf file on this machine, like C:\\models\\model.gguf.".to_owned());
    }
    let draft_file = text(&e.draft_file);
    if draft_file.as_deref().is_some_and(|f| !gguf_ok(f)) {
        return Err(
            "the draft model file must be a full path to a .gguf file on this machine.".to_owned(),
        );
    }
    if program.is_some() && model_file.is_none() {
        return Err(
            "a llama.cpp server Helm starts needs its model file as well as its program."
                .to_owned(),
        );
    }
    let args = text(&e.args);
    if let Some(a) = &args {
        crate::llama::check_args(a).map_err(|m| format!("{m}."))?;
    }
    let need_gb = match e.need_gb {
        None => None,
        Some(n) if (MIN_NEED_GB..=MAX_NEED_GB).contains(&n) => Some(n),
        Some(_) => {
            return Err(format!(
                "the memory it needs must be a whole number of GB from {MIN_NEED_GB} to {MAX_NEED_GB} (leave it empty to work it out from the model file)."
            ))
        }
    };
    Ok(LlamaFields {
        program,
        model_file,
        draft_file,
        args,
        need_gb,
    })
}

fn range_err(what: &str, lo: u32, hi: u32) -> String {
    format!("{what} must be a whole number from {lo} to {hi}.")
}

/// `current` with `changes` applied, or the first problem. Nothing is stored here.
pub fn apply_changes(current: &LocalSettings, changes: &Changes) -> Result<LocalSettings, String> {
    let mut s = current.clone();
    if let Some(list) = &changes.servers {
        if list.len() > MAX_SERVERS {
            return Err(format!("At most {MAX_SERVERS} servers can be set up."));
        }
        let mut out: Vec<Server> = Vec::new();
        let mut taken: Vec<String> = list
            .iter()
            .filter_map(|e| e.id.clone().filter(|i| !i.is_empty()))
            .collect();
        for (i, e) in list.iter().enumerate() {
            let n = i + 1;
            if !plain_text(&e.name, 60) {
                return Err(format!(
                    "Server {n}: the name must be 1 to 60 characters, on one line."
                ));
            }
            let base_url = check_base_url(&e.base_url).map_err(|m| format!("Server {n}: {m}"))?;
            let id = match e.id.as_deref().filter(|i| !i.is_empty()) {
                Some(id) => {
                    if RESERVED_IDS.contains(&id) {
                        return Err(format!(
                            "Server {n}: the id {id} is kept for the picture models; give this server another id."
                        ));
                    }
                    if !id_ok(id) {
                        return Err(format!(
                            "Server {n}: the id may hold a-z, 0-9 and -, up to 32 characters."
                        ));
                    }
                    id.to_owned()
                }
                None => {
                    let id = fresh_id(&e.name, &taken);
                    taken.push(id.clone());
                    id
                }
            };
            if out.iter().any(|x| x.id == id) {
                return Err(format!("Server {n}: the id {id} is used twice."));
            }
            // The kind of a server that already exists does not change: chats are tied to it.
            if let Some(old) = current.servers.iter().find(|x| x.id == id) {
                if old.kind != e.kind {
                    return Err(format!(
                        "Server {n}: the kind of {id} can't change. Add a new server instead."
                    ));
                }
            }
            let model = match e.model.as_deref().map(str::trim) {
                None | Some("") => None,
                Some(m) if plain_text(m, 200) => Some(m.to_owned()),
                Some(_) => return Err(format!("Server {n}: the model name is not valid.")),
            };
            let folder = match e.folder.as_deref().map(str::trim) {
                None | Some("") => None,
                Some(f) if plain_text(f, MAX_FOLDER) && full_local_path(f) => Some(f.to_owned()),
                Some(_) => return Err(format!(
                    "Server {n}: the Strata folder must be a full path on this machine, like C:\\Strata\\terminal\\current."
                )),
            };
            let preset = match e.preset.as_deref().map(str::trim) {
                None | Some("") => None,
                Some(p) if plain_text(p, MAX_PRESET) => {
                    // A name starting with "-" would reach the launcher as an option, not a preset.
                    if p.starts_with('-') {
                        return Err(format!(
                            "Server {n}: the preset name cannot start with \"-\"."
                        ));
                    }
                    Some(p.to_owned())
                }
                Some(_) => return Err(format!("Server {n}: the preset name is not valid.")),
            };
            let chat_cap = match e.chat_cap {
                None => None,
                Some(n) if n <= MAX_CHAT_CAP => Some(n),
                Some(_) => {
                    return Err(format!(
                        "Server {n}: the working-chat cap must be 0 to {MAX_CHAT_CAP} \
                         (0 switches it off; leave it unset to follow the default)."
                    ))
                }
            };
            let llama = check_llama(e).map_err(|m| format!("Server {n}: {m}"))?;
            // A llama.cpp server is started from its program, never from a Strata folder.
            let (folder, preset) = if e.kind == LocalServerKind::Llamacpp {
                (None, None)
            } else {
                (folder, preset)
            };
            out.push(Server {
                id,
                name: e.name.trim().to_owned(),
                kind: e.kind,
                base_url,
                enabled: e.enabled,
                model,
                auto_start: e.auto_start,
                folder,
                preset,
                chat_cap,
                program: llama.program,
                model_file: llama.model_file,
                draft_file: llama.draft_file,
                args: llama.args,
                need_gb: llama.need_gb,
            });
        }
        s.servers = out;
    }
    if let Some(n) = changes.ollama_context {
        if !(MIN_CONTEXT..=MAX_CONTEXT).contains(&n) {
            return Err(range_err(
                "The Ollama context size",
                MIN_CONTEXT,
                MAX_CONTEXT,
            ));
        }
        s.ollama_context = n;
    }
    if let Some(n) = changes.keep_alive_minutes {
        if !(MIN_KEEP_ALIVE..=MAX_KEEP_ALIVE).contains(&n) {
            return Err(range_err(
                "The keep-alive time (minutes)",
                MIN_KEEP_ALIVE,
                MAX_KEEP_ALIVE,
            ));
        }
        s.keep_alive_minutes = n;
    }
    if let Some(n) = changes.strata_need_gb {
        if !(MIN_STRATA_GB..=MAX_STRATA_GB).contains(&n) {
            return Err(range_err(
                "The Strata memory figure (GB)",
                MIN_STRATA_GB,
                MAX_STRATA_GB,
            ));
        }
        s.strata_need_gb = n;
    }
    if let Some(n) = changes.speech_reserve_gb {
        if !(MIN_SPEECH_RESERVE_GB..=MAX_SPEECH_RESERVE_GB).contains(&n) {
            return Err(range_err(
                "The memory kept for speech (GB)",
                MIN_SPEECH_RESERVE_GB,
                MAX_SPEECH_RESERVE_GB,
            ));
        }
        s.speech_reserve_gb = n;
    }
    if let Some(t) = changes.tools {
        s.tools = t;
    }
    if let Some(c) = changes.compare_with {
        s.compare_with = c;
    }
    if let Some(list) = &changes.games {
        let named: Vec<&str> = list
            .iter()
            .map(|g| g.trim())
            .filter(|g| !g.is_empty())
            .collect();
        if let Some(bad) = named.iter().find(|g| game_name(g).is_none()) {
            return Err(format!(
                "\"{}\" is not a program name. Name the game's program, like game.exe, without a folder.",
                bad.chars().take(40).collect::<String>()
            ));
        }
        let games = game_list(named.into_iter());
        if games.len() > MAX_GAMES {
            return Err(format!("At most {MAX_GAMES} games can be listed."));
        }
        s.games = games;
    }
    if let Some(map) = &changes.aliases {
        for (id, name) in map {
            if !alias_key_ok(id) {
                return Err("That is not a local model.".to_owned());
            }
            match name.trim() {
                "" => {
                    s.aliases.remove(id);
                }
                n if alias_ok(n) => {
                    s.aliases.insert(id.clone(), n.to_owned());
                }
                _ => {
                    return Err(format!(
                        "A model's name must be one line of text, up to {MAX_ALIAS} characters."
                    ))
                }
            }
        }
        if s.aliases.len() > MAX_ALIASES {
            return Err(format!(
                "At most {MAX_ALIASES} models can have a name of your own."
            ));
        }
    }
    if let Some(map) = &changes.comfort {
        for (id, n) in map {
            if !alias_key_ok(id) {
                return Err("That is not a local model.".to_owned());
            }
            if *n == 0 {
                s.comfort.remove(id);
                continue;
            }
            if !comfort_ok(*n) {
                return Err(format!(
                    "The size a model works well up to must be a whole number from {MIN_COMFORT} to {MAX_COMFORT} (0 clears it)."
                ));
            }
            s.comfort.insert(id.clone(), *n);
        }
        if s.comfort.len() > MAX_FIT {
            return Err(format!(
                "At most {MAX_FIT} models can have a size they work well up to."
            ));
        }
    }
    if let Some(map) = &changes.best_for {
        for (id, line) in map {
            if !alias_key_ok(id) {
                return Err("That is not a local model.".to_owned());
            }
            match line.trim() {
                "" => {
                    s.best_for.remove(id);
                }
                l if best_for_ok(l) => {
                    s.best_for.insert(id.clone(), l.to_owned());
                }
                _ => {
                    return Err(format!(
                        "What a model is best for must be one line of text, up to {MAX_BEST_FOR} characters."
                    ))
                }
            }
        }
        if s.best_for.len() > MAX_ALIASES {
            return Err(format!(
                "At most {MAX_ALIASES} models can have a line of your own."
            ));
        }
    }
    if let Some(map) = &changes.ceilings {
        for (id, n) in map {
            if !alias_key_ok(id) {
                return Err("That is not a local model.".to_owned());
            }
            if *n == 0 {
                s.ceilings.remove(id);
                continue;
            }
            if !ceiling_ok(*n) {
                return Err(format!(
                    "The largest context a model can hold must be a whole number from {MIN_CEILING} to {MAX_CEILING} (0 clears it)."
                ));
            }
            s.ceilings.insert(id.clone(), *n);
        }
        if s.ceilings.len() > MAX_FIT {
            return Err(format!(
                "At most {MAX_FIT} models can have a largest context set."
            ));
        }
    }
    if let Some(map) = &changes.step_up {
        for (id, target) in map {
            if !alias_key_ok(id) {
                return Err("That is not a local model.".to_owned());
            }
            match target.trim() {
                "" => {
                    s.step_up.remove(id);
                }
                t if step_up_ok(id, t) => {
                    s.step_up.insert(id.clone(), t.to_owned());
                }
                t if !alias_key_ok(t) => {
                    return Err(format!(
                        "A suggested model must be a local model id (local/<server>/<model>), not \"{t}\"."
                    ));
                }
                _ => {
                    return Err("A model cannot be suggested in place of itself.".to_owned());
                }
            }
        }
        if s.step_up.len() > MAX_FIT {
            return Err(format!(
                "At most {MAX_FIT} models can suggest a step-up model."
            ));
        }
    }
    if let Some(list) = &changes.hidden {
        let named = hidden_list(list.iter().map(String::as_str));
        if list
            .iter()
            .any(|n| !n.trim().is_empty() && hidden_name(n).is_none())
        {
            return Err(format!(
                "A hidden model's name must be one line of text, up to {MAX_MODEL_ID} characters."
            ));
        }
        if named.len() > MAX_HIDDEN {
            return Err(format!("At most {MAX_HIDDEN} names can be hidden."));
        }
        s.hidden = named;
    }
    if let Some(sm) = &changes.source_models {
        s.source_models = check_source_models(sm, &s.servers)?;
    }
    if let Some(map) = &changes.scripts {
        for (id, one) in map {
            if !alias_key_ok(id) {
                return Err("That is not a local model.".to_owned());
            }
            if !script_ok(&one.before) || !script_ok(&one.after) {
                return Err(format!(
                    "A script must be text of up to {MAX_SCRIPT} characters, without control characters other than line breaks."
                ));
            }
            if one.is_empty() {
                s.scripts.remove(id);
            } else {
                s.scripts.insert(id.clone(), one.clone());
            }
        }
        if s.scripts.len() > MAX_SCRIPTS {
            return Err(format!("At most {MAX_SCRIPTS} models can have a script."));
        }
    }
    if let Some(n) = changes.game_lift_minutes {
        if !(MIN_GAME_LIFT..=MAX_GAME_LIFT).contains(&n) {
            return Err(range_err(
                "The wait after a game closes (minutes)",
                MIN_GAME_LIFT,
                MAX_GAME_LIFT,
            ));
        }
        s.game_lift_minutes = n;
    }
    if let Some(t) = &changes.restart_task {
        s.restart_task = match t.trim() {
            "" => None,
            t if task_ok(t) => Some(t.to_owned()),
            _ => {
                return Err(format!(
                    "The restart task must be the task's name, up to {MAX_TASK} characters on one line, without quotes."
                ))
            }
        };
    }
    if let Some(f) = &changes.pause_file {
        s.pause_file = match f.trim() {
            "" => None,
            f if pause_file_ok(f) => Some(f.to_owned()),
            _ => return Err(
                "The pause file must be a full path on this machine, like C:\\Models\\paused.flag."
                    .to_owned(),
            ),
        };
    }
    Ok(s)
}

/// The settings as the agents' `app_get_settings` shows them: every value, plus the servers'
/// enabled flags by id. Never an address or a key.
pub fn enabled_map(s: &LocalSettings) -> Map<String, Value> {
    s.servers
        .iter()
        .map(|x| (x.id.clone(), json!(x.enabled)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_rule_keeps_servers_on_this_machine() {
        for (raw, want) in [
            ("http://127.0.0.1:9101", Ok("http://127.0.0.1:9101")),
            ("http://127.0.0.1:9101/", Ok("http://127.0.0.1:9101")),
            ("  HTTP://LocalHost:9102  ", Ok("http://localhost:9102")),
            ("http://[::1]:8080", Ok("http://[::1]:8080")),
            ("http://127.0.0.1", Ok("http://127.0.0.1:80")),
            ("https://127.0.0.1:1", Err("http://")),
            ("http://192.168.1.5:9102", Err("not on this machine")),
            ("http://localhost.evil.test:1", Err("not on this machine")),
            ("http://127.0.0.1:1@evil.test:2", Err("parts")),
            ("http://user@127.0.0.1:1", Err("parts")),
            ("http://127.0.0.1:1/v1", Err("path")),
            ("http://127.0.0.1:1?x=1", Err("parts")),
            ("http://127.0.0.1:0", Err("port")),
            ("http://127.0.0.1:99999", Err("port")),
            ("http://127.0.0.1:abc", Err("port")),
            ("http://0.0.0.0:1", Err("not on this machine")),
            ("", Err("http://")),
        ] {
            match (check_base_url(raw), want) {
                (Ok(got), Ok(w)) => assert_eq!(got, w, "{raw}"),
                (Err(e), Err(w)) => assert!(e.contains(w), "{raw}: {e}"),
                (got, want) => panic!("{raw}: {got:?} vs {want:?}"),
            }
        }
    }

    #[test]
    fn lenient_reads_and_strict_saves() {
        // A stored record with a bad field keeps the good ones; a foreign address is replaced.
        let s = read_lenient(&json!({
            "servers": [
                {"id": "strata", "name": "Strata", "kind": "strata", "baseUrl": "http://10.0.0.5:1", "enabled": false,
                 "autoStart": false, "folder": "C:/Strata/terminal/current", "preset": "Fast", "chatCap": 1},
                {"id": "ollama", "name": "Ollama", "kind": "ollama", "baseUrl": "http://127.0.0.1:1", "folder": "x".repeat(600), "preset": "ok", "chatCap": 99},
                {"id": "Bad Id", "name": "x", "kind": "ollama", "baseUrl": "http://127.0.0.1:1"},
                {"id": "strata", "name": "twice", "kind": "strata", "baseUrl": "http://127.0.0.1:1"},
            ],
            "ollamaContext": 100, "keepAliveMinutes": 30, "tools": "full", "compareWith": "haiku"
        }));
        assert_eq!(s.servers.len(), 2);
        assert_eq!(
            (
                s.servers[0].auto_start,
                s.servers[0].folder.as_deref(),
                s.servers[0].preset.as_deref(),
                s.servers[0].chat_cap
            ),
            (
                false,
                Some("C:/Strata/terminal/current"),
                Some("Fast"),
                Some(1),
            ),
            "the start-when-needed fields and the server's own cap read back"
        );
        assert_eq!(
            (
                s.servers[1].auto_start,
                s.servers[1].folder.as_deref(),
                s.servers[1].preset.as_deref(),
                s.servers[1].chat_cap
            ),
            (true, None, Some("ok"), None),
            "missing autoStart means yes; an over-long folder and a cap out of range drop"
        );
        assert_eq!(
            s.servers[0].base_url, STRATA_URL,
            "a foreign address falls back"
        );
        assert!(!s.servers[0].enabled);
        assert_eq!(
            (
                s.ollama_context,
                s.keep_alive_minutes,
                s.tools,
                s.compare_with
            ),
            (DEFAULT_CONTEXT, 30, ToolsSetup::Full, CompareModel::Haiku)
        );
        assert_eq!(
            (
                read_lenient(&json!({"speechReserveGb": 0})).speech_reserve_gb,
                read_lenient(&json!({"speechReserveGb": 6})).speech_reserve_gb,
                read_lenient(&json!({"speechReserveGb": 99})).speech_reserve_gb,
            ),
            (0, 6, DEFAULT_SPEECH_RESERVE_GB),
            "the speech reserve reads back, and a value out of range is the default"
        );
        // The graphics-card settings: bad names and paths drop, repeats fold, the list is capped.
        let many: Vec<String> = (0..25).map(|i| format!("game{i}.exe")).collect();
        let g = read_lenient(&json!({
            "games": ["somegame", "SomeGame.EXE", "C:\\Games\\x.exe", "", "other.exe"],
            "gameLiftMinutes": 10, "restartTask": " Model Restart ", "pauseFile": "C:/models/paused.flag"
        }));
        assert_eq!(
            (
                g.games.as_slice(),
                g.game_lift_minutes,
                g.restart_task.as_deref(),
                g.pause_file.as_deref()
            ),
            (
                ["somegame.exe".to_owned(), "other.exe".to_owned()].as_slice(),
                10,
                Some("Model Restart"),
                Some("C:/models/paused.flag")
            )
        );
        let g = read_lenient(&json!({
            "games": many, "gameLiftMinutes": 0, "restartTask": "a\"b", "pauseFile": "paused.flag"
        }));
        assert_eq!(
            (
                g.games.len(),
                g.game_lift_minutes,
                g.restart_task,
                g.pause_file
            ),
            (MAX_GAMES, DEFAULT_GAME_LIFT, None, None),
            "out of range or unsafe values fall back"
        );
        assert_eq!(read_lenient(&json!("junk")), LocalSettings::default());
        assert_eq!(
            read_lenient(&json!({"servers": []})).servers.len(),
            0,
            "an empty list is the user's choice"
        );

        // Per-model fit: a bad key, an out-of-range size or a self-suggestion drops on its own;
        // good ones trim in.
        let fit = read_lenient(&json!({
            "comfort": {"local/ollama/qwen": 20_000, "ollama/qwen": 30_000, "local/ollama/a": 999, "local/ollama/b": 50_000},
            "stepUp": {"local/ollama/a": " local/ollama/big ", "local/ollama/b": "local/ollama/b", "local/ollama/c": "flash-next"},
            "ceilings": {"local/ollama/qwen": 1_048_576, "ollama/qwen": 300_000, "local/ollama/a": 1_000, "local/ollama/b": 3_000_000}
        }));
        assert_eq!(
            (
                fit.comfort.get("local/ollama/qwen").copied(),
                fit.comfort.len(),
                fit.step_up.get("local/ollama/a").cloned(),
                fit.step_up.len(),
                fit.ceilings.into_iter().collect::<Vec<_>>()
            ),
            (
                Some(20_000),
                2,
                Some("local/ollama/big".to_owned()),
                1,
                vec![("local/ollama/qwen".to_owned(), 1_048_576)]
            ),
            "comfort sizes and largest contexts read; out-of-range ones, a self-suggestion and a foreign target drop"
        );

        // Strict saves: a new server gets an id from its name, and nothing is stored on a refusal.
        let cur = LocalSettings::default();
        let input = |name: &str, kind: LocalServerKind, url: &str| ServerInput {
            id: None,
            name: name.into(),
            kind,
            base_url: url.into(),
            enabled: true,
            model: None,
            auto_start: true,
            folder: None,
            preset: None,
            chat_cap: None,
            program: None,
            model_file: None,
            draft_file: None,
            args: None,
            need_gb: None,
        };
        let mut servers: Vec<ServerInput> =
            cur.servers.iter().map(ServerInput::from_server).collect();
        servers.push(input(
            "My Ollama",
            LocalServerKind::Ollama,
            "http://localhost:11500",
        ));
        let next = apply_changes(
            &cur,
            &Changes {
                servers: Some(servers.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(next.servers[2].id, "my-ollama");
        assert_eq!(next.servers[2].base_url, "http://localhost:11500");

        // The start-when-needed fields save and clear; a blank or over-long folder is refused.
        let mut tuned = servers.clone();
        tuned[0].auto_start = false;
        tuned[0].folder = Some(" D:/Strata/current ".into());
        tuned[0].preset = Some("Fast".into());
        let next = apply_changes(
            &next,
            &Changes {
                servers: Some(tuned.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            (
                next.servers[0].auto_start,
                next.servers[0].folder.as_deref(),
                next.servers[0].preset.as_deref()
            ),
            (false, Some("D:/Strata/current"), Some("Fast")),
            "trimmed on the way in"
        );
        tuned[0].auto_start = true;
        tuned[0].folder = Some("".into());
        tuned[0].preset = Some("  ".into());
        let next = apply_changes(
            &next,
            &Changes {
                servers: Some(tuned.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            (
                next.servers[0].auto_start,
                next.servers[0].folder.as_deref(),
                next.servers[0].preset.as_deref()
            ),
            (true, None, None),
            "blank means the standard folder and preset"
        );
        // A folder must be a full path on this machine; a preset must not read as an option.
        for bad in [
            "x".repeat(MAX_FOLDER + 1),
            "Strata/terminal/current".to_string(),
            "\\\\server\\share\\Strata".to_string(),
        ] {
            tuned[0].folder = Some(bad.clone());
            assert!(
                apply_changes(
                    &next,
                    &Changes {
                        servers: Some(tuned.clone()),
                        ..Default::default()
                    }
                )
                .unwrap_err()
                .contains("Strata folder"),
                "{bad}"
            );
        }
        tuned[0].folder = Some("D:/Strata/current".into());
        tuned[0].preset = Some("-danger".into());
        assert!(apply_changes(
            &next,
            &Changes {
                servers: Some(tuned.clone()),
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("cannot start"));
        tuned[0].preset = Some("Fast".into());
        assert!(apply_changes(
            &next,
            &Changes {
                servers: Some(tuned.clone()),
                ..Default::default()
            }
        )
        .is_ok());

        // A server's own working-chat cap saves, and a value out of range is refused whole.
        tuned[0].chat_cap = Some(0);
        tuned[1].chat_cap = Some(5);
        let capped = apply_changes(
            &next,
            &Changes {
                servers: Some(tuned.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            (capped.servers[0].chat_cap, capped.servers[1].chat_cap),
            (Some(0), Some(5)),
            "0 switches the cap off; 5 caps the server at five chats"
        );
        tuned[0].chat_cap = Some(MAX_CHAT_CAP + 1);
        assert!(apply_changes(
            &next,
            &Changes {
                servers: Some(tuned.clone()),
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("working-chat cap"));

        for (changes, why) in [
            (
                Changes {
                    ollama_context: Some(100),
                    ..Default::default()
                },
                "8192",
            ),
            (
                Changes {
                    keep_alive_minutes: Some(0),
                    ..Default::default()
                },
                "keep-alive",
            ),
            (
                Changes {
                    strata_need_gb: Some(999),
                    ..Default::default()
                },
                "Strata",
            ),
            (
                Changes {
                    speech_reserve_gb: Some(25),
                    ..Default::default()
                },
                "kept for speech",
            ),
            (
                Changes {
                    restart_task: Some("Model \"Restart\"".into()),
                    ..Default::default()
                },
                "restart task",
            ),
            (
                Changes {
                    restart_task: Some("x".repeat(MAX_TASK + 1)),
                    ..Default::default()
                },
                "restart task",
            ),
            (
                Changes {
                    pause_file: Some("models\\paused.flag".into()),
                    ..Default::default()
                },
                "full path",
            ),
            (
                Changes {
                    games: Some((0..21).map(|i| format!("game{i}.exe")).collect()),
                    ..Default::default()
                },
                "At most 20",
            ),
            (
                Changes {
                    games: Some(vec!["C:\\Games\\somegame.exe".into()]),
                    ..Default::default()
                },
                "without a folder",
            ),
            (
                Changes {
                    game_lift_minutes: Some(0),
                    ..Default::default()
                },
                "after a game closes",
            ),
            (
                Changes {
                    game_lift_minutes: Some(61),
                    ..Default::default()
                },
                "after a game closes",
            ),
            (
                Changes {
                    comfort: Some(BTreeMap::from([("local/ollama/qwen".to_owned(), 999u64)])),
                    ..Default::default()
                },
                "works well up to must be a whole number",
            ),
            (
                Changes {
                    comfort: Some(BTreeMap::from([("qwen".to_owned(), 20_000u64)])),
                    ..Default::default()
                },
                "not a local model",
            ),
            (
                Changes {
                    step_up: Some(BTreeMap::from([(
                        "local/ollama/qwen".to_owned(),
                        "local/ollama/qwen".to_owned(),
                    )])),
                    ..Default::default()
                },
                "in place of itself",
            ),
            (
                Changes {
                    step_up: Some(BTreeMap::from([(
                        "local/ollama/qwen".to_owned(),
                        "flash-next".to_owned(),
                    )])),
                    ..Default::default()
                },
                "must be a local model id",
            ),
        ] {
            let e = apply_changes(&cur, &changes).unwrap_err();
            assert!(e.contains(why), "{e}");
        }
        // A good save: `.exe` is added, repeats in any case and blank lines go, empty text clears.
        let set = apply_changes(
            &cur,
            &Changes {
                games: Some(vec![
                    " somegame ".into(),
                    "SOMEGAME.exe".into(),
                    "".into(),
                    "other.exe".into(),
                ]),
                game_lift_minutes: Some(60),
                restart_task: Some(" Model Restart ".into()),
                pause_file: Some("D:\\models\\paused.flag".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(set.games, ["somegame.exe", "other.exe"]);
        assert_eq!(
            (
                set.game_lift_minutes,
                set.restart_task.as_deref(),
                set.pause_file.as_deref()
            ),
            (60, Some("Model Restart"), Some("D:\\models\\paused.flag"))
        );
        let cleared = apply_changes(
            &set,
            &Changes {
                games: Some(Vec::new()),
                restart_task: Some(" ".into()),
                pause_file: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            (
                cleared.games.len(),
                cleared.restart_task,
                cleared.pause_file
            ),
            (0, None, None)
        );
        // A per-model fit saves like a name does: it sets those keys and leaves the others,
        // 0 clears a size and empty text clears a suggestion.
        let fitted = apply_changes(
            &cur,
            &Changes {
                comfort: Some(BTreeMap::from([(
                    "local/strata/qwen".to_owned(),
                    16_000u64,
                )])),
                step_up: Some(BTreeMap::from([(
                    "local/strata/qwen".to_owned(),
                    "local/strata/big".to_owned(),
                )])),
                ceilings: Some(BTreeMap::from([(
                    "local/strata/qwen".to_owned(),
                    1_048_576u64,
                )])),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            (
                fitted.comfort.get("local/strata/qwen").copied(),
                fitted.step_up.get("local/strata/qwen").cloned(),
                fitted.ceilings.get("local/strata/qwen").copied()
            ),
            (
                Some(16_000),
                Some("local/strata/big".to_owned()),
                Some(1_048_576)
            )
        );
        assert!(
            apply_changes(
                &fitted,
                &Changes {
                    ceilings: Some(BTreeMap::from([("local/strata/qwen".to_owned(), 512u64)])),
                    ..Default::default()
                },
            )
            .is_err(),
            "a largest context below the range is refused"
        );
        let fit_off = apply_changes(
            &fitted,
            &Changes {
                comfort: Some(BTreeMap::from([("local/strata/qwen".to_owned(), 0u64)])),
                step_up: Some(BTreeMap::from([(
                    "local/strata/qwen".to_owned(),
                    " ".to_owned(),
                )])),
                ceilings: Some(BTreeMap::from([("local/strata/qwen".to_owned(), 0u64)])),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            fitted.comfort.len() == 1
                && fit_off.comfort.is_empty()
                && fit_off.step_up.is_empty()
                && fit_off.ceilings.is_empty(),
            "0 and empty text clear"
        );
        let mut bad = servers.clone();
        bad[2].base_url = "http://example.com:1".into();
        assert!(apply_changes(
            &cur,
            &Changes {
                servers: Some(bad),
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("Server 3"));
        let mut swapped = servers.clone();
        swapped[0].kind = LocalServerKind::Ollama;
        assert!(apply_changes(
            &cur,
            &Changes {
                servers: Some(swapped),
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("can't change"));
        let mut twice = servers.clone();
        twice[2].id = Some("strata".into());
        assert!(apply_changes(
            &cur,
            &Changes {
                servers: Some(twice),
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("twice"));

        // llama.cpp servers: the launch fields save trimmed, a Strata folder is never kept for
        // one, and a bad program, model file, option or memory figure is refused by name.
        let llama = |f: &dyn Fn(&mut ServerInput)| {
            let mut e = input("Llama", LocalServerKind::Llamacpp, "http://127.0.0.1:8080");
            e.program = Some(" C:/llama/llama-server.exe ".into());
            e.model_file = Some("C:/models/example-30b-q4_k_m.gguf".into());
            f(&mut e);
            let mut list = servers.clone();
            list.push(e);
            apply_changes(
                &cur,
                &Changes {
                    servers: Some(list),
                    ..Default::default()
                },
            )
        };
        let good = llama(&|e| {
            e.draft_file = Some("C:/models/a.gguf".into());
            e.args = Some(" LLAMA_ARG_THINK_BUDGET=0 -ngl 999 -c 131072 ".into());
            e.need_gb = Some(24);
            e.folder = Some("D:/Strata".into());
        })
        .unwrap();
        let saved = &good.servers[3];
        assert_eq!(
            (
                saved.id.as_str(),
                saved.kind,
                saved.program.as_deref(),
                saved.args.as_deref(),
                saved.need_gb,
                saved.folder.as_deref()
            ),
            (
                "llama",
                LocalServerKind::Llamacpp,
                Some("C:/llama/llama-server.exe"),
                Some("LLAMA_ARG_THINK_BUDGET=0 -ngl 999 -c 131072"),
                Some(24),
                None
            )
        );
        // With no program it is a server Helm only talks to.
        let attach = llama(&|e| {
            e.program = None;
            e.model_file = None;
        })
        .unwrap();
        assert_eq!(attach.servers[3].program, None);
        for (change, want) in [
            (
                Box::new(|e: &mut ServerInput| e.program = Some("C:/llama/start.cmd".into()))
                    as Box<dyn Fn(&mut ServerInput)>,
                "the program",
            ),
            (
                Box::new(|e: &mut ServerInput| e.program = Some("llama-server.exe".into())),
                "the program",
            ),
            (
                Box::new(|e: &mut ServerInput| e.model_file = Some("C:/models/a.bin".into())),
                "the model file",
            ),
            (
                Box::new(|e: &mut ServerInput| e.model_file = None),
                "needs its model file",
            ),
            (
                Box::new(|e: &mut ServerInput| e.draft_file = Some("models/d.gguf".into())),
                "draft model file",
            ),
            (
                Box::new(|e: &mut ServerInput| e.args = Some("-ngl 99 --port 9".into())),
                "--port",
            ),
            (
                Box::new(|e: &mut ServerInput| e.args = Some("-hf user/repo".into())),
                "-hf",
            ),
            (
                Box::new(|e: &mut ServerInput| e.args = Some("LLAMA_ARG_PORT=9".into())),
                "LLAMA_ARG_PORT",
            ),
            (
                Box::new(|e: &mut ServerInput| e.need_gb = Some(0)),
                "memory it needs",
            ),
            // A picture chat stores `image` where a local chat keeps its server's id.
            (
                Box::new(|e: &mut ServerInput| e.id = Some("image".into())),
                "kept for the picture models",
            ),
        ] {
            let err = llama(&*change).unwrap_err();
            assert!(
                err.starts_with("Server 4: ") && err.contains(want),
                "{want}: {err}"
            );
        }
        // A saved llama.cpp server keeps its kind like any other.
        let mut moved: Vec<ServerInput> =
            good.servers.iter().map(ServerInput::from_server).collect();
        moved[3].kind = LocalServerKind::Strata;
        assert!(apply_changes(
            &good,
            &Changes {
                servers: Some(moved),
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("can't change"));
        // Read back leniently: the launch fields of a llama.cpp row, each on its own; another
        // kind keeps none of them.
        let back = read_lenient(&json!({"servers": [
            {"id": "llama", "name": "Llama", "kind": "llamacpp", "baseUrl": "http://127.0.0.1:8080",
             "program": "C:/llama/llama-server.exe", "modelFile": "C:/models/a.gguf",
             "args": "--port 1", "needGb": 999},
            {"id": "s", "name": "S", "kind": "strata", "baseUrl": "http://127.0.0.1:1",
             "program": "C:/llama/llama-server.exe", "needGb": 10},
        ]}));
        assert_eq!(
            (
                back.servers[0].program.as_deref(),
                back.servers[0].model_file.as_deref(),
                back.servers[0].args.as_deref(),
                back.servers[0].need_gb,
                back.servers[0].base_url.as_str()
            ),
            (
                Some("C:/llama/llama-server.exe"),
                Some("C:/models/a.gguf"),
                None,
                None,
                "http://127.0.0.1:8080"
            )
        );
        assert_eq!(
            (back.servers[1].program.as_deref(), back.servers[1].need_gb),
            (None, None)
        );
    }

    #[test]
    fn the_record_round_trips_through_its_table() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = helm_core::db::MigrationRegistry::new();
        reg.initializer("local-models", init);
        let db = helm_core::db::Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap();
        assert_eq!(db.snapshot(load).unwrap(), LocalSettings::default());

        // The one-time move: a Strata entry with the id `glimmer` becomes a llama.cpp server,
        // keeping everything but its Strata folder and preset; another Strata is untouched, and a
        // second run (or a record with no such entry, or none at all) changes nothing.
        db.write(move_glimmer_to_llamacpp).unwrap();
        assert_eq!(
            db.snapshot(load).unwrap(),
            LocalSettings::default(),
            "no record: none made"
        );
        let stored = json!({
            "servers": [
                {"id": "strata", "name": "Strata", "kind": "strata", "baseUrl": "http://127.0.0.1:18731", "folder": "D:/Strata"},
                {"id": "glimmer", "name": "Glimmer", "kind": "strata", "baseUrl": "http://127.0.0.1:8090",
                 "enabled": false, "autoStart": true, "model": "example-30b", "chatCap": 2,
                 "folder": "D:/Strata", "preset": "Solo"}
            ],
            "ollamaContext": 32768
        });
        db.write(|tx| {
            tx.execute(
                "INSERT INTO local_model_settings (id, value) VALUES (1, ?1)",
                [stored.to_string()],
            )
            .map(drop)
        })
        .unwrap();
        for _ in 0..2 {
            db.write(move_glimmer_to_llamacpp).unwrap();
            let got = db.snapshot(load).unwrap();
            assert_eq!(got.servers.len(), 2);
            assert_eq!(
                (got.servers[0].kind, got.servers[0].folder.as_deref()),
                (LocalServerKind::Strata, Some("D:/Strata")),
                "the other Strata is untouched"
            );
            let g = &got.servers[1];
            assert_eq!(
                (
                    g.id.as_str(),
                    g.name.as_str(),
                    g.kind,
                    g.base_url.as_str(),
                    g.enabled,
                    g.auto_start,
                    g.model.as_deref(),
                    g.chat_cap,
                    g.folder.as_deref(),
                    g.preset.as_deref(),
                    g.program.as_deref()
                ),
                (
                    "glimmer",
                    "Glimmer",
                    LocalServerKind::Llamacpp,
                    "http://127.0.0.1:8090",
                    false,
                    true,
                    Some("example-30b"),
                    Some(2),
                    None,
                    None,
                    None
                )
            );
            assert_eq!(got.ollama_context, 32_768, "the rest of the record stays");
        }
        db.write(|tx| tx.execute("DELETE FROM local_model_settings", []).map(drop))
            .unwrap();
        let mut s = LocalSettings {
            ollama_context: 32_768,
            ..Default::default()
        };
        s.servers[1].enabled = false;
        s.comfort.insert("local/ollama/qwen".to_owned(), 20_000);
        s.step_up.insert(
            "local/ollama/qwen".to_owned(),
            "local/strata/big".to_owned(),
        );
        s.hidden = vec!["nomic-embed-text".to_owned()];
        s.source_models.telegram = vec![
            SourceEntry {
                model: "local/strata/big".to_owned(),
                effort: Some("high".to_owned()),
            },
            SourceEntry {
                model: "local/ollama/qwen".to_owned(),
                effort: None,
            },
        ];
        db.write(|tx| store(tx, &s)).unwrap();
        assert_eq!(db.snapshot(load).unwrap(), s);

        // The hide list and the scripts: a record from before they existed gets an empty list and
        // no scripts; bad names and scripts drop.
        let one = |before: &str, after: &str| ModelScripts {
            before: before.to_owned(),
            after: after.to_owned(),
        };
        for (stored, hidden, scripts) in [
            (json!({}), vec![], BTreeMap::new()),
            (json!({"scripts": {}}), vec![], BTreeMap::new()),
            (
                json!({"hidden": ["Nomic-Embed-Text", " nomic-embed-text:latest ", "", "a\nb", 5, "llama3"]}),
                vec!["Nomic-Embed-Text", "llama3"],
                BTreeMap::new(),
            ),
            (
                json!({"scripts": {
                    "local/ollama/a": {"before": "line one\nline two\t", "after": ""},
                    "local/ollama/empty": {"before": " ", "after": ""},
                    "local/ollama/ctl": {"before": "bad\u{7}bell"},
                    "local/ollama/long": {"after": "x".repeat(MAX_SCRIPT + 1)},
                    "not-a-model": {"before": "x"},
                }}),
                vec![],
                BTreeMap::from([("local/ollama/a".to_owned(), one("line one\nline two\t", ""))]),
            ),
        ] {
            let got = read_lenient(&stored);
            assert_eq!(got.hidden, hidden, "{stored}");
            assert_eq!(got.scripts, scripts, "{stored}");
        }
        // Saves are strict: the hide list is replaced whole, scripts merge by model and two empty
        // ones clear a model's.
        let named = |hidden: &[&str]| Changes {
            hidden: Some(hidden.iter().map(|h| (*h).to_owned()).collect()),
            ..Default::default()
        };
        let got = apply_changes(&s, &named(&[" a ", "A", "b:latest", "B"])).unwrap();
        assert_eq!(got.hidden, ["a", "b:latest"]);
        assert!(apply_changes(&s, &named(&["a\nb"])).is_err());
        let many = Changes {
            hidden: Some((0..=MAX_HIDDEN).map(|i| format!("m{i}")).collect()),
            ..Default::default()
        };
        assert!(apply_changes(&s, &many).is_err());
        // The per-source model lists: a record from before them reads empty; the old routine list
        // migrates into the automatic sources (with no effort) and leaves the app list empty.
        // Reads drop what is not a model id, repeats and anything past the cap, take a bare string
        // or a {model, effort} entry, and drop an entry whose effort is not one of the five. Saves
        // replace the whole set, trim and drop repeats, and refuse a malformed id, an unknown
        // effort, a server that is not set up or a fifth model, each naming the source.
        assert!(read_lenient(&json!({})).source_models.is_empty());
        let migrated = read_lenient(&json!({"routine": ["local/a/x", "opus", "local/b/y:latest"]}));
        assert!(migrated.source_models.app.is_empty());
        let want_auto = [
            SourceEntry {
                model: "local/a/x".to_owned(),
                effort: None,
            },
            SourceEntry {
                model: "local/b/y:latest".to_owned(),
                effort: None,
            },
        ];
        assert_eq!(migrated.source_models.telegram, want_auto);
        assert_eq!(migrated.source_models.speakers, want_auto);
        assert_eq!(migrated.source_models.voice, want_auto);
        assert_eq!(migrated.source_models.schedules, want_auto);
        let read = read_lenient(&json!({"sourceModels": {
            "app": [
                "opus",
                {"model": " local/strata/a ", "effort": "high"},
                {"model": "local/strata/a"},
                {"model": "local/strata/b", "effort": "loud"},
                5,
                {"model": "local/a/1"},
                {"model": "local/a/2"},
                {"model": "local/a/3"},
                {"model": "local/a/4"},
                {"model": "local/a/5"},
            ],
            "telegram": [{"model": "image/ming"}, {"model": "openrouter/z-ai/glm-5"}, {"model": "local/ollama/b", "effort": "max"}],
        }}));
        assert_eq!(
            read.source_models.app,
            [
                SourceEntry {
                    model: "opus".to_owned(),
                    effort: None
                },
                SourceEntry {
                    model: "local/strata/a".to_owned(),
                    effort: Some("high".to_owned())
                },
                SourceEntry {
                    model: "local/a/1".to_owned(),
                    effort: None
                },
                SourceEntry {
                    model: "local/a/2".to_owned(),
                    effort: None
                },
            ]
        );
        assert_eq!(
            read.source_models.telegram,
            [SourceEntry {
                model: "local/ollama/b".to_owned(),
                effort: Some("max".to_owned())
            },]
        );
        let sm = |app: Vec<SourceEntry>| Changes {
            source_models: Some(SourceModels {
                app,
                ..Default::default()
            }),
            ..Default::default()
        };
        let got = apply_changes(
            &s,
            &sm(vec![
                SourceEntry {
                    model: " local/strata/a ".into(),
                    effort: None,
                },
                SourceEntry {
                    model: "local/strata/a".into(),
                    effort: None,
                },
                SourceEntry {
                    model: "opus".into(),
                    effort: Some("high".into()),
                },
            ]),
        )
        .unwrap();
        assert_eq!(
            got.source_models.app,
            [
                SourceEntry {
                    model: "local/strata/a".to_owned(),
                    effort: None
                },
                SourceEntry {
                    model: "opus".to_owned(),
                    effort: Some("high".to_owned())
                },
            ]
        );
        assert!(got.source_models.telegram.is_empty());
        for (bad, why) in [
            (
                SourceEntry {
                    model: "local/strata".into(),
                    effort: None,
                },
                "must be a Claude model id",
            ),
            (
                SourceEntry {
                    model: "openrouter/z-ai/glm-5".into(),
                    effort: None,
                },
                "pay-as-you-go",
            ),
            (
                SourceEntry {
                    model: "local/gone/x".into(),
                    effort: None,
                },
                "no local model server \"gone\"",
            ),
            (
                SourceEntry {
                    model: "opus".into(),
                    effort: Some("loud".into()),
                },
                "effort listed for app",
            ),
        ] {
            let e = apply_changes(&s, &sm(vec![bad.clone()])).unwrap_err();
            assert!(e.contains("app") && e.contains(why), "{bad:?}: {e}");
        }
        let five = (1..=5)
            .map(|i| SourceEntry {
                model: format!("local/strata/{i}"),
                effort: None,
            })
            .collect();
        let e = apply_changes(&s, &sm(five)).unwrap_err();
        assert!(e.contains("At most 4") && e.contains("app"), "{e}");
        let with = |id: &str, before: &str, after: &str| Changes {
            scripts: Some(BTreeMap::from([(id.to_owned(), one(before, after))])),
            ..Default::default()
        };
        let got = apply_changes(&s, &with("local/ollama/x", "go", "")).unwrap();
        assert_eq!(got.scripts["local/ollama/x"], one("go", ""));
        let got = apply_changes(&got, &with("local/ollama/x", "", " ")).unwrap();
        assert!(!got.scripts.contains_key("local/ollama/x"));
        for bad in [
            with("not-a-model", "x", ""),
            with("local/ollama/x", &"x".repeat(MAX_SCRIPT + 1), ""),
            with("local/ollama/x", "bell\u{7}", ""),
        ] {
            assert!(apply_changes(&s, &bad).is_err());
        }
        assert!(LocalSettings {
            hidden: vec!["QWEN3.5:4b".into()],
            ..Default::default()
        }
        .hides("local/ollama/qwen3.5:4b:latest", "qwen3.5:4b:latest", "x"));
    }
}
