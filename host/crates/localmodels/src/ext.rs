//! The local-model settings chats may read and change through `app_get_settings` and
//! `app_update_settings`.
//!
//! | Key | Value |
//! |---|---|
//! | `localOllamaContext` | Ollama context window for Helm's variants, 8192 to 262144 tokens |
//! | `localKeepAliveMinutes` | how long Ollama keeps a model after a turn, 1 to 240 |
//! | `localServersEnabled` | `{serverId: true or false}`: which servers Helm uses |
//! | `localSpeechReserveGb` | graphics memory (GB, 0 to 24) also freed for speech-to-text when a model load has to unload others |
//! | `localToolsSetup` | `lean` or `full`: the tools a local chat is offered |
//! | `localCompareModel` | `opus`, `sonnet` or `haiku`: the Claude model local usage is priced against |
//! | `localGameLiftMinutes` | minutes after the last listed game closes before local models come back, 1 to 60 |
//! | `localGames` | the programs that unload local models while they run (a list of names like `game.exe`) |
//! | `localRestartTask` | the Windows scheduled task Helm ends while local models are unloaded and starts after |
//! | `localPauseFile` | the file Helm writes while local models are unloaded |
//! | `localHiddenModels` | names kept out of every model picker (a list: a model's name, its name in the app, or its id) |
//! | `localSourceModels` | the models each place a chat starts from (app, Telegram, speakers, voice, schedules) opens on, in order: the first one loaded, else the first installed (up to 4 `{model, effort?}` entries per source) |
//! | `localModelDetails` | what each model is called and how it is offered, by model id: `{name?, bestFor?, comfort?, stepUp?, ceiling?}`; only the fields sent change |
//! | `localModelScripts` | **needs approval:** a script per model, run before Helm's memory check and when a turn ends (`{modelId: {before, after}}`) |
//! | `localServers` | **needs approval:** the servers themselves: name, address, folder, preset, a llama.cpp server's program, model files and launch options (a list of records) |
//!
//! The first thirteen are changed by a chat itself: each is bounded and shows in "Changed by chats"
//! with Undo. `localServers` and `localModelScripts` are the two a chat stages
//! (`app_stage_settings`) for the user to approve: a server's start folder and preset (or a
//! llama.cpp server's program and launch options), and a model's script, make Helm start a
//! program. A server's key is a
//! secret and never passes through a chat: stage `credentials` for the local models page and the
//! user types it there.

use crate::settings::{self, Changes, CompareModel, LocalSettings, ToolsSetup};
use helm_hosttools::{SettingsExtension, StagedPart};
use helm_ipc::AppEvent;
use rusqlite::Transaction;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const CONTEXT: &str = "localOllamaContext";
pub const KEEP_ALIVE: &str = "localKeepAliveMinutes";
pub const ENABLED: &str = "localServersEnabled";
pub const SPEECH_RESERVE: &str = "localSpeechReserveGb";
pub const TOOLS: &str = "localToolsSetup";
pub const COMPARE: &str = "localCompareModel";
pub const GAME_LIFT: &str = "localGameLiftMinutes";
pub const GAMES: &str = "localGames";
pub const RESTART_TASK: &str = "localRestartTask";
pub const PAUSE_FILE: &str = "localPauseFile";
pub const SERVERS: &str = "localServers";
pub const HIDDEN: &str = "localHiddenModels";
pub const SOURCE_MODELS: &str = "localSourceModels";
pub const SCRIPTS: &str = "localModelScripts";
pub const DETAILS: &str = "localModelDetails";

const PAGE: &str = "Settings > Local models";

pub struct LocalKeys;

/// The extension to register as a [`helm_hosttools::SettingsExtensions`] entry.
pub fn extension() -> Arc<dyn SettingsExtension> {
    Arc::new(LocalKeys)
}

fn value_of(s: &LocalSettings, key: &str) -> Value {
    match key {
        CONTEXT => json!(s.ollama_context),
        KEEP_ALIVE => json!(s.keep_alive_minutes),
        ENABLED => Value::Object(settings::enabled_map(s)),
        SPEECH_RESERVE => json!(s.speech_reserve_gb),
        TOOLS => serde_json::to_value(s.tools).unwrap_or(Value::Null),
        GAME_LIFT => json!(s.game_lift_minutes),
        GAMES => json!(s.games),
        SERVERS => json!(s.servers),
        HIDDEN => json!(s.hidden),
        SOURCE_MODELS => json!(s.source_models),
        SCRIPTS => json!(s.scripts),
        DETAILS => details(s),
        // Empty text is "none".
        RESTART_TASK => json!(s.restart_task.clone().unwrap_or_default()),
        PAUSE_FILE => json!(s.pause_file.clone().unwrap_or_default()),
        _ => serde_json::to_value(s.compare_with).unwrap_or(Value::Null),
    }
}

