//! Chats on local model servers, from the chats crate's side.
//!
//! A local chat keeps the name of its server in the `provider` column and the server's own model
//! name in `model`. Everything that carries a model as one string (the picker, the new-chat
//! default, `chat_create`, the agent tools) uses one id for both, `local/<serverId>/<model>`, and
//! [`columns`] and [`id`] turn it into the two columns and back. A model name can hold `/` and `:`
//! (Ollama's do), so an id is split on its first two `/` only.
//!
//! A pay-as-you-go model is stored and launched the same way: its id is `openrouter/<maker>/<model>`,
//! the `provider` column holds [`PAID_PROVIDER`] and `model` the service's own name for it. It runs
//! somewhere else, though, so it never shares this PC's graphics card. What a stored provider means
//! is asked here and nowhere else: [`on_card`] (and [`on_card_sql`]) is a text model on a local
//! server, which needs the card; [`uses_card_sql`] adds the picture models to those; [`not_claude`] (and [`not_claude_sql`]) is anything that has no
//! Claude sign-in, plan or window.
//!
//! The servers themselves, their settings, the memory check and the model loading live in the
//! `helm-localmodels` crate, which implements [`LocalModels`] and installs it with
//! [`crate::ChatRuntime::set_local_models`]. With nothing installed (tests, a build without the
//! crate) a local id is still stored and reported; starting such a chat is refused with a plain
//! sentence.

use crate::types::LocalModelInfo;
use helm_core::plan_limits::Who;
use std::sync::Arc;

/// The start of every local model id.
pub const PREFIX: &str = "local/";
/// The catalogue's row for whichever model Claude Code picks by default.
const CLAUDE_DEFAULT: &str = "default";

/// The start of every picture model id, and the `provider` a picture chat stores. A picture chat's
/// model is an image model from the image generation settings, named `image/<modelId>`; the model
/// part is the settings' own id (small letters, digits and dashes, never a `/`), so a picture id
/// splits on its first `/` only. [`is_picture_model`] is the one helper the rest of Helm uses to
/// tell a picture chat's model from a text one.
pub const PICTURE_PREFIX: &str = "image/";
pub const PICTURE_PROVIDER: &str = "image";

/// The start of every pay-as-you-go model id, and the `provider` a chat on one stores. No local
/// server may have this id.
pub const PAID_PREFIX: &str = "openrouter/";
pub const PAID_PROVIDER: &str = "openrouter";

/// A model a chat's worker reaches through [`LocalModels`]: the server id and the model name of
/// `local/<server>/<model>`, or [`PAID_PROVIDER`] and the service's model name of
/// `openrouter/<maker>/<model>`. `None` for every other id.
pub fn split(id: &str) -> Option<(&str, &str)> {
    if let Some(model) = paid_split(id) {
        return Some((PAID_PROVIDER, model));
    }
    let rest = id.strip_prefix(PREFIX)?;
    let (server, model) = rest.split_once('/')?;
    (!server.is_empty() && !model.is_empty() && server != PAID_PROVIDER).then_some((server, model))
}

/// The one-string id of a model on a server.
pub fn id(server: &str, model: &str) -> String {
    if server == PAID_PROVIDER {
        return format!("{PAID_PREFIX}{model}");
    }
    format!("{PREFIX}{server}/{model}")
}

/// The service's own name (`<maker>/<model>`) of a pay-as-you-go model id, if `id` is one.
pub fn paid_split(id: &str) -> Option<&str> {
    let model = id.strip_prefix(PAID_PREFIX)?;
    let (maker, name) = model.split_once('/')?;
    let plain = !model.chars().any(|c| c.is_whitespace() || c.is_control());
    (!maker.is_empty() && !name.is_empty() && !name.contains('/') && plain).then_some(model)
}

/// Whether `id` names a pay-as-you-go model: each answer costs the person money.
pub fn is_paid_model(id: &str) -> bool {
    paid_split(id).is_some()
}

/// Whether a chat with this stored `provider` runs on a text model on this PC's graphics card.
pub fn on_card(provider: &str) -> bool {
    !matches!(provider, "" | PICTURE_PROVIDER | PAID_PROVIDER)
}

