//! The image generation settings: one record in the crate's own table, read leniently (an odd or
//! missing field is its default, so a damaged row never stops Helm) and written strictly (every
//! value is checked, and a wrong one is a sentence that says what is allowed).
//!
//! ```text
//! { enabled, baseUrl, outputFolder, needGb, freeAfter, defaultModel,
//!   models: [{id, name, bestFor, workflow, editWorkflow?, steps?}], program, args }
//! ```

use helm_platform::private::PrivateRoots;
use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// The id of the built-in Ming-Image model, the only one with no workflow file.
pub const BUILTIN_ID: &str = "ming";
pub const BUILTIN_NAME: &str = "Ming-Image 0.2";
pub const BUILTIN_BEST_FOR: &str = "Makes pictures from a description";
/// What a stored model with no line of its own reads as; a save must write one.
pub const FALLBACK_BEST_FOR: &str = "Makes pictures";
/// Where ComfyUI listens when started with its usual arguments.
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8188";
/// A working guess at what Ming needs in graphics memory: a measurement of the model at full
/// precision on a 32 GB card left room for it at 28; the user tunes it.
pub const DEFAULT_NEED_GB: u32 = 28;
pub const MAX_NEED_GB: u32 = 48;
pub const MAX_MODELS: usize = 8;
pub const MAX_STEPS: u32 = 60;
const MAX_NAME: usize = 40;
const MAX_BEST_FOR: usize = 80;
const MAX_ID: usize = 32;
const MAX_PATH: usize = 1_024;
pub const MAX_ARGS: usize = 1_000;

const FIELDS: [&str; 9] = [
    "enabled",
    "baseUrl",
    "outputFolder",
    "needGb",
    "freeAfter",
    "defaultModel",
    "models",
    "program",
    "args",
];

/// One image model: a ComfyUI workflow with a name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    pub name: String,
    /// One line saying what the model is best for: the picker's subtitle.
    #[serde(default)]
    pub best_for: String,
    /// The workflow file (a ComfyUI API export); empty for the built-in Ming graph.
    pub workflow: String,
    /// The workflow that starts from a picture (with an `{{image}}` placeholder), used when a
    /// round builds on an earlier picture or one the person attached. Empty: the built-in Ming
    /// model uses its own; any other model has none, and a round that builds on a picture reuses
    /// its words and seed instead.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub edit_workflow: String,
    /// The default number of steps; absent leaves the workflow's own count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub enabled: bool,
    pub base_url: String,
    /// Empty: the default folder, [`default_output_folder`].
    pub output_folder: String,
    /// Graphics memory a picture needs, in GB; 0 skips the check.
    pub need_gb: u32,
    /// Ask ComfyUI to unload its models after each call, so the card is free again.
    pub free_after: bool,
    pub default_model: String,
    pub models: Vec<Model>,
    /// The full path of the program that runs ComfyUI's server, which Helm starts itself when a
    /// picture chat needs it and ComfyUI does not answer. Empty: Helm never starts it.
    pub program: String,
    /// The words the program is started with, on one line, passed as given. Empty: none.
    pub args: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: DEFAULT_BASE_URL.to_owned(),
            output_folder: String::new(),
            need_gb: DEFAULT_NEED_GB,
            free_after: true,
            default_model: BUILTIN_ID.to_owned(),
            models: vec![builtin_model()],
            program: String::new(),
            args: String::new(),
        }
    }
}

pub fn builtin_model() -> Model {
    Model {
        id: BUILTIN_ID.to_owned(),
        name: BUILTIN_NAME.to_owned(),
        best_for: BUILTIN_BEST_FOR.to_owned(),
        workflow: String::new(),
        edit_workflow: String::new(),
        steps: Some(12),
    }
}

impl Settings {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("settings serialise")
    }

    /// The model named by id or by name (case-insensitive), or the default one for `None`.
    pub fn model(&self, wanted: Option<&str>) -> Result<&Model, String> {
        let wanted = wanted.map(str::trim).filter(|w| !w.is_empty());
        let key = wanted.unwrap_or(&self.default_model);
        self.models
            .iter()
            .find(|m| m.id == key || m.name.eq_ignore_ascii_case(key))
            .ok_or_else(|| {
                let names: Vec<String> = self
                    .models
                    .iter()
                    .map(|m| format!("{} ({})", m.id, m.name))
                    .collect();
                format!(
                    "There is no image model called {key}. The image models are: {}.",
                    names.join(", ")
                )
            })
    }

    /// The folder pictures are saved in.
    pub fn output_dir(&self) -> PathBuf {
        if self.output_folder.is_empty() {
            default_output_folder()
        } else {
            PathBuf::from(&self.output_folder)
        }
    }
}