/// What is set for each model, by model id: only the fields that hold something.
fn details(s: &LocalSettings) -> Value {
    let mut out: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut set = |id: &String, field: &str, v: Value| {
        out.entry(id.clone())
            .or_default()
            .insert(field.to_owned(), v);
    };
    for (id, v) in &s.aliases {
        set(id, "name", json!(v));
    }
    for (id, v) in &s.best_for {
        set(id, "bestFor", json!(v));
    }
    for (id, v) in &s.comfort {
        set(id, "comfort", json!(v));
    }
    for (id, v) in &s.step_up {
        set(id, "stepUp", json!(v));
    }
    for (id, v) in &s.ceilings {
        set(id, "ceiling", json!(v));
    }
    json!(out)
}

/// The change that clears every field of every model.
fn details_cleared(s: &LocalSettings) -> Changes {
    let text = |m: &BTreeMap<String, String>| {
        Some(m.keys().map(|id| (id.clone(), String::new())).collect())
    };
    let size = |m: &BTreeMap<String, u64>| Some(m.keys().map(|id| (id.clone(), 0)).collect());
    Changes {
        aliases: text(&s.aliases),
        best_for: text(&s.best_for),
        step_up: text(&s.step_up),
        comfort: size(&s.comfort),
        ceilings: size(&s.ceilings),
        ..Changes::default()
    }
}

/// Lay `{modelId: {field: value}}` over `c`. The values themselves are checked when the change is
/// applied, by the rules the Settings page saves with.
fn put_details(c: &mut Changes, value: &Value) -> Result<(), String> {
    const FIELDS: [&str; 5] = ["name", "bestFor", "comfort", "stepUp", "ceiling"];
    let shape = || {
        format!("{DETAILS} is an object of {{modelId: {{name?, bestFor?, comfort?, stepUp?, ceiling?}}}}, each model id as local/<server>/<model>.")
    };
    for (id, fields) in value.as_object().ok_or_else(shape)? {
        // A model set to null has every field cleared.
        let fields: Vec<(&str, &Value)> = match fields {
            Value::Null => FIELDS.iter().map(|f| (*f, &Value::Null)).collect(),
            other => other
                .as_object()
                .ok_or_else(shape)?
                .iter()
                .map(|(f, v)| (f.as_str(), v))
                .collect(),
        };
        for (field, v) in fields {
            let text = || match v {
                Value::Null => Ok(String::new()),
                Value::String(t) => Ok(t.clone()),
                _ => Err(format!("{DETAILS}: {field} is text, or empty to clear it.")),
            };
            let size = || match v {
                Value::Null => Ok(0),
                _ => v.as_u64().ok_or_else(|| {
                    format!("{DETAILS}: {field} is a whole number of tokens, or 0 to clear it.")
                }),
            };
            let texts = match field {
                "name" => &mut c.aliases,
                "bestFor" => &mut c.best_for,
                "stepUp" => &mut c.step_up,
                "comfort" | "ceiling" => {
                    let sizes = if field == "comfort" {
                        &mut c.comfort
                    } else {
                        &mut c.ceilings
                    };
                    sizes
                        .get_or_insert_with(BTreeMap::new)
                        .insert(id.clone(), size()?);
                    continue;
                }
                _ => {
                    return Err(format!(
                        "{DETAILS} has no field called {:?}: the fields are {}.",
                        field.chars().take(40).collect::<String>(),
                        FIELDS.join(", ")
                    ))
                }
            };
            texts
                .get_or_insert_with(BTreeMap::new)
                .insert(id.clone(), text()?);
        }
    }
    Ok(())
}

/// A chat's change to [`DETAILS`]: `null` clears everything, and a model must be on a server that
/// is set up (a misspelt one would store a line nothing ever shows) unless it is listed already.
fn details_change(cur: &LocalSettings, value: &Value) -> Result<Changes, String> {
    if value.is_null() {
        return Ok(details_cleared(cur));
    }
    let mut c = Changes::default();
    put_details(&mut c, value)?;
    let listed = details(cur);
    for id in value.as_object().into_iter().flat_map(Map::keys) {
        let known = helm_chats::local::split(id)
            .is_some_and(|(server, _)| cur.servers.iter().any(|s| s.id == server));
        if !known && listed.get(id).is_none() {
            let ids: Vec<&str> = cur.servers.iter().map(|s| s.id.as_str()).collect();
            return Err(format!(
                "{DETAILS}: {:?} is not a model on a server Helm knows. A model id is local/<server>/<model>, and the servers are {}.",
                id.chars().take(80).collect::<String>(),
                ids.join(", ")
            ));
        }
    }
    Ok(c)
}

fn default_of(key: &str) -> Value {
    let d = LocalSettings::default();
    if key == ENABLED {
        // Every server on; the map's keys are the servers there are.
        return Value::Null;
    }
    value_of(&d, key)
}

fn sql(e: rusqlite::Error) -> String {
    format!("The local model settings could not be read or saved: {e}")
}

