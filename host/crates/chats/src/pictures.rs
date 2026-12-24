//! Picture chats, from the chats crate's side.
//!
//! A chat whose model is an image model (`image/<modelId>`, see [`crate::local::is_picture_model`])
//! is a picture chat: each message the person sends goes to the image model's ComfyUI workflow,
//! word for word, as the prompt, and the reply is the pictures it made, shown as a gallery card.
//! There is no system prompt, no rules, memories, skills or tools, and no effort: no worker and no
//! Claude Code process ever starts for a picture chat. The turn runs here, on the host:
//!
//! - **A round per message.** Each message makes the chat's count of pictures (1 to 6, 4 unless
//!   changed: `picture_count_get` / `picture_count_set`; a new chat starts with the last count
//!   used), each from its own seed. The gallery row is written when the jobs start, with a waiting
//!   place for each picture, and written again as each one lands, so the card fills picture by
//!   picture; rough frames of a picture being made go to the window as `picturePreview` events
//!   when the workflow sends them. Seed and size live in the row's `details.picture`, not in the
//!   captions.
//! - **One lane per chat.** A message is saved like any other, then handed to the chat's lane
//!   instead of its actor. The lane takes the chat's saved messages one by one, oldest first, so a
//!   second message waits for the first round. Across chats, the image generation service makes
//!   one round at a time, so a picture chat may also wait for another chat's pictures.
//! - **Status.** The chat shows as running while its lane works, with a line saying what it is
//!   doing ("Making 4 pictures with …", "Starting ComfyUI…"), and finishes like any turn: idle,
//!   with the unread mark. Stop ends the pictures being made (ComfyUI is told to drop the jobs, and
//!   a ComfyUI Helm started that does not let go is closed), and the chat shows as stopped; the
//!   pictures already made stay.
//! - **The graphics card.** Before each picture the loaded local text models are unloaded through
//!   the local model servers' own unload path, and the chat says so in a line. A model answering
//!   another chat is left alone and named instead.
//! - **Failures are answers.** ComfyUI not running and not startable, a workflow it refuses, too
//!   little graphics memory: each ends the turn with a plain sentence as the chat's reply, never a
//!   failed turn.
//! - **Switching to text.** A picture chat may move to a text model (a text chat that has started
//!   may never move to a picture model). The text model's first message then carries the earlier
//!   rounds as reference ([`carry_text`]): the person's messages as they were, and for each picture
//!   a short line with the prompt that made it and, for a Claude model that can open files, where
//!   the pictures are saved. From then on it is an ordinary chat.
//!
//! The image generation crate implements [`Pictures`] and registers it as the [`PictureSeam`]
//! service. With nothing registered, an image model id is refused when a chat is made or switched.

use crate::runtime::ChatRuntime;
use crate::session_log::{self, RowWrite};
use crate::store;
use crate::types::*;
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// The tool a picture reply is drawn as: the gallery card the app already shows for pictures.
pub const GALLERY_TOOL: &str = "app_show_images";
/// The refusal when no image generation service is installed.
pub const NOT_AVAILABLE: &str = "Image generation is not available in this build of Helm.";
/// The refusal for a text chat that has started and is asked to move to an image model.
pub const TEXT_CHAT_REFUSAL: &str = "This chat already has a conversation, so it cannot become a picture chat. Start a new chat and pick the picture model there.";

/// The fewest, most and default pictures one message makes.
pub const MIN_COUNT: u32 = 1;
pub const MAX_COUNT: u32 = 6;
pub const DEFAULT_COUNT: u32 = 4;

/// What one message asks the image model for.
#[derive(Clone, Copy, Debug)]
pub struct PictureAsk<'a> {
    /// The settings' own id of the image model, without the `image/` prefix.
    pub model: &'a str,
    /// The message's words as sent.
    pub prompt: &'a str,
    /// How many pictures, each from its own seed ([`MIN_COUNT`] to [`MAX_COUNT`]).
    pub count: u32,
}

/// A round's plan, known once its jobs are about to go to the image model.
#[derive(Clone, Debug, PartialEq)]
pub struct PicturePlan {
    /// The gallery's heading.
    pub title: String,
    /// The words the pictures are made of (the message without Helm's front matter).
    pub prompt: String,
    /// One seed per picture, in order.
    pub seeds: Vec<u64>,
    pub width: u32,
    pub height: u32,
}

/// What a round tells its chat while it runs. Called from the round's own threads.
pub trait PictureEvents: Sync {
    /// A short line for the chat's status when something slow starts.
    fn note(&self, line: &str);
    /// The jobs are about to go to the image model: the gallery can show a place for each.
    fn planned(&self, plan: &PicturePlan);
    /// Picture `index` of the plan is saved at `path`.
    fn landed(&self, index: usize, path: &Path);
    /// A rough frame of picture `index` while it is being made (`mime` bytes).
    fn preview(&self, _index: usize, _mime: &str, _bytes: &[u8]) {}
}

/// The pictures one message made.
#[derive(Clone, Debug, PartialEq)]
pub struct PictureMade {
    /// The gallery's heading.
    pub title: String,
    /// Each saved file, in order (each was also reported through [`PictureEvents::landed`]).
    pub pictures: Vec<PathBuf>,
    /// A sentence for the chat below the pictures, if any.
    pub note: Option<String>,
}

/// The image generation service, as picture chats use it.
pub trait Pictures: Send + Sync {
    /// The image models with one status word each, for the picker. Quick: it may ask ComfyUI
    /// whether it answers, with a short wait and a remembered answer, and never starts anything.
    fn catalogue(&self) -> Vec<ImageModelInfo>;

    /// Whether `model` (the settings' own id, without the `image/` prefix) can be chosen for a
    /// chat: image generation is switched on and the model is listed. An `Err` is a sentence.
    fn check(&self, model: &str) -> Result<(), String>;

    /// Blocking. Make the pictures for one message, reporting each one through `events` as it is
    /// saved; `stop` is set when the person presses Stop. An `Err` is the sentence the chat shows
    /// (pictures already reported stay shown).
    fn make(
        &self,
        ask: PictureAsk<'_>,
        stop: &AtomicBool,
        events: &dyn PictureEvents,
    ) -> Result<PictureMade, String>;