/// `Pictures\Helm` in the user's home folder. The plain home path, not the Pictures known folder:
/// that one is often moved into a synced folder, where Helm does not read pictures back.
pub fn default_output_folder() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    home.join("Pictures").join("Helm")
}

/// The folders pictures may never be saved in: Helm's own profile folders.
pub fn private_roots(extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = extra.to_vec();
    if let Ok(d) = helm_core::profile::default_profile_dir() {
        roots.push(d);
    }
    roots
}

// ---- storage ----------------------------------------------------------------------------------

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS image_gen_settings (
             id     INTEGER PRIMARY KEY CHECK (id = 1),
             value  TEXT NOT NULL
         );",
    )
}

pub fn load(tx: &Transaction<'_>) -> Settings {
    let raw: Option<String> = tx
        .query_row(
            "SELECT value FROM image_gen_settings WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    lenient(
        &raw.and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null),
    )
}

pub fn save(tx: &Transaction<'_>, s: &Settings) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO image_gen_settings (id, value) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET value = excluded.value",
        [s.to_json().to_string()],
    )?;
    Ok(())
}

/// Every field that reads well is kept; the rest are their defaults. The address and the model
/// list keep their own rules, so a damaged row can never point Helm off this machine.
pub fn lenient(v: &Value) -> Settings {
    let mut s = Settings::default();
    if let Some(b) = v["enabled"].as_bool() {
        s.enabled = b;
    }
    if let Some(u) = v["baseUrl"].as_str().and_then(|u| check_base_url(u).ok()) {
        s.base_url = u;
    }
    if let Some(f) = v["outputFolder"].as_str() {
        s.output_folder = f.to_owned();
    }
    if let Some(n) = v["needGb"]
        .as_u64()
        .filter(|n| *n <= u64::from(MAX_NEED_GB))
    {
        s.need_gb = n as u32;
    }
    if let Some(b) = v["freeAfter"].as_bool() {
        s.free_after = b;
    }
    if let Ok(models) = check_models(&v["models"], false) {
        s.models = models;
    }
    if let Some(d) = v["defaultModel"].as_str() {
        if s.models.iter().any(|m| m.id == d) {
            s.default_model = d.to_owned();
        }
    }
    if !s.models.iter().any(|m| m.id == s.default_model) {
        s.default_model = s.models[0].id.clone();
    }
    if let Some(p) = v["program"].as_str().and_then(|p| check_program(p).ok()) {
        s.program = p;
    }
    if let Some(a) = v["args"].as_str().and_then(|a| check_args(a).ok()) {
        s.args = a;
    }
    s
}

// ---- the strict write -------------------------------------------------------------------------

/// Merge `patch` (only the fields to change, or null for the defaults) into `current` and check
/// the result. The folder rule refuses anything inside `private`.
pub fn apply_patch(
    current: &Settings,
    patch: &Value,
    private: &[PathBuf],
) -> Result<Settings, String> {
    let merged = match patch {
        Value::Null => return Ok(Settings::default()),
        Value::Object(p) => {
            let mut m = current.to_json();
            if let Some(o) = m.as_object_mut() {
                o.extend(p.clone());
            }
            m
        }
        _ => {
            return Err(
                "imageGeneration is an object with only the fields to change, or null.".to_owned(),
            )
        }
    };
    parse_strict(&merged, private)
}

/// A whole record, checked. Fields left out take their defaults.
pub fn parse_strict(v: &Value, private: &[PathBuf]) -> Result<Settings, String> {
    let o: &Map<String, Value> = v
        .as_object()
        .ok_or("The image generation settings are an object.")?;
    if let Some(k) = o.keys().find(|k| !FIELDS.contains(&k.as_str())) {
        return Err(format!(
            "There is no image generation setting called {k}. The settings are: {}.",
            FIELDS.join(", ")
        ));
    }
    let d = Settings::default();
    let flag = |k: &str, dflt: bool| match o.get(k) {
        None | Some(Value::Null) => Ok(dflt),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("{k} is true or false.")),
    };
    let enabled = flag("enabled", d.enabled)?;
    let free_after = flag("freeAfter", d.free_after)?;
    let base_url = match o.get("baseUrl") {
        None | Some(Value::Null) => d.base_url,
        Some(Value::String(u)) => check_base_url(u)?,
        Some(_) => return Err("baseUrl is text: ComfyUI's address.".to_owned()),
    };
    let output_folder = match o.get("outputFolder") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(f)) => check_folder(f, private)?,
        Some(_) => return Err("outputFolder is text: a folder path, or empty.".to_owned()),
    };
    let need_gb = match o.get("needGb") {
        None | Some(Value::Null) => d.need_gb,
        Some(n) => n
            .as_u64()
            .filter(|n| *n <= u64::from(MAX_NEED_GB))
            .map(|n| n as u32)
            .ok_or_else(|| {
                format!(
                    "needGb is a whole number of GB from 0 to {MAX_NEED_GB}; 0 skips the check."
                )
            })?,
    };
    let models = match o.get("models") {
        None | Some(Value::Null) => d.models,
        Some(m) => check_models(m, true)?,
    };
    let default_model = match o.get("defaultModel") {
        None | Some(Value::Null) => models[0].id.clone(),
        Some(Value::String(id)) if models.iter().any(|m| &m.id == id) => id.clone(),
        Some(_) => {
            let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
            return Err(format!(
                "defaultModel must be the id of a listed model: {}.",
                ids.join(", ")
            ));
        }
    };
    let program = match o.get("program") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(p)) => check_program(p)?,
        Some(_) => {
            return Err("program is text: the full path of ComfyUI's program, or empty.".to_owned())
        }
    };
    let args = match o.get("args") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(a)) => check_args(a)?,
        Some(_) => {
            return Err(
                "args is text: the words ComfyUI's program starts with, on one line.".to_owned(),
            )
        }
    };
    Ok(Settings {
        enabled,
        base_url,
        output_folder,
        need_gb,
        free_after,
        default_model,
        models,
        program,
        args,
    })
}