/// The change a value for `key` stands for, checked against the current settings.
fn change(key: &str, cur: &LocalSettings, value: &Value) -> Result<Changes, String> {
    if key == DETAILS {
        return details_change(cur, value);
    }
    let v = if value.is_null() {
        if key == SCRIPTS {
            // Back to the default, which is no script at all: every script cleared.
            Value::Object(
                cur.scripts
                    .keys()
                    .map(|id| (id.clone(), json!({"before": "", "after": ""})))
                    .collect(),
            )
        } else if key == ENABLED {
            json!(settings::enabled_map(&LocalSettings {
                servers: cur
                    .servers
                    .iter()
                    .map(|s| settings::Server {
                        enabled: true,
                        ..s.clone()
                    })
                    .collect(),
                ..cur.clone()
            }))
        } else {
            default_of(key)
        }
    } else {
        value.clone()
    };
    let mut c = Changes::default();
    match key {
        CONTEXT => {
            c.ollama_context = Some(v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(
                || {
                    format!(
                        "{key} is a whole number of tokens from {} to {}.",
                        settings::MIN_CONTEXT,
                        settings::MAX_CONTEXT
                    )
                },
            )?)
        }
        KEEP_ALIVE => {
            c.keep_alive_minutes = Some(v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(
                || {
                    format!(
                        "{key} is a whole number of minutes from {} to {}.",
                        settings::MIN_KEEP_ALIVE,
                        settings::MAX_KEEP_ALIVE
                    )
                },
            )?)
        }
        SPEECH_RESERVE => {
            c.speech_reserve_gb = Some(v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(
                || {
                    format!(
                        "{key} is a whole number of GB from {} to {}.",
                        settings::MIN_SPEECH_RESERVE_GB,
                        settings::MAX_SPEECH_RESERVE_GB
                    )
                },
            )?)
        }
        TOOLS => {
            c.tools = Some(
                serde_json::from_value::<ToolsSetup>(v)
                    .map_err(|_| format!("{key} is \"lean\" or \"full\"."))?,
            )
        }
        GAME_LIFT => {
            c.game_lift_minutes = Some(v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(
                || {
                    format!(
                        "{key} is a whole number of minutes from {} to {}.",
                        settings::MIN_GAME_LIFT,
                        settings::MAX_GAME_LIFT
                    )
                },
            )?)
        }
        GAMES => {
            let list = v
                .as_array()
                .ok_or_else(|| format!("{key} is a list of program names like game.exe."))?;
            c.games = Some(
                list.iter()
                    .map(|g| {
                        g.as_str().map(str::to_owned).ok_or_else(|| {
                            format!("{key} is a list of program names like game.exe.")
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            );
        }
        RESTART_TASK | PAUSE_FILE => {
            let text = match &v {
                Value::Null => String::new(),
                Value::String(t) => t.clone(),
                _ => return Err(format!("{key} is text, or empty for none.")),
            };
            if key == RESTART_TASK {
                c.restart_task = Some(text);
            } else {
                c.pause_file = Some(text);
            }
        }
        HIDDEN => {
            let list = v
                .as_array()
                .ok_or_else(|| format!("{key} is a list of model names."))?;
            c.hidden = Some(
                list.iter()
                    .map(|g| {
                        g.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| format!("{key} is a list of model names."))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            );
        }
        SOURCE_MODELS => {
            // Only the sources sent change; the others keep their lists.
            let obj = v.as_object().ok_or_else(|| {
                format!("{key} is an object of {{app, telegram, speakers, voice, schedules}}, each a list of {{model, effort?}} entries.")
            })?;
            let mut sm = cur.source_models.clone();
            for (name, list) in obj {
                let slot = match name.as_str() {
                    "app" => &mut sm.app,
                    "telegram" => &mut sm.telegram,
                    "speakers" => &mut sm.speakers,
                    "voice" => &mut sm.voice,
                    "schedules" => &mut sm.schedules,
                    _ => {
                        return Err(format!(
                            "{key} has no source called {:?}: the sources are app, telegram, speakers, voice and schedules.",
                            name.chars().take(40).collect::<String>()
                        ))
                    }
                };
                *slot = serde_json::from_value(list.clone()).map_err(|e| {
                    format!("{key}.{name} is a list of {{model, effort?}} entries: {e}")
                })?;
            }
            c.source_models = Some(sm);
        }
        SCRIPTS => {
            let map: std::collections::BTreeMap<String, settings::ModelScripts> =
                serde_json::from_value(v).map_err(|e| {
                    format!("{key} is an object of {{modelId: {{before, after}}}}, each a script as text: {e}")
                })?;
            c.scripts = Some(map);
        }
        COMPARE => {
            c.compare_with = Some(
                serde_json::from_value::<CompareModel>(v)
                    .map_err(|_| format!("{key} is \"opus\", \"sonnet\" or \"haiku\"."))?,
            )
        }
        SERVERS => {
            let list: Vec<settings::ServerInput> = serde_json::from_value(v).map_err(|e| {
                format!("{key} is a list of servers {{id?, name, kind, baseUrl, enabled?, model?, autoStart?, folder?, preset?, chatCap?, program?, modelFile?, draftFile?, args?, needGb?}}: {e}")
            })?;
            c.servers = Some(list);
        }
        ENABLED => {
            let map = v
                .as_object()
                .ok_or_else(|| format!("{key} is an object of {{serverId: true or false}}."))?;
            let mut servers: Vec<settings::ServerInput> = Vec::new();
            for s in &cur.servers {
                let enabled = match map.get(&s.id) {
                    Some(Value::Bool(b)) => *b,
                    Some(_) => return Err(format!("{key}.{} is true or false.", s.id)),
                    None => s.enabled,
                };
                servers.push(settings::ServerInput {
                    enabled,
                    ..settings::ServerInput::from_server(s)
                });
            }
            if let Some(unknown) = map
                .keys()
                .find(|k| !cur.servers.iter().any(|s| &s.id == *k))
            {
                let ids: Vec<&str> = cur.servers.iter().map(|s| s.id.as_str()).collect();
                return Err(format!(
                    "{key}.{unknown}: there is no such server. The servers are {}. To add or change one, stage localServers with app_stage_settings (the user approves it).",
                    ids.join(", ")
                ));
            }
            c.servers = Some(servers);
        }
        _ => return Err(format!("{key} is not a local model setting.")),
    }
    Ok(c)
}

fn put(
    tx: &Transaction<'_>,
    key: &str,
    value: &Value,
) -> Result<(LocalSettings, LocalSettings), String> {
    let before = settings::load(tx).map_err(sql)?;
    let after = settings::apply_changes(&before, &change(key, &before, value)?)?;
    settings::store(tx, &after).map_err(sql)?;
    Ok((before, after))
}

impl SettingsExtension for LocalKeys {
    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        &[]
    }

    fn keys(&self) -> Vec<&'static str> {
        vec![
            CONTEXT,
            KEEP_ALIVE,
            ENABLED,
            SPEECH_RESERVE,
            TOOLS,
            COMPARE,
            GAME_LIFT,
            GAMES,
            RESTART_TASK,
            PAUSE_FILE,
            HIDDEN,
            SOURCE_MODELS,
            SCRIPTS,
            DETAILS,
            SERVERS,
        ]
    }

    fn describe(&self, key: &str) -> Option<Value> {
        let d = LocalSettings::default();
        match key {
            CONTEXT => Some(json!({
                "type": "integer",
                "min": settings::MIN_CONTEXT,
                "max": settings::MAX_CONTEXT,
                "default": d.ollama_context,
                "about": format!("{PAGE}, Ollama context size: the context window, in tokens, of the copy of an Ollama model Helm makes for its chats. It applies when a chat's worker next starts. Larger windows use more graphics memory. Nothing on Ollama itself changes."),
            })),
            KEEP_ALIVE => Some(json!({
                "type": "integer",
                "min": settings::MIN_KEEP_ALIVE,
                "max": settings::MAX_KEEP_ALIVE,
                "default": d.keep_alive_minutes,
                "about": format!("{PAGE}, Ollama keep-alive: minutes Ollama keeps a model loaded after a turn of a Helm chat. Other uses of Ollama keep its own timer."),
            })),
            ENABLED => Some(json!({
                "type": "object",
                "merge": true,
                "about": format!("{PAGE}: whether Helm uses each local model server, by server id (read it to see the ids). Send only the servers to change. A server that is off shows no models and refuses new turns. Adding, removing or re-addressing a server is localServers, which you stage with app_stage_settings; a server's key is typed by the user (stage credentials for the local models page)."),
                "valueType": "boolean",
                "default": "every server on",
            })),
            SPEECH_RESERVE => Some(json!({
                "type": "integer",
                "min": settings::MIN_SPEECH_RESERVE_GB,
                "max": settings::MAX_SPEECH_RESERVE_GB,
                "default": d.speech_reserve_gb,
                "about": format!("{PAGE} and Settings > Shell > Dictation, Keep GPU memory for speech: graphics memory, in GB, that Helm frees as well when it has to unload other local models to load one, so speech-to-text (dictation, and the voice line's transcription) still fits beside it. Speech-to-text never unloads a model, and this alone never does either. 0 keeps none. It applies to the next model load."),
            })),
            TOOLS => Some(json!({
                "type": "enum",
                "allowed": ["lean", "full"],
                "default": "lean",
                "about": format!("{PAGE}, Tools in local chats: lean turns off Claude Code's own MCP servers in chats on a local model (Helm's own tools stay), which small models cope with better; full offers what a Claude chat has. It applies when a chat's worker next starts."),
            })),
            COMPARE => Some(json!({
                "type": "enum",
                "allowed": ["opus", "sonnet", "haiku"],
                "default": "sonnet",
                "about": format!("{PAGE}, Compare local chats with: the Claude model the cost report prices local tokens against (\"would have cost about $X on Sonnet\"). Local chats themselves cost nothing and never count toward the plan's usage."),
            })),
            GAME_LIFT => Some(json!({
                "type": "integer",
                "min": settings::MIN_GAME_LIFT,
                "max": settings::MAX_GAME_LIFT,
                "default": d.game_lift_minutes,
                "about": format!("{PAGE}, Wait after a game closes: minutes after the last listed game closes before local models come back."),
            })),
            SERVERS => Some(json!({
                "type": "array",
                "maxItems": settings::MAX_SERVERS,
                "default": d.servers,
                "about": format!("{PAGE}: the model servers Helm uses, each {{id, name, kind (strata, ollama or llamacpp), baseUrl (an address on this computer), enabled, model, autoStart, folder (Strata's install folder), preset (Strata's launch preset), chatCap, program (llama.cpp: the full path of llama-server.exe), modelFile (llama.cpp: the full path of the .gguf model), draftFile (llama.cpp: an optional .gguf draft model), args (llama.cpp: launch options on one line, such as -ngl 999 -fa on -c 131072; leading NAME=value words are environment, and options that set the model, address or key or that download a model are refused), needGb (llama.cpp: graphics memory it takes, 1 to 256)}}. A llama.cpp server without a program is only talked to, never started or stopped; with one, Helm starts it when a chat needs it. A server's folder and preset, or program and launch options, make Helm start a program, so a change is staged with app_stage_settings for the user to approve; leave out id for a new server, and a server left out of the list is removed. A server's key is not here: stage credentials for the local models page."),
            })),
            HIDDEN => Some(json!({
                "type": "array",
                "valueType": "string",
                "maxItems": settings::MAX_HIDDEN,
                "default": [],
                "about": format!("{PAGE}, Hidden models: names kept out of every model picker (a model's name as its server gives it, its name in the app, or its id). A hidden model stays listed on the Local models page, marked hidden, and chats already on it keep working. Models a server says only make embeddings are hidden without being listed here. The list is replaced whole."),
            })),
            SOURCE_MODELS => Some(json!({
                "type": "object",
                "valueType": "object",
                "default": d.source_models,
                "about": format!("{PAGE}, Source models: the models each place a chat starts from opens on, in order. An object of {{app, telegram, speakers, voice, schedules}}, each a list of up to {} entries {{model, effort?}} — a Claude model id or a local model id (local/<server>/<model>), and the effort it runs at. A new chat of a source (when it names no model of its own) starts on the first entry already loaded on the graphics card, else the first installed or startable; checking which is loaded never starts a server or loads a model. With none usable, or while local models are unloaded, it uses the new-chat model from Settings > Runtime. Empty lists use it too. Send only the sources to change: each source sent replaces that source's list, and the sources left out keep theirs. A picture model (image/<id>) cannot be listed.", settings::MAX_SOURCE_MODELS),
            })),
            SCRIPTS => Some(json!({
                "type": "object",
                "merge": true,
                "valueType": "object",
                "default": d.scripts,
                "about": format!("{PAGE}, Scripts: per model id (local/<server>/<model>), {{before, after}} text for PowerShell: `before` runs ahead of Helm's own memory check when a turn needs the model loaded (not when it already is), `after` when the last chat working on the model finishes a turn; both get the chat's id in HELM_LOCAL_CHAT. A script that fails or runs out of time (90 seconds) only shows a notice; the chat carries on and Helm checks memory itself. Because a script runs a program, a change is staged with app_stage_settings for the user to approve. Send only the models to change; two empty scripts clear a model's. No model has a script until one is set."),
            })),
            DETAILS => Some(json!({
                "type": "object",
                "merge": true,
                "valueType": "object",
                "default": {},
                "about": format!("{PAGE}, Model names and sizes: per model id (local/<server>/<model>), {{name, bestFor, comfort, stepUp, ceiling}}, each left out unless set. `name` is what the model is called everywhere in the app (up to {} characters). `bestFor` is the line under it in the model picker (up to {} characters). `comfort` is the chat size, in tokens, it works well up to ({} to {}): past it the chat offers a move or a roll over. `stepUp` is the local model id to suggest then. `ceiling` is the largest context it can hold, in tokens ({} to {}): a longer chat is refused a move to it. Send only the models and fields to change; empty text or 0 clears one, and null for a model clears all of its fields.", settings::MAX_ALIAS, settings::MAX_BEST_FOR, settings::MIN_COMFORT, settings::MAX_COMFORT, settings::MIN_CEILING, settings::MAX_CEILING),
            })),
            GAMES => Some(json!({
                "type": "array",
                "valueType": "string",
                "maxItems": settings::MAX_GAMES,
                "default": [],
                "about": format!("{PAGE}, Games: program names (like game.exe, no folder) that unload local models while they run. An empty list watches nothing. The list is replaced whole."),
            })),
            RESTART_TASK => Some(json!({
                "type": "string",
                "maxLength": settings::MAX_TASK,
                "default": "",
                "about": format!("{PAGE}, Restart task: the name of a Windows scheduled task that restarts a model server. Helm ends it while local models are unloaded and starts it again after. Empty means none."),
            })),
            PAUSE_FILE => Some(json!({
                "type": "string",
                "maxLength": settings::MAX_PAUSE_FILE,
                "default": "",
                "about": format!("{PAGE}, Pause file: a full path of a file Helm writes while local models are unloaded, for the user's own restart script to check. Empty means none."),
            })),
            _ => None,
        }
    }

    fn read(&self, tx: &Transaction<'_>, key: &str) -> Value {
        value_of(&settings::load(tx).unwrap_or_default(), key)
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        let (before, after) = put(tx, key, value)?;
        Ok((value_of(&before, key), value_of(&after, key)))
    }

    fn restore(&self, tx: &Transaction<'_>, key: &str, value: &Value) -> Result<(), String> {
        if key == DETAILS {
            // A change is laid over what is there; Undo puts the whole record back, so a field
            // the change added goes again.
            let cur = settings::load(tx).map_err(sql)?;
            let mut c = details_cleared(&cur);
            put_details(&mut c, value)?;
            let after = settings::apply_changes(&cur, &c)?;
            return settings::store(tx, &after).map_err(sql);
        }
        put(tx, key, value).map(|_| ())
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new("local_models")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::db::{Database, MigrationRegistry};

    #[test]
    fn a_chat_changes_the_bounded_switches_and_undo_puts_them_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        reg.initializer("local-models", settings::init);
        let db = Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap();
        let ext = LocalKeys;
        let apply = |key: &str, v: Value| {
            db.write(|tx| Ok::<_, rusqlite::Error>(ext.apply(tx, key, &v)))
                .unwrap()
        };
        let read = |key: &str| {
            db.snapshot(|tx| Ok::<_, rusqlite::Error>(ext.read(tx, key)))
                .unwrap()
        };
        // The keys, their descriptions and their defaults.
        assert_eq!(ext.keys().len(), 15);
        for k in ext.keys() {
            assert!(ext.describe(k).is_some(), "{k}");
        }
        assert!(ext.describe("appearance").is_none());
        assert_eq!(read(CONTEXT), json!(65_536));
        assert_eq!(read(ENABLED), json!({"strata": true, "ollama": true}));
        assert_eq!(read(TOOLS), json!("lean"));
        assert_eq!(read(COMPARE), json!("sonnet"));
        // Changes validate with the Settings page's own rules.
        let (before, after) = apply(CONTEXT, json!(32_768)).unwrap();
        assert_eq!((before, after), (json!(65_536), json!(32_768)));
        assert!(apply(CONTEXT, json!(1000)).unwrap_err().contains("8192"));
        assert!(apply(CONTEXT, json!("big"))
            .unwrap_err()
            .contains("whole number"));
        assert!(apply(KEEP_ALIVE, json!(0))
            .unwrap_err()
            .contains("keep-alive"));
        apply(KEEP_ALIVE, json!(60)).unwrap();
        assert_eq!(read(SPEECH_RESERVE), json!(2));
        assert_eq!(
            apply(SPEECH_RESERVE, json!(4)).unwrap(),
            (json!(2), json!(4))
        );
        assert!(apply(SPEECH_RESERVE, json!(30))
            .unwrap_err()
            .contains("kept for speech"));
        assert!(apply(SPEECH_RESERVE, json!("lots"))
            .unwrap_err()
            .contains("whole number"));
        apply(TOOLS, json!("full")).unwrap();
        assert!(apply(TOOLS, json!("heavy")).unwrap_err().contains("lean"));
        apply(COMPARE, json!("haiku")).unwrap();
        // Servers: only enabled flags, by id, merged; others are the user's.
        let (_, after) = apply(ENABLED, json!({"ollama": false})).unwrap();
        assert_eq!(after, json!({"strata": true, "ollama": false}));
        let why = apply(ENABLED, json!({"rogue": true})).unwrap_err();
        assert!(
            why.contains("no such server") && why.contains("stage localServers"),
            "{why}"
        );
        assert!(apply(ENABLED, json!({"strata": "yes"}))
            .unwrap_err()
            .contains("true or false"));
        let s = db.snapshot(settings::load).unwrap();
        assert_eq!(
            s.servers[1].base_url,
            settings::OLLAMA_URL,
            "the enabled flags never move an address"
        );
        // The servers themselves are one record each; a new one joins the list, a bad address
        // is refused, and what was left out is gone. (A chat stages this; approval applies it.)
        let mut list = read(SERVERS);
        assert_eq!(list.as_array().unwrap().len(), 2);
        list.as_array_mut()
            .unwrap()
            .push(json!({"name": "Mine", "kind": "ollama", "baseUrl": "http://127.0.0.1:11500"}));
        let (_, after) = apply(SERVERS, list.clone()).unwrap();
        assert_eq!(after.as_array().unwrap().len(), 3);
        assert_eq!(after[2]["id"], "mine");
        list.as_array_mut().unwrap()[2]["baseUrl"] = json!("http://example.com");
        assert!(apply(SERVERS, list).unwrap_err().contains("Server 3"));
        assert!(apply(SERVERS, json!("strata"))
            .unwrap_err()
            .contains("list of servers"));
        apply(SERVERS, Value::Null).unwrap();
        assert_eq!(read(SERVERS).as_array().unwrap().len(), 2);
        assert_eq!(
            (
                s.ollama_context,
                s.keep_alive_minutes,
                s.tools,
                s.compare_with
            ),
            (32_768, 60, ToolsSetup::Full, CompareModel::Haiku)
        );
        // null resets one setting; Undo restores the value from before.
        apply(ENABLED, Value::Null).unwrap();
        assert_eq!(read(ENABLED), json!({"strata": true, "ollama": true}));
        apply(CONTEXT, Value::Null).unwrap();
        assert_eq!(read(CONTEXT), json!(65_536));
        let (before, _) = apply(KEEP_ALIVE, json!(5)).unwrap();
        db.write(|tx| Ok::<_, rusqlite::Error>(ext.restore(tx, KEEP_ALIVE, &before)))
            .unwrap()
            .unwrap();
        assert_eq!(read(KEEP_ALIVE), json!(60));
        // The wait, and the three a chat only stages: the games, the restart task, the pause file.
        assert_eq!(apply(GAME_LIFT, json!(10)).unwrap(), (json!(5), json!(10)));
        assert!(apply(GAME_LIFT, json!(99)).unwrap_err().contains("minutes"));
        let (before, after) = apply(GAMES, json!(["Some.EXE", " other.exe ", "some.exe"])).unwrap();
        assert_eq!(
            (before, after),
            (json!([]), json!(["Some.EXE", "other.exe"]))
        );
        assert!(apply(GAMES, json!(["C:\\Games\\x.exe"]))
            .unwrap_err()
            .contains("program name"));
        assert!(apply(GAMES, json!("game.exe"))
            .unwrap_err()
            .contains("list"));
        assert_eq!(
            apply(RESTART_TASK, json!(" Model Restart ")).unwrap(),
            (json!(""), json!("Model Restart"))
        );
        assert!(apply(RESTART_TASK, json!("a\"b"))
            .unwrap_err()
            .contains("task"));
        assert_eq!(apply(RESTART_TASK, Value::Null).unwrap().1, json!(""));
        assert_eq!(
            apply(PAUSE_FILE, json!("D:\\models\\paused.flag"))
                .unwrap()
                .1,
            json!("D:\\models\\paused.flag")
        );
        assert!(apply(PAUSE_FILE, json!("paused.flag"))
            .unwrap_err()
            .contains("full path"));
        assert_eq!(read(GAMES), json!(["Some.EXE", "other.exe"]));
        // The hide list a chat changes itself; the scripts a chat only stages (the access table
        // says so), and each is read and reset like the rest.
        assert_eq!(read(HIDDEN), json!([]));
        assert_eq!(
            apply(
                HIDDEN,
                json!([" nomic-embed-text ", "NOMIC-EMBED-TEXT:latest", "llama3"])
            )
            .unwrap(),
            (json!([]), json!(["nomic-embed-text", "llama3"]))
        );
        assert!(apply(HIDDEN, json!("llama3")).unwrap_err().contains("list"));
        assert!(apply(HIDDEN, json!([1])).unwrap_err().contains("list"));
        assert_eq!(apply(HIDDEN, Value::Null).unwrap().1, json!([]));
        let none = read(SCRIPTS);
        assert_eq!(none, json!({}), "no model has a script until one is set");
        let (before, after) = apply(
            SCRIPTS,
            json!({"local/ollama/llama3:latest": {"before": "echo hi"}}),
        )
        .unwrap();
        assert_eq!((&before, after.as_object().unwrap().len()), (&none, 1));
        assert_eq!(after["local/ollama/llama3:latest"]["before"], "echo hi");
        assert!(apply(SCRIPTS, json!(["x"]))
            .unwrap_err()
            .contains("{modelId"));
        assert!(apply(SCRIPTS, json!({"llama3": {"before": "x"}}))
            .unwrap_err()
            .contains("not a local model"));
        // null clears every script.
        assert_eq!(apply(SCRIPTS, Value::Null).unwrap().1, none);
        assert!(
            helm_hosttools::settings_allow::reason(SCRIPTS).is_some(),
            "a script runs a program, so a chat stages it"
        );
        assert!(helm_hosttools::settings_allow::reason(HIDDEN).is_none());
        // The source-model lists a chat changes itself: it starts no program.
        let empty =
            json!({"app": [], "telegram": [], "speakers": [], "voice": [], "schedules": []});
        assert_eq!(read(SOURCE_MODELS), empty);
        let listed = json!({"app": [], "telegram": [{"model": "local/strata/a", "effort": "high"}], "speakers": [], "voice": [], "schedules": []});
        assert_eq!(
            apply(SOURCE_MODELS, listed.clone()).unwrap(),
            (empty.clone(), listed)
        );
        // A bare string is not an entry, a malformed local id and an unknown server are refused,
        // and a Claude id is fine.
        assert!(apply(SOURCE_MODELS, json!({"app": ["local/strata/a"]}))
            .unwrap_err()
            .contains("model"));
        assert!(
            apply(SOURCE_MODELS, json!({"app": [{"model": "local/strata"}]}))
                .unwrap_err()
                .contains("Claude model id")
        );
        assert!(
            apply(SOURCE_MODELS, json!({"app": [{"model": "local/gone/x"}]}))
                .unwrap_err()
                .contains("no local model server")
        );
        // Only the sources sent change: Telegram's list stays when the app's is set, a misspelt
        // source is refused, and a picture model is never a source's model.
        let app_only = apply(SOURCE_MODELS, json!({"app": [{"model": "sonnet"}]}))
            .unwrap()
            .1;
        assert_eq!(app_only["telegram"][0]["model"], json!("local/strata/a"));
        assert_eq!(app_only["app"][0]["model"], json!("sonnet"));
        assert!(apply(SOURCE_MODELS, json!({"telgram": []}))
            .unwrap_err()
            .contains("telgram"));
        assert!(apply(
            SOURCE_MODELS,
            json!({"telegram": [{"model": "image/ming"}]})
        )
        .unwrap_err()
        .contains("picture"));
        let claude = json!({"app": [{"model": "opus", "effort": "max"}], "telegram": [], "speakers": [], "voice": [], "schedules": []});
        assert_eq!(
            apply(SOURCE_MODELS, claude).unwrap().1["app"][0]["model"],
            json!("opus")
        );
        assert_eq!(apply(SOURCE_MODELS, Value::Null).unwrap().1, empty);
        assert!(helm_hosttools::settings_allow::reason(SOURCE_MODELS).is_none());
        // What a model is called and how it is offered: only the fields sent change.
        let (a, b) = ("local/ollama/alpha:7b", "local/strata/beta");
        assert_eq!(read(DETAILS), json!({}));
        let first = json!({
            a: {"name": "Alpha", "bestFor": "Best for quick drafts", "comfort": 20_000},
            b: {"stepUp": a, "ceiling": 65_536},
        });
        assert_eq!(
            apply(DETAILS, first.clone()).unwrap(),
            (json!({}), first.clone())
        );
        let (before, after) = apply(
            DETAILS,
            json!({a: {"bestFor": " Best for long chats ", "comfort": 0}, b: {"name": "Beta"}}),
        )
        .unwrap();
        assert_eq!(before, first);
        assert_eq!(
            after,
            json!({
                a: {"name": "Alpha", "bestFor": "Best for long chats"},
                b: {"name": "Beta", "stepUp": a, "ceiling": 65_536},
            })
        );
        // Undo puts the whole record back: what the change added goes, what it cleared returns.
        db.write(|tx| Ok::<_, rusqlite::Error>(ext.restore(tx, DETAILS, &before)))
            .unwrap()
            .unwrap();
        assert_eq!(read(DETAILS), first);
        // Each refusal names what is wrong, and nothing of a refused change is kept.
        for (bad, says) in [
            (json!({a: {"nmae": "Alpha"}}), "the fields are name"),
            (json!({a: {"comfort": "big"}}), "whole number"),
            (json!({a: {"comfort": 5}}), "works well up to"),
            (json!({a: {"name": 7}}), "is text"),
            (json!({a: {"bestFor": "x".repeat(81)}}), "best for"),
            (json!({a: {"stepUp": a}}), "in place of itself"),
            (json!({a: {"ceiling": 9}}), "largest context"),
            (json!({a: "Alpha"}), "is an object of"),
            (json!(["Alpha"]), "is an object of"),
            (json!({"local/gone/x": {"name": "Gone"}}), "the servers are"),
            (json!({"opus": {"name": "Opus"}}), "the servers are"),
            (
                json!({b: {"name": "Kept"}, a: {"name": "x".repeat(41)}}),
                "name must be",
            ),
        ] {
            let why = apply(DETAILS, bad.clone()).unwrap_err();
            assert!(why.contains(says), "{bad}: {why}");
        }
        assert_eq!(read(DETAILS), first);
        // Empty text clears a field, null a model, and null for the whole key every model.
        let after = apply(DETAILS, json!({a: {"name": ""}, b: null})).unwrap().1;
        assert_eq!(
            after,
            json!({a: {"bestFor": "Best for quick drafts", "comfort": 20_000}})
        );
        assert_eq!(apply(DETAILS, Value::Null).unwrap().1, json!({}));
        assert!(helm_hosttools::settings_allow::reason(DETAILS).is_none());
        assert_eq!(ext.changed_event(CONTEXT).kind, "local_models");
    }
}