/// Whether a chat with this stored `provider` runs on something other than Claude.
pub fn not_claude(provider: &str) -> bool {
    !provider.is_empty()
}

/// [`on_card`] for the full id of a model.
pub fn on_card_model(id: &str) -> bool {
    split(id).is_some_and(|(server, _)| on_card(server))
}

/// [`on_card`] as SQL over a `provider` column.
pub fn on_card_sql(column: &str) -> String {
    format!("COALESCE({column}, '') NOT IN ('', '{PICTURE_PROVIDER}', '{PAID_PROVIDER}')")
}

/// Whether a chat with this stored `provider` keeps this PC's graphics card busy while it works, as
/// SQL: a text model on a local server, or the picture models.
pub fn uses_card_sql(column: &str) -> String {
    format!("COALESCE({column}, '') NOT IN ('', '{PAID_PROVIDER}')")
}

/// [`not_claude`] as SQL over a `provider` column.
pub fn not_claude_sql(column: &str) -> String {
    format!("COALESCE({column}, '') <> ''")
}

/// Whether `id` names an image model (`image/<modelId>`): a chat whose model is one is a picture
/// chat, and its turns run on the image generation service, never on a worker. A malformed id
/// (an empty or double-slashed part) is not one; ids are checked at every entry point.
pub fn is_picture_model(id: &str) -> bool {
    picture_split(id).is_some()
}

/// The image model id an `image/<modelId>` chat model names, if `id` is one. The settings' id is
/// small letters, digits and dashes and never holds a `/`, so anything else after the prefix (an
/// empty part, a second slash) is not a picture id.
pub fn picture_split(id: &str) -> Option<&str> {
    let rest = id.strip_prefix(PICTURE_PREFIX)?;
    (!rest.is_empty() && !rest.contains('/')).then_some(rest)
}

/// The one-string id of an image model, for the picker and `chat_create`.
pub fn picture_id(model: &str) -> String {
    format!("{PICTURE_PREFIX}{model}")
}

/// The `(provider, model)` columns for a model id as the UI sends it. A Claude model id gives no
/// provider; an `image/<id>` gives the picture provider and the image model id; something that
/// starts like a local or pay-as-you-go id but is not one is refused.
pub fn columns(model: Option<&str>) -> Result<(Option<String>, Option<String>), String> {
    let Some(m) = model else {
        return Ok((None, None));
    };
    if m.starts_with(PICTURE_PREFIX) {
        return match picture_split(m) {
            Some(id) => Ok((Some(PICTURE_PROVIDER.to_owned()), Some(id.to_owned()))),
            None => Err("That picture model id is not valid.".to_owned()),
        };
    }
    if !m.starts_with(PREFIX) && !m.starts_with(PAID_PREFIX) {
        return Ok((None, Some(m.to_owned())));
    }
    match split(m) {
        Some((server, name)) => Ok((Some(server.to_owned()), Some(name.to_owned()))),
        None if m.starts_with(PAID_PREFIX) => {
            Err("That pay-as-you-go model id is not valid.".to_owned())
        }
        None => Err("That local model id is not valid.".to_owned()),
    }
}

/// SQL for a chat's one-string model id (`c` is the chat): the model for a Claude chat, the local
/// id for a chat on a local server, the picture id for a picture chat, the pay-as-you-go id for a
/// chat on a paid model.
macro_rules! model_id_sql {
    () => {
        "CASE WHEN c.provider IS NULL THEN c.model \
         WHEN c.provider IN ('image', 'openrouter') THEN c.provider || '/' || c.model \
         ELSE 'local/' || c.provider || '/' || c.model END"
    };
}
pub(crate) use model_id_sql;

/// [`model_id_sql!`] as a value, for queries built at run time.
pub const MODEL_ID_SQL: &str = model_id_sql!();