    /// An automatic source needs the graphics card for a text model: stop the ComfyUI Helm
    /// started (never one the user started), once the picture being made is done. Quick.
    fn evict(&self) {}
}

/// The service wrapper: `services.insert(Arc::new(PictureSeam(Arc::new(MyPictures))))`.
#[derive(Clone)]
pub struct PictureSeam(pub Arc<dyn Pictures>);

/// The installed service, from a set of services.
pub fn seam_of(services: &helm_ipc::Services) -> Option<Arc<dyn Pictures>> {
    services.get::<PictureSeam>().map(|s| s.0.clone())
}

/// The installed service, as the runtime reaches it.
pub(crate) fn seam(rt: &ChatRuntime) -> Option<Arc<dyn Pictures>> {
    rt.sh.host.get().and_then(|h| seam_of(&h.ctx.services))
}

/// The picture lanes working right now, in every chat: the chat, and the image model's name once
/// its picture has started (empty until then).
fn making() -> &'static Mutex<Vec<(String, String)>> {
    static MAKING: OnceLock<Mutex<Vec<(String, String)>>> = OnceLock::new();
    MAKING.get_or_init(|| Mutex::new(Vec::new()))
}

/// Whether a picture is being made right now. An automatic source waits for it rather than swap
/// the graphics card mid-picture. It counts a picture chat's whole run of waiting messages, so a
/// text model does not slip onto the card between two of its pictures.
pub fn in_progress() -> bool {
    !making().lock().unwrap().is_empty()
}

/// A lane counted as making pictures while it lives.
struct Making(String);

impl Making {
    fn start(chat_id: &str) -> Self {
        making()
            .lock()
            .unwrap()
            .push((chat_id.to_owned(), String::new()));
        Making(chat_id.to_owned())
    }

    /// The image model the lane's current picture is made with.
    fn named(&self, model: &str) {
        if let Some(m) = making()
            .lock()
            .unwrap()
            .iter_mut()
            .find(|(c, _)| *c == self.0)
        {
            m.1 = model.to_owned();
        }
    }
}

impl Drop for Making {
    fn drop(&mut self) {
        let mut v = making().lock().unwrap();
        if let Some(at) = v.iter().position(|(c, _)| *c == self.0) {
            v.remove(at);
        }
    }
}

/// What a message to a chat on the local text model `text_model` says while it waits for a
/// picture: the picture chat, its image model and the phase, for example "Waiting for a picture to
/// finish in Fox ideas (Ming-Image 0.2) before loading qwen3:8b."
pub(crate) fn wait_sentence(rt: &ChatRuntime, text_model: &str) -> String {
    let first = making().lock().unwrap().first().cloned();
    let Some((chat, image)) = first else {
        return format!("Waiting for a picture to finish before loading {text_model}.");
    };
    let title = rt
        .db()
        .snapshot(|t| store::get_chat(t, &chat, 0))
        .ok()
        .flatten()
        .map(|c| c.title)
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "a picture chat".to_owned());
    if image.is_empty() {
        format!("Waiting for a picture to finish in {title} before loading {text_model}.")
    } else {
        format!("Waiting for a picture to finish in {title} ({image}) before loading {text_model}.")
    }
}

/// The text chats whose status line says they wait for a picture.
fn waiting_lines() -> &'static Mutex<Vec<String>> {
    static WAITING: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    WAITING.get_or_init(|| Mutex::new(Vec::new()))
}

/// Show on a text chat's status line that its message waits for a picture.
pub(crate) fn show_wait(rt: &ChatRuntime, chat_id: &str, why: &str) {
    {
        let mut w = waiting_lines().lock().unwrap();
        if !w.iter().any(|c| c == chat_id) {
            w.push(chat_id.to_owned());
        }
    }
    show_line(rt, chat_id, Some(why), helm_core::now_ms());
}

/// The wait is over (its message goes over now): clear the line, if this chat showed one.
pub(crate) fn clear_wait(rt: &ChatRuntime, chat_id: &str) {
    let shown = {
        let mut w = waiting_lines().lock().unwrap();
        match w.iter().position(|c| c == chat_id) {
            Some(at) => {
                w.remove(at);
                true
            }
            None => false,
        }
    };
    if shown {
        show_line(rt, chat_id, None, helm_core::now_ms());
    }
}

