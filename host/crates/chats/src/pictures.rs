//! Picture chats, from the chats crate's side.
//!
//! A chat whose model is an image model (`image/<modelId>`, see [`crate::local::is_picture_model`])
//! is a picture chat: each message the person sends goes to the image model's ComfyUI workflow,
//! word for word, as the prompt, and the reply is the pictures it made, shown as a gallery card.
//! There is no system prompt, no rules, memories, skills or tools, and no effort: no worker and no
//! Claude Code process ever starts for a picture chat. The turn runs here, on the host:
//!
//! - **One lane per chat.** A message is saved like any other, then handed to the chat's lane
//!   instead of its actor. The lane takes the chat's saved messages one by one, oldest first, so a
//!   second message waits for the first picture. Across chats, the image generation service makes
//!   one picture at a time, so a picture chat may also wait for another chat's picture.
//! - **Status.** The chat shows as running while its lane works, with a line saying what it is
//!   doing ("Making a picture with …", "Starting ComfyUI…"), and finishes like any turn: idle, with
//!   the unread mark. Stop ends the picture being made (ComfyUI is told to drop the job), and the
//!   chat shows as stopped.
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
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// The tool a picture reply is drawn as: the gallery card the app already shows for pictures.
pub const GALLERY_TOOL: &str = "app_show_images";
/// The refusal when no image generation service is installed.
pub const NOT_AVAILABLE: &str = "Image generation is not available in this build of Helm.";
/// The refusal for a text chat that has started and is asked to move to an image model.
pub const TEXT_CHAT_REFUSAL: &str = "This chat already has a conversation, so it cannot become a picture chat. Start a new chat and pick the picture model there.";

/// The pictures one message made.
#[derive(Clone, Debug, PartialEq)]
pub struct PictureMade {
    /// The gallery's heading.
    pub title: String,
    /// Each saved file with its caption.
    pub pictures: Vec<(PathBuf, String)>,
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

    /// Blocking. Make the pictures for one message. `note` gets a short line when something slow
    /// starts; `stop` is set when the person presses Stop. An `Err` is the sentence the chat shows.
    fn make(
        &self,
        model: &str,
        prompt: &str,
        stop: &AtomicBool,
        note: &dyn Fn(&str),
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
pub(crate) fn is_picture_chat(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<bool> {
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
    show_line(
        rt,
        chat_id,
        Some(&format!("Making a picture with {name}…")),
        since,
    );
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
            let note = |line: &str| show_line(rt, chat_id, Some(line), since);
            // A message another chat or Helm sent carries its header in front; the picture is made
            // of the words after it, not of the header.
            p.make(m, crate::titles::unframed(&sub.text), stop, &note)
        }
    };
    show_line(rt, chat_id, None, since);
    let stopped = stop.load(Ordering::SeqCst);
    let mut rows = Vec::new();
    match outcome {
        Ok(made) => match show_gallery(rt, chat_id, &made) {
            Ok(gallery) => {
                let files: Vec<String> = made
                    .pictures
                    .iter()
                    .map(|(p, _)| p.to_string_lossy().into_owned())
                    .collect();
                let mut r = row(
                    format!("p:{}", sub.id),
                    "toolResult",
                    gallery.to_string(),
                    json!({
                        "toolSource": {"kind": "host", "server": "Helm", "tool": GALLERY_TOOL},
                        "toolArgs": json!({"title": made.title}).to_string(),
                        "picture": {"prompt": sub.text, "files": files},
                    }),
                );
                r.tool_name = Some(format!("mcp__helm__{GALLERY_TOOL}"));
                r.tool_call_id = Some(format!("picture-{}", sub.id));
                rows.push(r);
                if let Some(n) = &made.note {
                    rows.push(notice(n));
                }
            }
            Err(why) => rows.push(row(format!("a:{}", sub.id), "assistant", why, json!({}))),
        },
        Err(why) => rows.push(row(
            format!("a:{}", sub.id),
            "assistant",
            if stopped {
                crate::pictures::STOPPED_LINE.to_owned()
            } else {
                why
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

/// What the chat says when the person stopped its picture.
pub const STOPPED_LINE: &str = "Stopped before the picture was finished.";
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
            tx.execute(
                "UPDATE submissions SET state = 'complete' WHERE chat_id = ?1 AND state = 'delivered'",
                [&chat_id],
            )
        });
        set_status(rt, &chat_id, ChatStatus::Stopped, false);
    }
}

/// Store the saved pictures as the chat's gallery, through the same op an agent's gallery uses.
fn show_gallery(rt: &ChatRuntime, chat_id: &str, made: &PictureMade) -> Result<Value, String> {
    let paths: Vec<String> = made
        .pictures
        .iter()
        .map(|(p, _)| p.display().to_string())
        .collect();
    let Some(host) = rt.sh.host.get() else {
        return Err(format!(
            "The pictures were saved ({}) but could not be shown in the chat.",
            paths.join(", ")
        ));
    };
    let images: Vec<Value> = made
        .pictures
        .iter()
        .map(|(p, caption)| json!({"path": p.to_string_lossy(), "caption": caption}))
        .collect();
    crate::shown_images::shown_images_add(
        &host.ctx,
        json!({"chatId": chat_id, "title": made.title, "images": images}),
    )
    .map_err(|e| {
        format!(
            "The pictures were saved ({}) but could not be shown in the chat: {}",
            paths.join(", "),
            e.message
        )
    })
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
                    json!({"picture": {"prompt": "a red fox in snow", "files": ["C:/pics/fox.png"]}}),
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
    }
}