/// SQL for "this chat has started" (`c` is the chat): its first turn ran, or it was forked from a
/// chat that did and carries that session on. `chat_set_model` reads this to decide whether a
/// conversation exists that must fit the new model's window (a started chat can change model in
/// any direction; the relaunch carries the conversation).
macro_rules! started_sql {
    () => {
        "(EXISTS(SELECT 1 FROM runs r WHERE r.chat_id = c.id) OR EXISTS(SELECT 1 FROM chat_forks f WHERE f.chat_id = c.id))"
    };
}
pub(crate) use started_sql;

/// [`started_sql!`] as a value, for queries built at run time.
pub const STARTED_SQL: &str = started_sql!();

/// Thinking budget for a local model, from the chat's effort. A local model has no effort levels;
/// Claude Code is told how many tokens it may think with instead.
pub fn thinking_tokens(effort: Option<&str>) -> u32 {
    match effort {
        Some("low") => 0,
        Some("medium") => 4096,
        Some("high") => 8192,
        Some("max") => 32768,
        // xhigh, which is also what an unset effort means.
        _ => 16384,
    }
}

/// What a worker is launched with to talk to a local server. Resolved by the implementation of
/// [`LocalModels`] for one chat start.
#[derive(Clone, PartialEq)]
pub struct LocalServer {
    pub base_url: String,
    /// The server's key, or a dummy for a keyless server. Goes to the worker's environment only.
    pub key: String,
    pub context_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    /// Native Claude Code MCP servers off (lean tools, the default).
    pub lean: bool,
    /// Whether the model can look at pictures, as [`LocalModels::sees_pictures`] answers. With
    /// `Some(false)` the worker refuses a Read of a picture file, which would hand the model an
    /// image it cannot take and fail every request after it.
    pub vision: Option<bool>,
    /// A pay-as-you-go model, reached through Helm's own relay: the worker keeps Claude Code's
    /// usual waits and retries little, where a model on this PC may take minutes to load.
    pub paid: bool,
}

impl std::fmt::Debug for LocalServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalServer")
            .field("base_url", &self.base_url)
            .field("key", &"<hidden>")
            .field("context_tokens", &self.context_tokens)
            .field("max_output_tokens", &self.max_output_tokens)
            .field("lean", &self.lean)
            .field("vision", &self.vision)
            .field("paid", &self.paid)
            .finish()
    }
}

/// How urgent a turn is to whatever shares out the graphics card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Someone spoke and stands there waiting.
    Voice,
    /// A person wrote.
    Typed,
    /// Another chat, or Helm carrying on what was under way.
    Work,
    /// A schedule.
    Background,
}

impl Lane {
    pub fn of(origin: crate::types::SubmissionOrigin) -> Self {
        use crate::types::SubmissionOrigin as From;
        match origin {
            From::Voice | From::Speaker => Self::Voice,
            From::OtherChat | From::App => Self::Work,
            From::Schedule => Self::Background,
            _ => Self::Typed,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Voice => "voice",
            Self::Typed => "typed",
            Self::Work => "work",
            Self::Background => "background",
        }
    }
}

/// Room held on the graphics card until this is dropped.
pub type CardHeld = Box<dyn std::any::Any + Send>;

/// One turn about to start on a local server, as the preparation step sees it.
#[derive(Clone, Debug)]
pub struct LocalTurn {
    pub chat_id: String,
    pub server_id: String,
    /// The model name as the chat stores it.
    pub model: String,
    /// The name the chat's running worker was launched with, if it has one. For Ollama this is
    /// Helm's variant of the model, which can differ from `model`.
    pub launched: Option<String>,
    /// Names launched workers of any chat are using right now, so an older variant of one is
    /// never deleted under it.
    pub in_use: Vec<String>,
    pub lane: Lane,
}

/// What a server says about its own request handling, read while a chat has a request open
/// against it. A server that answers one request at a time keeps the rest waiting; this is how
/// Helm can tell a chat waiting for its turn from a chat whose model is working on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueInfo {
    /// The server is answering a request right now (this chat's, another chat's, or something
    /// outside Helm).
    pub busy: bool,
    /// How many requests it is holding, waiting. `None` when the server does not say.
    pub queued: Option<u64>,
}