// ---- the program Helm may start ---------------------------------------------------------------

/// The program as stored (trimmed; empty for none), or why it is refused. The same rule as a
/// llama.cpp server's program: a full path to a real program on this machine, never a command
/// file or script (those would run through a shell), and on Windows an `.exe`.
pub fn check_program(raw: &str) -> Result<String, String> {
    let p = raw.trim();
    if p.is_empty() {
        return Ok(String::new());
    }
    if helm_localmodels::settings::program_ok(p) {
        return Ok(p.to_owned());
    }
    Err(if cfg!(windows) {
        "program must be a full path to ComfyUI's .exe on this machine, like C:\\ComfyUI\\python_embeded\\python.exe (not a .cmd, .bat or script), or empty.".to_owned()
    } else {
        "program must be a full path to ComfyUI's program on this machine (not a script), or empty."
            .to_owned()
    })
}

/// The start-up words as stored (trimmed), or why they are refused: one line, no hidden
/// characters, every double quote closed.
pub fn check_args(raw: &str) -> Result<String, String> {
    let a = raw.trim();
    if a.chars().count() > MAX_ARGS
        || a.chars()
            .any(|c| c.is_control() || helm_core::hidden::is_hidden_char(c))
    {
        return Err(format!(
            "args is one line of at most {MAX_ARGS} characters with no hidden ones."
        ));
    }
    helm_localmodels::llama::split_args(a).map_err(|e| format!("args: {e}."))?;
    Ok(a.to_owned())
}