/// Whether the chat is a picture chat now (the `provider` column holds the picture provider).
pub fn is_picture_chat(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<bool> {
    Ok(tx
        .query_row(
            "SELECT COALESCE(provider, '') = ?2 FROM chats WHERE id = ?1",
            params![chat_id, crate::local::PICTURE_PROVIDER],
            |r| r.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false))
}

fn picture_chat(rt: &ChatRuntime, chat_id: &str) -> bool {
    rt.db()
        .snapshot(|t| is_picture_chat(t, chat_id))
        .unwrap_or(false)
}

/// An `image/<id>` model a chat is made with or switched to must name a listed image model while
/// image generation is on. `Ok` for any other id.
pub(crate) fn check_model(
    services: Option<&helm_ipc::Services>,
    model: Option<&str>,
) -> Result<(), String> {
    let Some(m) = model.filter(|m| m.starts_with(crate::local::PICTURE_PREFIX)) else {
        return Ok(());
    };
    let id = crate::local::picture_split(m).ok_or("That picture model id is not valid.")?;
    match services.and_then(seam_of) {
        Some(p) => p.check(id),
        None => Err(NOT_AVAILABLE.to_owned()),
    }
}

/// The picker's name for an image model, else its id.
fn model_name(seam: Option<&Arc<dyn Pictures>>, model_id: &str) -> String {
    let full = crate::local::picture_id(model_id);
    seam.and_then(|p| p.catalogue().into_iter().find(|m| m.id == full))
        .map(|m| m.name)
        .unwrap_or_else(|| model_id.to_owned())
}

/// The notice line for a move to a picture model, for `chat_set_model`.
pub(crate) fn changed_label(rt: &ChatRuntime, model_id: &str) -> String {
    format!(
        "Model changed to {} (pictures)",
        model_name(seam(rt).as_ref(), model_id)
    )
}

/// An automatic source needs the card for a local text model: stop the ComfyUI Helm started, so
/// the card is free for the text model. While picture lanes work the stop waits for the last of
/// them to end, so ComfyUI is never stopped between two pictures and then started again cold for
/// the next one; a ComfyUI a waiting lane starts meanwhile is stopped then too.
pub fn evict(rt: &ChatRuntime) {
    if let Some(p) = seam(rt) {
        evict_with(&p);
    }
}

/// [`evict`] through a given service (chat creation reaches it without a runtime).
pub(crate) fn evict_with(p: &Arc<dyn Pictures>) {
    STOP_DUE.store(true, Ordering::SeqCst);
    stop_if_due(p);
}

/// A stop of Helm's ComfyUI is owed once no picture lane works.
static STOP_DUE: AtomicBool = AtomicBool::new(false);

/// Stop Helm's ComfyUI now if a stop is owed and no lane works. Whoever clears the flag stops it,
/// so two lanes ending together stop it once.
fn stop_if_due(p: &Arc<dyn Pictures>) {
    if !in_progress() && STOP_DUE.swap(false, Ordering::SeqCst) {
        p.evict();
    }
}

/// For the image generation service's stop, once it holds the picture lock: a lane is working
/// (one may have started while the stop waited for the lock), so the stop is left owed to that
/// lane's end. `false` when no lane works and the stop should go ahead now. Whoever finds the stop
/// owed with no lane working stops it, so it is never lost between a lane ending and this call.
pub fn stop_waits_for_lanes() -> bool {
    if !in_progress() {
        return false;
    }
    STOP_DUE.store(true, Ordering::SeqCst);
    // The last lane may have ended between the look above and the flag being set: then the stop
    // is this caller's again (unless that lane's end already took it).
    in_progress() || !STOP_DUE.swap(false, Ordering::SeqCst)
}

// ---- the lanes --------------------------------------------------------------------------------

/// A chat's lane while it works: the flag its Stop sets, and whether a Stop asked to keep the
/// messages still waiting.
struct Lane {
    stop: Arc<AtomicBool>,
    stopped: bool,
}

fn lanes() -> &'static Mutex<HashMap<String, Lane>> {
    static LANES: OnceLock<Mutex<HashMap<String, Lane>>> = OnceLock::new();
    LANES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A message was saved in a picture chat: start its lane, or leave it to the lane already working
/// (which reads the chat's saved messages again before each picture).
pub(crate) fn dispatch(rt: &ChatRuntime, chat_id: &str) {
    {
        let mut map = lanes().lock().unwrap();
        if map.contains_key(chat_id) {
            return;
        }
        map.insert(
            chat_id.to_owned(),
            Lane {
                stop: Arc::new(AtomicBool::new(false)),
                stopped: false,
            },
        );
    }
    let (rt, id) = (rt.clone(), chat_id.to_owned());
    rt.handle()
        .clone()
        .spawn_blocking(move || run_lane(&rt, &id));
}

/// The oldest message still waiting in the chat.
fn next_saved(rt: &ChatRuntime, chat_id: &str) -> Option<Submission> {
    rt.db()
        .snapshot(|t| {
            let id: Option<String> = t
                .query_row(
                    "SELECT id FROM submissions WHERE chat_id = ?1 AND state = 'saved'
                     ORDER BY created_at, id LIMIT 1",
                    [chat_id],
                    |r| r.get(0),
                )
                .optional()?;
            match id {
                Some(id) => store::get_submission(t, &id),
                None => Ok(None),
            }
        })
        .ok()
        .flatten()
}

/// A picture chat's lane, counted as making pictures while it works. When it ends, a stop of
/// Helm's ComfyUI owed meanwhile happens, and the messages automatic sources kept from local text
/// chats go over (unless another lane still works, which does both when it ends).
fn run_lane(rt: &ChatRuntime, chat_id: &str) {
    {
        let making = Making::start(chat_id);
        lane_loop(rt, chat_id, &making);
    }
    if !in_progress() {
        if let Some(p) = seam(rt) {
            stop_if_due(&p);
        }
        crate::submit::flush_held(rt);
    }
}

fn lane_loop(rt: &ChatRuntime, chat_id: &str, making: &Making) {
    let seam = seam(rt);
    let mut last_stopped = false;
    let mut ran = false;
    loop {
        // The next message, decided under the lanes' lock so a send that lands now either is seen
        // here or starts a new lane.
        let (sub, stop) = {
            let mut map = lanes().lock().unwrap();
            let next = if rt.is_shutting_down() {
                None
            } else {
                next_saved(rt, chat_id)
            };
            match next {
                Some(sub) => {
                    let lane = map.get_mut(chat_id).expect("a running lane is listed");
                    if lane.stopped {
                        // A new message after a Stop runs as a fresh turn.
                        lane.stop = Arc::new(AtomicBool::new(false));
                        lane.stopped = false;
                    }
                    (sub, lane.stop.clone())
                }
                None => {
                    // Settled while the lock is held, so a send that starts a new lane now
                    // cannot have its running status overwritten by this lane's end.
                    if ran {
                        settle(rt, chat_id, last_stopped);
                    }
                    map.remove(chat_id);
                    return;
                }
            }
        };
        // The chat moved to a text model while this lane worked: what still waits goes to its
        // actor, which starts the text model.
        if !picture_chat(rt, chat_id) {
            {
                let mut map = lanes().lock().unwrap();
                if ran {
                    settle(rt, chat_id, last_stopped);
                }
                map.remove(chat_id);
            }
            if let Err(e) = rt.command(chat_id, crate::actor::Cmd::Dispatch(sub.id.clone())) {
                log::warn!(
                    "chat {chat_id}: a message could not go to the text model: {}",
                    e.message
                );
            }
            // The rest follow in order.
            for more in saved_after(rt, chat_id, &sub.id) {
                if rt
                    .command(chat_id, crate::actor::Cmd::Dispatch(more))
                    .is_err()
                {
                    break;
                }
            }
            return;
        }
        ran = true;
        last_stopped = run_one(rt, chat_id, &sub, &stop, seam.as_ref(), making);
        if last_stopped {
            if let Some(l) = lanes().lock().unwrap().get_mut(chat_id) {
                l.stopped = true;
            }
        }
    }
}

/// The messages saved after `after` and still waiting, oldest first.
fn saved_after(rt: &ChatRuntime, chat_id: &str, after: &str) -> Vec<String> {
    rt.db()
        .snapshot(|t| {
            let mut st = t.prepare(
                "SELECT s.id FROM submissions s, submissions a
                 WHERE a.id = ?2 AND s.chat_id = ?1 AND s.state = 'saved' AND s.id <> a.id
                   AND (s.created_at > a.created_at OR (s.created_at = a.created_at AND s.id > a.id))
                 ORDER BY s.created_at, s.id",
            )?;
            let rows = st.query_map([chat_id, after], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default()
}

fn row(source_key: String, role: &'static str, text: String, details: Value) -> RowWrite {
    RowWrite {
        source_key,
        role,
        text,
        thinking: String::new(),
        tool_name: None,
        tool_call_id: None,
        status: "complete",
        timestamp: helm_core::now_ms(),
        details,
        entry_id: None,
        parent_id: None,
    }
}

fn notice(text: &str) -> RowWrite {
    row(
        format!("c:{}", uuid::Uuid::new_v4()),
        "context",
        text.to_owned(),
        json!({"contextKind": ContextKind::Notice}),
    )
}

/// Write rows into the chat's transcript and tell the window.
fn write_rows(rt: &ChatRuntime, chat_id: &str, rows: &[RowWrite]) {
    let artifacts = rt.sh.cfg.artifacts();
    let written = rt.db().write(|tx| {
        for r in rows {
            session_log::upsert_row(tx, &artifacts, chat_id, r, rt.clock().next())?;
        }
        Ok::<_, rusqlite::Error>(())
    });
    if let Err(e) = written {
        log::warn!("chat {chat_id}: picture rows not written: {e}");
        return;
    }
    let keys: Vec<&str> = rows.iter().map(|r| r.source_key.as_str()).collect();
    let rows: Vec<MessageRow> = rt
        .db()
        .snapshot(|t| {
            let mut v = Vec::new();
            for k in &keys {
                if let Some(r) = store::message_by_key(t, chat_id, k)? {
                    v.push(r);
                }
            }
            Ok::<_, rusqlite::Error>(v)
        })
        .unwrap_or_default();
    if !rows.is_empty() {
        rt.sh.events.emit(
            ChatEvent::Message {
                chat_id: chat_id.to_owned(),
                revision: rt.clock().next(),
                rows,
            }
            .to_app_event(),
        );
    }
}

/// Set the chat's status, and tell the window, the attention summary and the build queue.
fn set_status(rt: &ChatRuntime, chat_id: &str, status: ChatStatus, completion: bool) {
    let now = helm_core::now_ms();
    let done = rt
        .db()
        .write(|tx| {
            store::set_status(tx, chat_id, status, None, now)?;
            if status.is_busy() || status == ChatStatus::Stopped {
                crate::manage::drop_completion(tx, chat_id)?;
            }
            if completion {
                return crate::manage::record_completion(tx, chat_id, now);
            }
            Ok(None)
        })
        .ok()
        .flatten();
    if let Some(c) = done {
        rt.sh
            .events
            .emit(ChatEvent::Completion { completion: c }.to_app_event());
    }
    crate::submit::emit_chat(rt, chat_id);
    crate::attention::publish(&rt.sh);
    rt.sh.build_queue_poke.notify_one();
}

/// The line under the chat's title while it works, or none.
fn show_line(rt: &ChatRuntime, chat_id: &str, line: Option<&str>, since: i64) {
    let rev = rt.clock().next();
    let thread = rt
        .db()
        .snapshot(|tx| match store::get_chat(tx, chat_id, rev)? {
            Some(chat) => crate::ops::stored_thread(tx, &chat, rev).map(Some),
            None => Ok(None),
        })
        .ok()
        .flatten();
    let Some(mut thread) = thread else { return };
    thread.loading = line.map(|text| LocalLoading {
        text: text.to_owned(),
        started_at: since,
    });
    rt.sh.events.emit(
        ChatEvent::Thread {
            chat_id: chat_id.to_owned(),
            thread,
        }
        .to_app_event(),
    );
}

/// One message: its row, the card made ready, the picture, and the reply. Answers whether the
/// person stopped it.
fn run_one(
    rt: &ChatRuntime,
    chat_id: &str,
    sub: &Submission,
    stop: &Arc<AtomicBool>,
    seam: Option<&Arc<dyn Pictures>>,
    making: &Making,
) -> bool {
    let model = rt
        .db()
        .snapshot(|t| store::get_chat(t, chat_id, 0))
        .ok()
        .flatten()
        .and_then(|c| c.model)
        .and_then(|m| crate::local::picture_split(&m).map(str::to_owned));
    // The message is taken: it shows as the person's row, no longer as waiting.
    let mut details = json!({"submissionId": sub.id, "mode": sub.mode});
    if sub.origin != SubmissionOrigin::Typed {
        details["origin"] = json!(sub.origin);
    }
    if let Some(k) = sub.kind {
        details["kind"] = json!(k);
    }
    let taken = rt.db().write(|tx| {
        tx.execute(
            "UPDATE submissions SET state = 'delivered' WHERE id = ?1 AND state = 'saved'",
            [&sub.id],
        )
    });
    if !matches!(taken, Ok(1)) {
        // Taken back (withdrawn) in the meantime: nothing to do.
        return false;
    }
    write_rows(
        rt,
        chat_id,
        &[row(
            format!("u:{}", sub.id),
            "user",
            sub.text.clone(),
            details,
        )],
    );
    crate::submit::emit_pending(rt, chat_id);
    set_status(rt, chat_id, ChatStatus::Running, false);
    let since = helm_core::now_ms();
    let name = model
        .as_deref()
        .map(|m| model_name(seam, m))
        .unwrap_or_default();
    let count = rt
        .db()
        .write(|tx| pin_count(tx, chat_id, helm_core::now_ms()))
        .unwrap_or(DEFAULT_COUNT);
    show_line(
        rt,
        chat_id,
        Some(&if count == 1 {
            format!("Making a picture with {name}…")
        } else {
            format!("Making {count} pictures with {name}…")
        }),
        since,
    );
    let round = Round {
        rt,
        chat_id,
        sub_id: &sub.id,
        since,
        state: Mutex::new(RoundState::default()),
    };
    let outcome: Result<PictureMade, String> = match (seam, model.as_deref()) {
        (None, _) => Err(NOT_AVAILABLE.to_owned()),
        (Some(_), None) => Err("This chat's picture model is not valid; pick another.".to_owned()),
        (Some(p), Some(m)) => {
            // The graphics card: the loaded text models go first, and the chat says which.
            if let Some(local) = rt.local_models() {
                let lines = local.make_room_for_pictures(chat_id, &name);
                if !lines.is_empty() {
                    let rows: Vec<RowWrite> = lines.iter().map(|l| notice(l)).collect();
                    write_rows(rt, chat_id, &rows);
                }
            }
            making.named(&name);
            // A message another chat or Helm sent carries its header in front; the picture is made
            // of the words after it, not of the header.
            let ask = PictureAsk {
                model: m,
                prompt: crate::titles::unframed(&sub.text),
                count,
            };
            p.make(ask, stop, &round)
        }
    };
    show_line(rt, chat_id, None, since);
    let stopped = stop.load(Ordering::SeqCst);
    let mut rows = Vec::new();
    let (shown, unshown) = round.finish(match (&outcome, stopped) {
        (Ok(_), _) => PictureRoundState::Done,
        (Err(_), true) => PictureRoundState::Stopped,
        (Err(_), false) => PictureRoundState::Failed,
    });
    match outcome {
        Ok(made) => match unshown {
            Some(why) => rows.push(row(format!("a:{}", sub.id), "assistant", why, json!({}))),
            None => {
                if let Some(n) = &made.note {
                    rows.push(notice(n));
                }
            }
        },
        Err(why) => rows.push(row(
            format!("a:{}", sub.id),
            "assistant",
            match (stopped, shown) {
                (true, 0) => STOPPED_LINE.to_owned(),
                (true, _) => STOPPED_SOME_LINE.to_owned(),
                (false, _) => why,
            },
            json!({}),
        )),
    }
    write_rows(rt, chat_id, &rows);
    let _ = rt.db().write(|tx| {
        tx.execute(
            "UPDATE submissions SET state = 'complete' WHERE id = ?1",
            [&sub.id],
        )
    });
    stopped
}

/// A round's gallery as it fills: the plan, the gallery once started, and each picture's file.
#[derive(Default)]
struct RoundState {
    plan: Option<PicturePlan>,
    gallery: Option<String>,
    files: Vec<Option<String>>,
    /// Why the first picture that was saved could not be shown, if one could not.
    unshown: Option<String>,
    /// When each picture's last preview frame went to the window.
    previews: HashMap<usize, std::time::Instant>,
}

/// One message's pictures, reported by the image generation service as they come: the gallery row
/// is written when the jobs start, with a waiting place for each picture, and written again as
/// each one lands, so the card fills picture by picture.
struct Round<'a> {
    rt: &'a ChatRuntime,
    chat_id: &'a str,
    sub_id: &'a str,
    since: i64,
    state: Mutex<RoundState>,
}

/// Preview frames of one picture go to the window at most this often.
const PREVIEW_EVERY: std::time::Duration = std::time::Duration::from_millis(500);
/// A picture's caption: the start of the prompt (seed and size stay in the row's details).
const CAPTION_BYTES: usize = 80;

fn caption(prompt: &str) -> String {
    let start = session_log::cut(prompt, CAPTION_BYTES);
    if start.len() < prompt.len() {
        format!("{}\u{2026}", start.trim_end())
    } else {
        start.to_owned()
    }
}

impl Round<'_> {
    /// The gallery row as it stands: `{galleryId, count}` as its text, and the round in
    /// `details.picture` (see [`picture_details`]).
    fn write(&self, st: &RoundState, state: PictureRoundState) {
        let (Some(plan), Some(gallery)) = (&st.plan, &st.gallery) else {
            return;
        };
        let text = json!({"galleryId": gallery, "count": plan.seeds.len()}).to_string();
        let mut r = row(
            format!("p:{}", self.sub_id),
            "toolResult",
            text,
            json!({
                "toolSource": {"kind": "host", "server": "Helm", "tool": GALLERY_TOOL},
                "toolArgs": json!({"title": plan.title}).to_string(),
                "picture": picture_details(plan, &st.files, state),
            }),
        );
        r.tool_name = Some(format!("mcp__helm__{GALLERY_TOOL}"));
        r.tool_call_id = Some(format!("picture-{}", self.sub_id));
        write_rows(self.rt, self.chat_id, &[r]);
    }

    /// The round is over: the row's last write, with its outcome (`done`, `stopped` or `failed`;
    /// a picture that never came reads as missing). Answers how many pictures are shown, and a
    /// sentence for the chat when pictures were saved but none could be shown.
    fn finish(&self, state: PictureRoundState) -> (usize, Option<String>) {
        let st = self.state.lock().unwrap();
        self.write(&st, state);
        let shown = st.files.iter().filter(|f| f.is_some()).count();
        (shown, st.unshown.clone().filter(|_| shown == 0))
    }
}

impl PictureEvents for Round<'_> {
    fn note(&self, line: &str) {
        show_line(self.rt, self.chat_id, Some(line), self.since);
    }

    fn planned(&self, plan: &PicturePlan) {
        let mut st = self.state.lock().unwrap();
        match crate::shown_images::start_gallery(
            self.rt.db(),
            self.chat_id,
            &plan.title,
            plan.seeds.len(),
        ) {
            Ok(id) => st.gallery = Some(id),
            Err(e) => {
                log::warn!(
                    "chat {}: the picture gallery could not be started: {}",
                    self.chat_id,
                    e.message
                );
                st.unshown = Some(format!(
                    "The pictures could not be shown in the chat: {}",
                    e.message
                ));
            }
        }
        st.plan = Some(plan.clone());
        st.files = vec![None; plan.seeds.len()];
        self.write(&st, PictureRoundState::Making);
    }

    fn landed(&self, index: usize, path: &Path) {
        let mut st = self.state.lock().unwrap();
        let file = path.to_string_lossy().into_owned();
        let stored = match (&st.plan, &st.gallery, self.rt.sh.host.get()) {
            _ if index >= st.files.len() => return,
            (Some(plan), Some(gallery), Some(host)) => crate::shown_images::add_to_gallery(
                &host.ctx,
                self.chat_id,
                gallery,
                index,
                &file,
                &caption(&plan.prompt),
            )
            .map_err(|e| e.message),
            (_, None, _) => return,
            _ => Err("the chat view is not ready".to_owned()),
        };
        match stored {
            Ok(()) => {
                st.files[index] = Some(file);
                self.write(&st, PictureRoundState::Making);
            }
            Err(why) => {
                log::warn!("chat {}: a picture could not be shown: {why}", self.chat_id);
                if st.unshown.is_none() {
                    st.unshown = Some(format!(
                        "The pictures were saved ({file}) but could not be shown in the chat: {why}"
                    ));
                }
            }
        }
    }

    fn preview(&self, index: usize, mime: &str, bytes: &[u8]) {
        let gallery = {
            let mut st = self.state.lock().unwrap();
            let Some(gallery) = st.gallery.clone() else {
                return;
            };
            // Only for a picture still to come.
            if st.files.get(index).is_none_or(Option::is_some) {
                return;
            }
            let now = std::time::Instant::now();
            if st
                .previews
                .get(&index)
                .is_some_and(|at| now.duration_since(*at) < PREVIEW_EVERY)
            {
                return;
            }
            st.previews.insert(index, now);
            gallery
        };
        use base64::Engine as _;
        self.rt.sh.events.emit(
            ChatEvent::PicturePreview {
                chat_id: self.chat_id.to_owned(),
                gallery_id: gallery,
                index: index as u32,
                mime: mime.to_owned(),
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
            }
            .to_app_event(),
        );
    }
}

/// A round as its gallery row's `details.picture` holds it ([`PictureRound`]). A slot is ready
/// (its picture is in the gallery at the same index), waiting while the round makes pictures, and
/// missing once the round ended without it. `files` lists the ready pictures in order, for the
/// hand-over to a text model.
fn picture_details(
    plan: &PicturePlan,
    files: &[Option<String>],
    state: PictureRoundState,
) -> Value {
    let slots = plan
        .seeds
        .iter()
        .enumerate()
        .map(|(i, seed)| {
            let file = files.get(i).cloned().flatten();
            PictureSlot {
                index: i as u32,
                seed: *seed,
                state: match (&file, state) {
                    (Some(_), _) => PictureSlotState::Ready,
                    (None, PictureRoundState::Making) => PictureSlotState::Waiting,
                    (None, _) => PictureSlotState::Missing,
                },
                file,
            }
        })
        .collect();
    let round = PictureRound {
        prompt: plan.prompt.clone(),
        count: plan.seeds.len() as u32,
        size: Some(PictureSize {
            width: plan.width,
            height: plan.height,
        }),
        seeds: plan.seeds.clone(),
        files: files.iter().flatten().cloned().collect(),
        slots,
        state: Some(state),
    };
    serde_json::to_value(round).unwrap_or(Value::Null)
}

// ---- how many pictures a message makes ----------------------------------------------------------

pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS picture_counts (
             chat_id     TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE,
             count       INTEGER NOT NULL,
             updated_at  INTEGER NOT NULL
         );",
    )
}