/// A note, set by a chat, that the graphics card is in use and a message that wakes a local model
/// would spoil what runs on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuHold {
    pub reason: String,
    /// When it ends by itself, in ms since the epoch.
    pub until: i64,
    /// The chat that set it (`None`: the person set it from the app). Any chat, or the person from
    /// the app, may clear it, and a hold whose owner ended is lifted on its own.
    pub owner: Option<String>,
}

impl GpuHold {
    fn until_words(&self) -> String {
        use chrono::TimeZone;
        chrono::Local
            .timestamp_millis_opt(self.until)
            .single()
            .map_or_else(|| "it ends".to_owned(), |t| t.format("%H:%M").to_string())
    }

    /// What the person is told, on their phone or aloud, when their message waits for the hold.
    pub fn person_words(&self) -> String {
        format!(
            "The graphics card is busy until {} ({}). Your message goes by itself then.",
            self.until_words(),
            self.reason
        )
    }

    /// The note an agent gets when its send was saved instead of waking a local model while the
    /// hold is on. The message will go over by itself when the hold ends, so the wording must
    /// rule out sending it again — an agent that "retries after it ends" would put it through
    /// twice.
    pub fn held_note(&self) -> String {
        format!(
            "a GPU hold is on: {}, until {}; the message is saved and goes over by itself \
             when the hold ends, do not send it again",
            self.reason,
            self.until_words()
        )
    }
}

/// A chat working on a local text model right now, as [`LocalModels::card_busy`] names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardBusy {
    pub chat_id: String,
    /// The chat's title (its id when it has none).
    pub title: String,
    /// The model it is working on, as the picker names it.
    pub model: String,
}

/// The local model servers, as the chats crate uses them. Calls marked blocking are made off the
/// chat's task, on the blocking pool.
pub trait LocalModels: Send + Sync {
    /// What `model` of `server_id` is called in a sentence a person reads: the name they gave
    /// it, else its short one, never the server's file or tag name. Quick: no server is asked.
    fn label(&self, _server_id: &str, model: &str) -> String {
        model.to_owned()
    }

    /// Whether a server with this id is set up (a chat may be created on it).
    fn knows(&self, server_id: &str) -> bool;

    /// Whether the server is set up and switched on, so a new chat can rely on it by default.
    fn available(&self, server_id: &str) -> bool {
        self.knows(server_id)
    }

    /// The server's address, key and limits for a worker launching with `model`: the worker of
    /// `chat_id`, or a small job of no chat. An `Err` is a sentence for the chat.
    fn server(
        &self,
        server_id: &str,
        model: &str,
        chat_id: Option<&str>,
    ) -> Result<LocalServer, String>;

    /// Blocking. Before each turn: make sure the model can run (memory check, the model loaded,
    /// Ollama's variant made) and answer the name the worker should ask the server for. `progress`
    /// is called with a short line when something slow starts ("Loading <model>…"). An `Err` is a
    /// sentence for the chat, and no turn is started.
    fn prepare(&self, turn: &LocalTurn, progress: &dyn Fn(&str)) -> Result<String, String>;

    /// A turn of chat `chat_id` on `model` (the name the worker used) ended. Quick; slow work goes
    /// on another thread.
    fn finished(&self, chat_id: &str, server_id: &str, model: &str);

    /// The models on the servers as last seen. With `refresh`, asks the servers first.
    fn catalogue(&self, refresh: bool) -> Vec<LocalModelInfo>;

    /// The models with what is loaded known now: each server that is up is asked, all at once,
    /// and none is started to answer. For picking the model a background job goes to, so it never
    /// takes the card from the model that is on it.
    fn checked_catalogue(&self) -> Vec<LocalModelInfo> {
        self.catalogue(false)
    }

    /// Whether `model` can look at pictures, from what its server last said (a refresh, a Test
    /// or the check before a turn): `Some(false)` when it cannot, `Some(true)` when it can,
    /// `None` when nobody can tell, and a picture then goes to it as it would to any model. A
    /// model that cannot makes every request fail when a picture reaches it, so a message to one
    /// carries its pictures as files instead (see [`crate::message_images::cannot_view_note`]).
    /// Quick: no server is asked.
    fn sees_pictures(&self, _server_id: &str, _model: &str) -> Option<bool> {
        None
    }