/// The model list, checked. A save (`strict`) needs every model to say what it is best for; a
/// stored one that does not reads as a plain line, so an older record still loads.
fn check_models(v: &Value, strict: bool) -> Result<Vec<Model>, String> {
    let list = v
        .as_array()
        .ok_or("models is a list of {id, name, bestFor, workflow, editWorkflow?, steps?}.")?;
    if list.is_empty() || list.len() > MAX_MODELS {
        return Err(format!("models lists 1 to {MAX_MODELS} image models."));
    }
    let mut out: Vec<Model> = Vec::with_capacity(list.len());
    for (i, m) in list.iter().enumerate() {
        let which = format!("Image model {}", i + 1);
        let o = m.as_object().ok_or_else(|| {
            format!("{which} is an object: {{id, name, bestFor, workflow, editWorkflow?, steps?}}.")
        })?;
        if let Some(k) = o.keys().find(|k| {
            !["id", "name", "bestFor", "workflow", "editWorkflow", "steps"].contains(&k.as_str())
        }) {
            return Err(format!(
                "{which}: {k} is not a field (id, name, bestFor, workflow, editWorkflow, steps)."
            ));
        }
        let id = o.get("id").and_then(Value::as_str).unwrap_or("");
        if id.is_empty()
            || id.len() > MAX_ID
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(format!(
                "{which}: id is 1 to {MAX_ID} small letters, digits and dashes."
            ));
        }
        if out.iter().any(|m| m.id == id) {
            return Err(format!("{which}: the id {id} is used twice."));
        }
        let name = o.get("name").and_then(Value::as_str).unwrap_or("").trim();
        if name.is_empty()
            || name.chars().count() > MAX_NAME
            || name
                .chars()
                .any(|c| c.is_control() || helm_core::hidden::is_hidden_char(c))
        {
            return Err(format!(
                "{which}: name is 1 to {MAX_NAME} characters with no hidden ones."
            ));
        }
        let best_for = o
            .get("bestFor")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        // Settings saved before the line existed: the built-in model keeps its own line, any
        // other gets the plain one.
        let best_for = if best_for.is_empty() && !strict {
            if id == BUILTIN_ID {
                BUILTIN_BEST_FOR
            } else {
                FALLBACK_BEST_FOR
            }
        } else {
            best_for
        };
        if best_for.is_empty()
            || best_for.chars().count() > MAX_BEST_FOR
            || best_for
                .chars()
                .any(|c| c.is_control() || helm_core::hidden::is_hidden_char(c))
        {
            return Err(format!(
                "{which}: bestFor is one line, 1 to {MAX_BEST_FOR} characters, saying what the model is best for."
            ));
        }
        let workflow = o
            .get("workflow")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if id == BUILTIN_ID {
            if !workflow.is_empty() {
                return Err(format!(
                    "{which}: {BUILTIN_ID} is the built-in Ming-Image graph and takes no workflow file; give your own workflow another id."
                ));
            }
        } else {
            check_workflow_path(workflow).map_err(|e| format!("{which}: {e}"))?;
        }
        let edit_workflow = o
            .get("editWorkflow")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !edit_workflow.is_empty() {
            if id == BUILTIN_ID {
                return Err(format!(
                    "{which}: {BUILTIN_ID} is the built-in Ming-Image graph and has its own edit workflow; give your own workflow another id."
                ));
            }
            check_workflow_path(edit_workflow)
                .map_err(|e| format!("{which}: editWorkflow: {e}"))?;
        }
        let steps = match o.get("steps") {
            None | Some(Value::Null) => None,
            Some(s) => Some(
                s.as_u64()
                    .filter(|n| (1..=u64::from(MAX_STEPS)).contains(n))
                    .map(|n| n as u32)
                    .ok_or_else(|| {
                        format!("{which}: steps is a whole number from 1 to {MAX_STEPS}.")
                    })?,
            ),
        };
        out.push(Model {
            id: id.to_owned(),
            name: name.to_owned(),
            best_for: best_for.to_owned(),
            workflow: workflow.to_owned(),
            edit_workflow: edit_workflow.to_owned(),
            steps,
        });
    }
    Ok(out)
}

/// A custom model's workflow: a complete path to a `.json` file. The file itself is read when a
/// picture is made, so it can be edited without saving the settings again.
fn check_workflow_path(raw: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err(
            "workflow is the path of a ComfyUI workflow saved with \"Export (API)\".".into(),
        );
    }
    if raw.len() > MAX_PATH {
        return Err("workflow is too long a path.".into());
    }
    let path = helm_platform::pathgate::check(raw).map_err(|r| format!("workflow: {r}"))?;
    let json = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"));
    if !json {
        return Err("workflow must be a .json file (a ComfyUI API export).".into());
    }
    Ok(())
}

// ---- the address rule -------------------------------------------------------------------------

/// The address in its plain form (`http://127.0.0.1:8188`, no path), or why it is refused. Only
/// this machine: a prompt never leaves the PC, and nothing else is ever contacted.
pub fn check_base_url(raw: &str) -> Result<String, String> {
    let refuse = |why: &str| {
        Err(format!(
            "{why} ComfyUI's address must be http:// followed by 127.0.0.1, localhost or [::1], and a port, such as {DEFAULT_BASE_URL}."
        ))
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
        return refuse("That address has parts ComfyUI's does not.");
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

// ---- the folder rule --------------------------------------------------------------------------

/// The folder as stored (trimmed; empty for the default), or why it is refused. Pictures are read
/// back from it to show them in the chat, so it must pass the same rules: a complete local path,
/// no network share, no link or synced folder along the way, and not inside Helm's own data.
pub fn check_folder(raw: &str, private: &[PathBuf]) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    let path = helm_platform::pathgate::check(raw).map_err(|r| {
        format!("Helm cannot save pictures in that folder: {r} Give a complete folder path on this PC, or leave it empty for the default.")
    })?;
    if PrivateRoots::new(private).contains(&path) {
        return Err("That folder is inside Helm's own data; pick a folder of your own.".to_owned());
    }
    folder_has_no_links(&path)?;
    Ok(raw.to_owned())
}

/// The folder, or the nearest part of it that already exists, has no link or reparse point along
/// it. A folder that is not there yet is made when the first picture is saved.
pub fn folder_has_no_links(path: &Path) -> Result<(), String> {
    let mut at = Some(path);
    while let Some(p) = at {
        if std::fs::symlink_metadata(p).is_ok() {
            return helm_platform::fs::refuse_links_along(p).map_err(|_| {
                "That folder goes through a link or a synced folder (such as OneDrive), and Helm does not read pictures back from there. Pick a plain folder on this PC.".to_owned()
            });
        }
        at = p.parent();
    }
    Ok(())
}