pub(crate) fn register(reg: &mut helm_ipc::OpRegistry) {
    use helm_ipc::OpClass;
    reg.blocking("picture_count_get", OpClass::Blocking, picture_count_get)
        .blocking("picture_count_set", OpClass::Maintenance, picture_count_set);
}

/// The chat's count, else the last count used in any chat, else [`DEFAULT_COUNT`].
fn count_of(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<u32> {
    let own: Option<i64> = tx
        .query_row(
            "SELECT count FROM picture_counts WHERE chat_id = ?1",
            [chat_id],
            |r| r.get(0),
        )
        .optional()?;
    let n = match own {
        Some(n) => Some(n),
        None => tx
            .query_row(
                "SELECT count FROM picture_counts ORDER BY updated_at DESC, chat_id LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?,
    };
    Ok(n.map_or(DEFAULT_COUNT, |n| {
        n.clamp(MIN_COUNT.into(), MAX_COUNT.into()) as u32
    }))
}

/// A round is starting: the chat keeps the count it uses from now on (one it inherited becomes
/// its own), and it is the last count used. Answers the count.
fn pin_count(tx: &Transaction<'_>, chat_id: &str, now: i64) -> rusqlite::Result<u32> {
    let n = count_of(tx, chat_id)?;
    tx.execute(
        "INSERT INTO picture_counts(chat_id, count, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(chat_id) DO UPDATE SET updated_at = excluded.updated_at",
        params![chat_id, n, now],
    )?;
    Ok(n)
}

fn count_view(n: u32) -> Value {
    json!({"count": n, "min": MIN_COUNT, "max": MAX_COUNT})
}

fn chat_arg(args: &Value) -> Result<String, helm_ipc::ApiError> {
    args.get("chatId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| helm_ipc::ApiError::bad_args("chatId is required."))
}

fn chat_known(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM chats WHERE id = ?1)",
        [chat_id],
        |r| r.get(0),
    )
}

/// `picture_count_get {chatId}` -> `{count, min, max}`.
fn picture_count_get(ctx: &helm_ipc::OpCtx, args: Value) -> Result<Value, helm_ipc::ApiError> {
    let chat_id = chat_arg(&args)?;
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let n = db
        .snapshot(|tx| {
            if !chat_known(tx, &chat_id)? {
                return Ok(None);
            }
            count_of(tx, &chat_id).map(Some)
        })
        .map_err(crate::ops::sql)?
        .ok_or_else(crate::ops::not_found)?;
    Ok(count_view(n))
}

/// `picture_count_set {chatId, count}` -> `{count, min, max}`: how many pictures each of the
/// chat's messages makes from now on, and the count a new picture chat starts with.
fn picture_count_set(ctx: &helm_ipc::OpCtx, args: Value) -> Result<Value, helm_ipc::ApiError> {
    let chat_id = chat_arg(&args)?;
    let n = args
        .get("count")
        .and_then(Value::as_u64)
        .filter(|n| (u64::from(MIN_COUNT)..=u64::from(MAX_COUNT)).contains(n))
        .ok_or_else(|| {
            helm_ipc::ApiError::bad_args(format!(
                "count must be a whole number from {MIN_COUNT} to {MAX_COUNT}."
            ))
        })? as u32;
    let db = ctx.services.need::<helm_core::db::Database>()?;
    let known = db
        .write(|tx| {
            if !chat_known(tx, &chat_id)? {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO picture_counts(chat_id, count, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(chat_id) DO UPDATE SET count = excluded.count,
                     updated_at = excluded.updated_at",
                params![chat_id, n, helm_core::now_ms()],
            )?;
            Ok::<_, rusqlite::Error>(true)
        })
        .map_err(crate::ops::sql)?;
    if !known {
        return Err(crate::ops::not_found());
    }
    Ok(count_view(n))
}

/// What the chat says when the person stopped its picture.
pub const STOPPED_LINE: &str = "Stopped before the picture was finished.";
/// What the chat says when the person stopped a round after some of its pictures were made.
pub const STOPPED_SOME_LINE: &str = "Stopped before the rest of the pictures were finished.";
/// What a picture chat says when Helm closed while it worked.
pub const CLOSED_LINE: &str = "Helm closed before the picture was finished.";

/// At start: a picture chat the last run left working (a picture being made when Helm closed) is
/// settled as stopped, with a plain line as its reply, and the message it was working on is done.
/// No continuation is sent to it: its messages still waiting go to its lane as usual.
pub(crate) fn settle_after_restart(rt: &ChatRuntime) {
    let left: Vec<(String, Option<String>)> = rt
        .db()
        .snapshot(|t| {
            let mut st = t.prepare(
                "SELECT c.id, (SELECT s.id FROM submissions s WHERE s.chat_id = c.id
                                 AND s.state = 'delivered' ORDER BY s.created_at DESC, s.id DESC
                                 LIMIT 1)
                 FROM chats c
                 WHERE COALESCE(c.provider, '') = ?1 AND c.archived = 0
                   AND c.status IN ('starting', 'running', 'stopping')",
            )?;
            let rows = st.query_map([crate::local::PICTURE_PROVIDER], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default();
    for (chat_id, sub) in left {
        let key = match &sub {
            Some(id) => format!("a:{id}"),
            None => format!("a:{}", uuid::Uuid::new_v4()),
        };
        write_rows(
            rt,
            &chat_id,
            &[row(key, "assistant", CLOSED_LINE.to_owned(), json!({}))],
        );
        let _ = rt.db().write(|tx| {
            close_open_rounds(tx, &chat_id)?;
            tx.execute(
                "UPDATE submissions SET state = 'complete' WHERE chat_id = ?1 AND state = 'delivered'",
                [&chat_id],
            )
        });
        set_status(rt, &chat_id, ChatStatus::Stopped, false);
    }
}

/// A round Helm closed in the middle of reads as stopped, its pictures still to come as missing,
/// so the card stops waiting for them.
fn close_open_rounds(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<()> {
    let open: Vec<(i64, String)> = {
        let mut st = tx.prepare(
            "SELECT id, json_extract(details, '$.picture') FROM messages
             WHERE chat_id = ?1 AND role = 'toolResult'
               AND json_extract(details, '$.picture.state') = 'making'",
        )?;
        let rows = st.query_map([chat_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (id, picture) in open {
        let Ok(mut round) = serde_json::from_str::<PictureRound>(&picture) else {
            continue;
        };
        round.state = Some(PictureRoundState::Stopped);
        for slot in &mut round.slots {
            if slot.state == PictureSlotState::Waiting {
                slot.state = PictureSlotState::Missing;
            }
        }
        let value = serde_json::to_string(&round).unwrap_or_default();
        tx.execute(
            "UPDATE messages SET details = json_set(details, '$.picture', json(?2)) WHERE id = ?1",
            params![id, value],
        )?;
    }
    Ok(())
}

/// The lane is done: the chat is idle with its unread mark, or stopped.
fn settle(rt: &ChatRuntime, chat_id: &str, stopped: bool) {
    if stopped {
        set_status(rt, chat_id, ChatStatus::Stopped, false);
    } else {
        set_status(rt, chat_id, ChatStatus::Idle, true);
    }
}

/// `chat_stop` for a picture chat: end the picture being made. `resend` false (a stop on Helm's
/// own account) also puts the messages still waiting back in the draft. `None` when the chat is
/// not a picture chat, so the caller stops it the usual way.
pub(crate) fn stop(rt: &ChatRuntime, chat_id: &str, resend: bool) -> Option<ChatStatus> {
    if !picture_chat(rt, chat_id) {
        // A lane still finishing a picture after a switch to text is stopped all the same.
        if !lanes().lock().unwrap().contains_key(chat_id) {
            return None;
        }
    }
    let working = {
        let map = lanes().lock().unwrap();
        match map.get(chat_id) {
            Some(l) => {
                l.stop.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    };
    if !resend {
        let _ = rt.db().write(|tx| {
            let ids: Vec<(String, String)> = {
                let mut st = tx.prepare(
                    "SELECT id, text FROM submissions WHERE chat_id = ?1 AND state = 'saved'
                     ORDER BY created_at, id",
                )?;
                let rows = st.query_map([chat_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for (id, text) in ids {
                tx.execute(
                    "UPDATE submissions SET state = 'withdrawn' WHERE id = ?1",
                    [&id],
                )?;
                crate::attachments::unlink(tx, &id)?;
                crate::submit::text_to_draft(tx, chat_id, &text)?;
            }
            Ok::<_, rusqlite::Error>(())
        });
        crate::submit::emit_pending(rt, chat_id);
        crate::submit::emit_chat(rt, chat_id);
    }
    if working {
        set_status(rt, chat_id, ChatStatus::Stopping, false);
        return Some(ChatStatus::Stopping);
    }
    Some(
        rt.db()
            .snapshot(|t| store::get_chat(t, chat_id, 0))
            .ok()
            .flatten()
            .map(|c| c.status)
            .unwrap_or(ChatStatus::Idle),
    )
}

// ---- switching to a text model ------------------------------------------------------------------

/// The earlier picture rounds as reference for the text model a picture chat switches to: the
/// person's messages as they were, and each picture as a short line with its prompt. For a Claude
/// model (`files` true), which can open files on this PC, the line also says where the pictures
/// are saved. `None` when the chat has no rounds yet.
pub(crate) fn carry_text(
    tx: &Transaction<'_>,
    chat_id: &str,
    files: bool,
) -> rusqlite::Result<Option<String>> {
    let mut st = tx.prepare(
        "SELECT role, text, json_extract(details, '$.picture') FROM messages
         WHERE chat_id = ?1 AND active = 1 AND role IN ('user', 'assistant', 'toolResult')
         ORDER BY timestamp, id",
    )?;
    let rows: Vec<(String, String, Option<String>)> = st
        .query_map([chat_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut steps: Vec<String> = Vec::new();
    for (role, text, picture) in rows {
        match role.as_str() {
            "user" if !text.trim().is_empty() => steps.push(format!(
                "User: {}",
                session_log::cut(&text, crate::fork::CARRY_STEP)
            )),
            "toolResult" => {
                let Some(p) = picture.and_then(|p| serde_json::from_str::<Value>(&p).ok()) else {
                    continue;
                };
                let prompt = p["prompt"].as_str().unwrap_or("");
                let mut line = format!(
                    "Picture model: made a picture from the prompt \"{}\".",
                    session_log::cut(prompt.trim(), 2_000)
                );
                let saved: Vec<&str> = p["files"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if files && !saved.is_empty() {
                    line.push_str(&format!(
                        " Saved as {} (you can open it to look at it).",
                        saved.join(", ")
                    ));
                }
                steps.push(line);
            }
            "assistant" if !text.trim().is_empty() => steps.push(format!(
                "Picture model: no picture ({})",
                session_log::cut(text.trim(), 2_000)
            )),
            _ => {}
        }
    }
    if steps.is_empty() {
        return Ok(None);
    }
    let mut kept: Vec<&String> = Vec::new();
    let mut used = 0;
    for s in steps.iter().rev() {
        if used + s.len() > crate::fork::CARRY_BUDGET {
            break;
        }
        used += s.len();
        kept.push(s);
    }
    kept.reverse();
    let mut out = String::from(
        "Until this message this chat made pictures: each of the person's messages went to an \
         image model as the prompt, and the model answered with pictures. Those rounds are below, \
         as reference; you did not take part in them.\n\n",
    );
    let omitted = steps.len() - kept.len();
    if omitted > 0 {
        out.push_str(&format!("({omitted} earlier steps omitted.)\n\n"));
    }
    for s in kept {
        out.push_str(s);
        out.push_str("\n\n");
    }
    Ok(Some(out.trim_end().to_owned()))
}

/// Save the carry for the chat's next prompt (replacing any older one).
pub(crate) fn save_carry(tx: &Transaction<'_>, chat_id: &str, text: &str) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM fork_carry WHERE chat_id = ?1", [chat_id])?;
    tx.execute(
        "INSERT INTO fork_carry(chat_id, text) VALUES (?1, ?2)",
        params![chat_id, text],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_carry_holds_the_rounds_and_names_files_only_for_a_model_that_can_open_them() {
        let h = crate::ops::tests::harness();
        let db = h.db.clone();
        let cwd = h.work.to_string_lossy().into_owned();
        let chat = db
            .write(|tx| {
                let p = store::upsert_folder_project(tx, &cwd, 0)?;
                store::create_chat_in(tx, &p, Some("image/ming"), None, 0)
            })
            .unwrap();
        db.write(|tx| {
            for (i, (key, role, text, details)) in [
                ("u:1", "user", "a red fox in snow", json!({})),
                (
                    "p:1",
                    "toolResult",
                    "{\"galleryId\":\"g\",\"count\":1}",
                    json!({"picture": picture_details(
                        &PicturePlan {
                            title: "Ming-Image 0.2: a red fox in snow".into(),
                            prompt: "a red fox in snow".into(),
                            seeds: vec![7, 8],
                            width: 1024,
                            height: 1024,
                        },
                        &[Some("C:/pics/fox.png".into()), None],
                        PictureRoundState::Stopped,
                    )}),
                ),
                ("u:2", "user", "now a blue one", json!({})),
                ("a:2", "assistant", "ComfyUI does not answer.", json!({})),
            ]
            .into_iter()
            .enumerate()
            {
                let mut r = row(key.to_owned(), role, text.to_owned(), details);
                r.timestamp = i as i64;
                session_log::upsert_row(tx, &h.work, &chat, &r, 1)?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
        let claude = db
            .snapshot(|t| carry_text(t, &chat, true))
            .unwrap()
            .unwrap();
        for part in [
            "User: a red fox in snow",
            "made a picture from the prompt \"a red fox in snow\"",
            "Saved as C:/pics/fox.png",
            "User: now a blue one",
            "no picture (ComfyUI does not answer.)",
        ] {
            assert!(claude.contains(part), "{part}: {claude}");
        }
        let local = db
            .snapshot(|t| carry_text(t, &chat, false))
            .unwrap()
            .unwrap();
        assert!(local.contains("from the prompt \"a red fox in snow\""));
        assert!(!local.contains("C:/pics"), "{local}");
        assert_eq!(db.snapshot(|t| carry_text(t, "none", true)).unwrap(), None);
        // The round reads back whole through the row type the window gets, the picture that never
        // came marked missing; a row from before rounds had several pictures reads too.
        let round: MessageDetails = serde_json::from_str(
            &db.snapshot(|t| {
                t.query_row(
                    "SELECT details FROM messages WHERE chat_id = ?1 AND source_key = 'p:1'",
                    [&chat],
                    |r| r.get::<_, String>(0),
                )
            })
            .unwrap(),
        )
        .unwrap();
        let round = round.picture.unwrap();
        assert_eq!(
            (round.seeds, round.files, round.state),
            (
                vec![7, 8],
                vec!["C:/pics/fox.png".to_owned()],
                Some(PictureRoundState::Stopped)
            )
        );
        assert_eq!(
            round.slots.iter().map(|s| s.state).collect::<Vec<_>>(),
            [PictureSlotState::Ready, PictureSlotState::Missing]
        );
        let old: MessageDetails = serde_json::from_value(
            json!({"picture": {"prompt": "a fox", "files": ["C:/pics/a.png"]}}),
        )
        .unwrap();
        assert_eq!(old.picture.unwrap().files, ["C:/pics/a.png"]);
    }
}