    /// The window a worker for `model` would be launched with now, from what is already known: the
    /// same lookup [`Self::server`] makes, without the key. A running worker launched with another
    /// window is started again before its next turn. `None` when nobody can tell. Quick: no
    /// server is asked and no secret is read, so the chat's own task may call it.
    fn window(&self, _server_id: &str, _model: &str) -> Option<u64> {
        None
    }

    /// Blocking. The largest context a chat may carry into `model`: the figure the user set for
    /// it, else the larger of its training maximum and the window its server runs with. A server
    /// whose last check is more than a minute old is asked again first (that server only; it is
    /// never started for this). `None` when nothing is known, and then no size rule applies.
    fn ceiling(&self, _server_id: &str, _model: &str) -> Option<u64> {
        None
    }

    /// Blocking. Ask one server what it has now (its models, which is loaded, their windows) and
    /// remember it, as a refresh of the catalogue does for every server. Never starts a server.
    fn refresh_server(&self, _server_id: &str) {}

    /// The servers that are set up but switched off, for the picker's "is off" rows.
    fn off_servers(&self) -> Vec<crate::types::OffServer> {
        Vec::new()
    }

    /// Blocking. What the server says about requests waiting on it. Ask only while at least one
    /// chat has a request open against that server — never at start-up, never on a plain timer.
    /// `None` when the server reports no such thing, or does not answer.
    fn queue(&self, _server_id: &str) -> Option<QueueInfo> {
        None
    }

    /// Blocking. Whether the server answers at all: `Some(false)` when it cannot be reached or
    /// answers with an error of its own, `None` when nobody can tell. A server that is loading a
    /// model answers. Asked only while helpers of a chat wait for it; it starts nothing.
    fn answers(&self, _server_id: &str) -> Option<bool> {
        None
    }

    /// Whether no local model can answer now: they are unloaded, or the graphics card is held.
    fn unloaded(&self) -> bool {
        self.gpu_hold().is_some()
    }

    /// The graphics-card hold in force now, if one is set.
    fn gpu_hold(&self) -> Option<GpuHold> {
        None
    }

    /// Blocking. The model (and the effort its list entry gives, when it gives one) a new chat of
    /// `source` opens on: the first entry already loaded on the graphics card, else the first
    /// installed or startable, else none. A Claude entry never counts as loaded, and is usable while
    /// Claude's limits let `who` start; with nothing usable the first one is picked all the same,
    /// and its chat waits. While local models are [`Self::unloaded`] only a Claude entry is picked.
    /// `None`: no list, or nothing on it usable; the caller uses its usual default. Asking never
    /// starts a server or loads a model.
    fn source_pick(
        &self,
        _source: crate::types::ChatSource,
        _who: Who,
    ) -> Option<(String, Option<String>)> {
        None
    }

    /// Blocking. The server and model a small job (a title, the rest of a sentence) can ask now: a
    /// loaded one. With `may_load` a busy one counts too, and with none loaded Helm loads one it
    /// starts itself, if that fits in the graphics memory free now; without it the model has to be
    /// loaded and idle. The name is the one to ask the server for.
    fn small_job_model(&self, _may_load: bool) -> Option<(String, String)> {
        None
    }

    /// Blocking. Whether a chat on this local model could work now, by the rules of
    /// [`Self::source_pick`]: its server answers or is one Helm starts, the model is on it, and
    /// local models are not [`Self::unloaded`]. Asking never starts a server or loads a model.
    fn can_run(&self, model: &str) -> bool {
        !self.unloaded() && split(model).is_some_and(|(server, _)| self.available(server))
    }

    /// The models `source` lists, in order, as saved (Claude ids and local ids as they are). Quick:
    /// no server is asked.
    fn source_list(&self, _source: crate::types::ChatSource) -> Vec<String> {
        Vec::new()
    }

    /// The models the summary picker prefers: the four automatic sources' lists (Telegram,
    /// speakers, voice, schedules) merged in order and de-duplicated. Quick: no server is asked.
    /// Coding chats never read it.
    fn automatic_source_models(&self) -> Vec<String> {
        Vec::new()
    }

    /// Whether a picture is being made right now. An automatic source waits for it to finish rather
    /// than swap the graphics card mid-picture, so the re-pick path checks this before moving a
    /// chat to another model. Default no, until picture state is wired up.
    fn picture_in_progress(&self) -> bool {
        false
    }

    /// Blocking. A picture chat is about to make a picture with `image_model` (its name as the
    /// picker shows it): unload the local text models loaded on the graphics card, through the
    /// same unload path a model switch uses, and answer one plain sentence per model for the chat
    /// ("Unloaded <model> to make room for <image model>."). A model answering another chat is
    /// left alone and named instead. Nothing loaded: no sentences.
    fn make_room_for_pictures(&self, _chat_id: &str, _image_model: &str) -> Vec<String> {
        Vec::new()
    }

    /// Blocking. Where a service shares out the graphics card: ask it for the card for `count`
    /// pictures of this chat, and wait until it is free. The card is held until the answer is
    /// dropped. `None`: there is no such service, and [`Self::make_room_for_pictures`] is the way.
    /// `note` gets a sentence about what is waited for; `stop` ends the wait with an empty `Err`.
    fn card_for_pictures(
        &self,
        _chat_id: &str,
        _count: u32,
        _stop: &std::sync::atomic::AtomicBool,
        _note: &dyn Fn(&str),
    ) -> Result<Option<CardHeld>, String> {
        Ok(None)
    }

    /// Whether a turn of `chat_id` on `server_id` would have to wait for another chat's turn: one
    /// local text model holds the graphics card at a time, so while a chat on a different local
    /// server is working, a model on this one cannot load beside it. The working chat and its
    /// model, or `None`. Quick: no server is asked.
    fn card_busy(&self, _chat_id: &str, _server_id: &str) -> Option<CardBusy> {
        None
    }

    /// The local model (its full id) that stands in for one that can no longer be used: gone from
    /// its server's list, or on a server that was removed or switched off. The newest of the same
    /// family, else one that is loaded, else the first that can run. `None`: it is still there, or
    /// nothing local can stand in. With `ask` (blocking) its server is asked again first; without,
    /// the last-seen lists decide.
    fn stand_in(&self, _server_id: &str, _model: &str, _ask: bool) -> Option<String> {
        None
    }

    /// Whether `model` is known to be gone from the server: its last-seen list is not empty and
    /// does not name it. An unknown list counts as not missing. Quick: no server is asked.
    fn missing(&self, _server_id: &str, _model: &str) -> bool {
        false
    }

    /// The pay-as-you-go models the person keeps in the picker, each with whether it can be used
    /// now. They are never in [`Self::catalogue`], so nothing that picks a model by itself finds
    /// one. Quick: no service is asked.
    fn paid_catalogue(&self) -> Vec<crate::types::PaidModelInfo> {
        Vec::new()
    }

    /// Whether the person lets chats start work on a pay-as-you-go model without being asked.
    fn chats_may_pay(&self) -> bool {
        false
    }
}

/// A chat's model as a sentence says it: a local or pay-as-you-go model by its name in the app,
/// any other by its id.
pub fn words(local: Option<SharedLocal>, model: &str) -> String {
    match split(model) {
        Some((server, name)) => local.map_or_else(|| name.to_owned(), |l| l.label(server, name)),
        None => model.to_owned(),
    }
}

/// What a new chat of `source` that names no model opens on, when that is not the new-chat default:
/// its source's pick. While local models are unloaded, a chat nobody sits in front of never opens
/// on a local default either, where its first message would wait: it opens on Claude Code's own.
/// `who` is whose work the chat will be, `owner` the profile it is made for (`None`: the one acting). Blocking, as
/// [`LocalModels::source_pick`] is.
pub fn new_chat_pick(
    rt: &crate::ChatRuntime,
    source: crate::types::ChatSource,
    who: Who,
    owner: Option<&str>,
) -> Option<(String, Option<String>)> {
    let local = rt.local_models()?;
    local.source_pick(source, who).or_else(|| {
        if source == crate::types::ChatSource::App || !local.unloaded() {
            return None;
        }
        let default = rt.db().snapshot(|tx| {
            use crate::runtime_settings::{new_chat_defaults, new_chat_defaults_for};
            Ok::<_, rusqlite::Error>(match owner {
                Some(_) => new_chat_defaults_for(tx, owner).0,
                None => new_chat_defaults(tx).0,
            })
        });
        let on_local = default
            .ok()
            .flatten()
            .is_some_and(|m| m.starts_with(PREFIX));
        on_local.then(|| (CLAUDE_DEFAULT.to_owned(), None))
    })
}

/// An ongoing automatic chat follows its source's list: on every new message the source's pick
/// runs again, and when it names a different usable model than the chat holds, the chat moves to it
/// (model and effort) and the move applies from the next turn — no confirm and no refusal. A manual
/// app chat never does this. When a picture is in progress the move waits (the chat keeps its
/// model) and a one-line sentence naming what is waited on comes back for the caller to log; the
/// pick is deliberately not run while waiting, so that sentence names no model.
pub fn re_pick(
    rt: &crate::ChatRuntime,
    chat_id: &str,
    source: crate::types::ChatSource,
) -> Option<String> {
    let local = rt.local_models()?;
    let before = rt
        .db()
        .snapshot(|tx| crate::store::get_chat(tx, chat_id, 0))
        .ok()
        .flatten()?;
    // An automatic source never swaps the graphics card mid-picture: wait, and name what is waited
    // on. The chat keeps its model until the picture is done; the next message re-picks.
    if local.picture_in_progress() {
        let title = if before.title.trim().is_empty() {
            chat_id
        } else {
            before.title.as_str()
        };
        return Some(format!(
            "Waiting for a picture to finish in {title} before switching models."
        ));
    }
    let (model, pick_effort) = local.source_pick(source, Who::Person)?;
    // The same model: nothing to move (the chat keeps its own effort).
    if before.model.as_deref() == Some(model.as_str()) {
        return None;
    }
    // The entry's effort when it gives one; otherwise the chat keeps its own, as a model-only
    // change leaves the effort.
    let thinking = pick_effort.clone().or(before.effort.clone());
    let Ok((provider, name)) = crate::local::columns(Some(&model)) else {
        return None;
    };
    let now = helm_core::now_ms();
    let moved = rt
        .db()
        .write(|tx| {
            tx.execute(
                "UPDATE chats SET model = ?1, provider = ?2, thinking = ?3, updated_at = ?4 WHERE id = ?5",
                rusqlite::params![name, provider, thinking, now, chat_id],
            )?;
            // The chat changed: a pending restart continuation on the old model is stale.
            tx.execute(
                "DELETE FROM restart_continuations WHERE chat_id = ?1",
                [chat_id],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .is_ok();
    if !moved {
        return None;
    }
    // A live worker takes the move at a safe point; a fresh launch reads the new columns. A refusal
    // is logged, not passed on: the move is quiet and the columns are already changed.
    if rt.sh.actors.lock().unwrap().contains_key(chat_id) {
        if let Err(e) = rt.command(
            chat_id,
            crate::actor::Cmd::ApplyModel {
                model: Some(model.clone()),
                effort: thinking.clone(),
            },
        ) {
            log::warn!(
                "chats: the model move for {chat_id} could not reach its running chat: {}",
                e.message
            );
        }
    }
    // The chat now needs the graphics card for a local text model: a ComfyUI Helm started gives
    // it up (after the picture being made, if any). One the user started is never stopped.
    if on_card_model(&model) {
        crate::pictures::evict(rt);
    }
    rt.sh.events.emit(
        crate::types::ChatEvent::Refresh {
            chat_id: chat_id.to_owned(),
        }
        .to_app_event(),
    );
    crate::submit::emit_chat(rt, chat_id);
    None
}

/// The refusal for a local chat when no server list is installed.
pub const NOT_AVAILABLE: &str = "Local models are not available in this build of Helm.";

pub type SharedLocal = Arc<dyn LocalModels>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_split_on_the_first_two_slashes_and_round_trip() {
        for (id_str, want) in [
            ("local/ollama/qwen3:8b", Some(("ollama", "qwen3:8b"))),
            (
                "local/ollama/hf.co/user/model:Q4_K_M",
                Some(("ollama", "hf.co/user/model:Q4_K_M")),
            ),
            (
                "local/strata/qwen-3.8-flash",
                Some(("strata", "qwen-3.8-flash")),
            ),
            ("local//m", None),
            ("local/s/", None),
            ("local/s", None),
            ("opus", None),
            (
                "openrouter/z-ai/glm-5:free",
                Some((PAID_PROVIDER, "z-ai/glm-5:free")),
            ),
            ("openrouter/glm-5", None),
            ("openrouter//glm-5", None),
            ("openrouter/a/b/c", None),
            ("openrouter/a/b c", None),
            ("local/openrouter/m", None),
        ] {
            assert_eq!(split(id_str), want, "{id_str}");
            if let Some((s, m)) = want {
                assert_eq!(id(s, m), id_str);
            }
        }
        assert_eq!(columns(None), Ok((None, None)));
        assert_eq!(
            columns(Some("opus[1m]")),
            Ok((None, Some("opus[1m]".into())))
        );
        assert_eq!(
            columns(Some("local/a/b/c")),
            Ok((Some("a".into()), Some("b/c".into())))
        );
        assert!(columns(Some("local/a")).is_err());
        assert!(columns(Some("local/")).is_err());
        assert_eq!(
            columns(Some("openrouter/z-ai/glm-5")),
            Ok((Some("openrouter".into()), Some("z-ai/glm-5".into())))
        );
        assert!(columns(Some("openrouter/glm-5")).is_err());
        assert!(
            columns(Some("local/openrouter/m")).is_err(),
            "no local server has the service's id"
        );
        // What a stored provider means: does it need this PC's graphics card, and is it Claude.
        for (provider, card, other) in [
            ("", false, false),
            ("ollama", true, true),
            ("image", false, true),
            ("openrouter", false, true),
        ] {
            assert_eq!(
                (on_card(provider), not_claude(provider)),
                (card, other),
                "{provider}"
            );
            let (in_sql, uses, other_sql): (bool, bool, bool) =
                rusqlite::Connection::open_in_memory()
                    .unwrap()
                    .query_row(
                        &format!(
                            "SELECT {}, {}, {}",
                            on_card_sql("?1"),
                            uses_card_sql("?1"),
                            not_claude_sql("?1")
                        ),
                        [provider],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap();
            assert_eq!((in_sql, other_sql), (card, other), "{provider}");
            assert_eq!(uses, card || provider == PICTURE_PROVIDER, "{provider}");
        }
        // Picture ids: `image/<modelId>`, one slash, and the model part is the settings' own id.
        assert_eq!(
            columns(Some("image/ming")),
            Ok((Some("image".into()), Some("ming".into())))
        );
        assert!(columns(Some("image/")).is_err());
        assert!(columns(Some("image/a/b")).is_err());
        assert_eq!(picture_id("ming"), "image/ming");
        assert!(is_picture_model("image/ming"));
        assert!(!is_picture_model("image/"));
        assert!(!is_picture_model("local/ollama/x"));
        assert!(!is_picture_model("opus"));
        assert_eq!(picture_split("image/ming"), Some("ming"));
        assert_eq!(picture_split("image/"), None);
        assert_eq!(picture_split("image/a/b"), None);
        assert_eq!(picture_split("local/ollama/x"), None);
        assert_eq!(
            [
                Some("low"),
                Some("medium"),
                Some("high"),
                Some("xhigh"),
                Some("max"),
                None
            ]
            .map(thinking_tokens),
            [0, 4096, 8192, 16384, 32768, 16384]
        );
    }
}
