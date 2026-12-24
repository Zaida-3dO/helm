//! One picture-chat message turned into pictures: the person's words go to the image model's
//! workflow as the prompt, word for word, and the pictures come back saved in the output folder.
//!
//! The turn runs in this order, and stops at the first step that refuses (each refusal is a plain
//! sentence the chat shows as its answer):
//!
//! 1. switched off, or the chat's image model is no longer listed: say so;
//! 2. one picture at a time: a second waits for the first (and can be stopped while it waits);
//! 3. a game holds the graphics card: say so; a local model being made ready for a turn: wait for
//!    it, since its memory may not show as used yet;
//! 4. ComfyUI does not answer at its address: start it when a program is set
//!    ([`crate::managed`]), else say how to start it;
//! 5. not enough graphics memory free to ComfyUI: say so with the figures, posting nothing;
//! 6. a round that starts from a picture, with a model that has an edit workflow, puts that
//!    picture in ComfyUI's input folder; tell the chat the round's plan (its seeds, so the gallery
//!    can show a place for each), then post one job per picture, each with its own seed; a graph
//!    ComfyUI refuses comes back with its node errors;
//! 7. wait for each job in turn, within a deadline per picture, stopping the rest if one fails,
//!    the deadline passes or the person presses Stop; after a Stop, a job ComfyUI still runs 10 s
//!    later (it ignores an interrupt while it loads a model) is ended by closing the ComfyUI Helm
//!    started, if it did;
//! 8. fetch each finished picture (PNG, JPEG or WebP only; the first a job saves),
//! 9. save it in the output folder without overwriting anything, and hand it to the chat at once;
//! 10. ask ComfyUI to unload its models, when the setting says so, whether the jobs worked or not.
//!
//! **Starting from a picture.** A round may start from a picture (one the person attached, one
//! they picked, or the last round's for a follow-up that changes it). The built-in Ming-Image
//! model has an edit workflow of its own, and any other model may name one: the picture is encoded
//! into the starting latent and the denoise says how much of it is redrawn. A model with no edit
//! workflow makes the round from the words alone, reusing the picture's seed for the first picture
//! when there is one (so the same words come out close to it), and says so when the person had
//! attached the picture.
//!
//! While the jobs run, ComfyUI's live preview frames (when its preview method is on) are read from
//! its websocket and passed to the chat ([`crate::preview`]). The chat shows the pictures as a
//! gallery card that fills as they land; that part lives with the chats.

use crate::comfy::{self, Comfy, NetError, Reply};
use crate::settings::{self, Settings};
use crate::workflow::{self, Fill};
use crate::{ImageGen, Limits};
pub use helm_chats::pictures::MAX_PROMPT;
use helm_chats::pictures::{PictureAsk, PictureEvents, PicturePlan, MAX_COUNT, MIN_COUNT};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MAX_TITLE: usize = 120;
/// Every picture is this size; a later version may let the chat choose.
pub const SIDE: u32 = 1_024;
/// Seeds stay within what a JavaScript number holds exactly, so they read back unchanged.
const MAX_SEED: u64 = (1 << 53) - 1;
/// Steps for a workflow whose model names no count of its own.
const DEFAULT_STEPS: u32 = 20;
/// Every how many empty looks at a job's history Helm checks it is still queued.
const QUEUE_CHECK_EVERY: u32 = 5;
/// How often a wait (for the picture lock, a loading model or a starting ComfyUI) looks again.
const WAIT_STEP: Duration = Duration::from_millis(250);
/// How long a picture waits for a local model that is being made ready for a turn.
const LOADING_WAIT: Duration = Duration::from_secs(180);
/// What the chat says when the person stopped the picture.
pub const STOPPED: &str = "Stopped before the picture was finished.";

/// What the graphics card is busy with, read from the local model servers before a picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CardState {
    /// A game from the user's list holds the card.
    pub game: bool,
    /// A local model is being started or loaded for a turn.
    pub loading: bool,
    /// Local models are set up on this PC.
    pub any_local: bool,
}

/// The pictures one message made.
#[derive(Clone, Debug, PartialEq)]
pub struct Made {
    /// The gallery's heading: the model and the start of the prompt.
    pub title: String,
    /// Each saved file, in order.
    pub pictures: Vec<PathBuf>,
    /// A sentence worth adding below the pictures, if any.
    pub note: Option<String>,
}

/// A short file-name-safe form of the prompt: small letters, digits and dashes.
pub(crate) fn slug(prompt: &str) -> String {
    let mut out = String::new();
    for c in prompt.chars() {
        if out.len() >= 40 {
            break;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        "picture".to_owned()
    } else {
        out.to_owned()
    }
}

fn random_seed() -> u64 {
    (uuid::Uuid::new_v4().as_u128() as u64) & MAX_SEED
}

/// The front matter a message can carry that is not the person's words for the picture: Helm's
/// frame in front of a message from another chat (a header line, a fixed paragraph, then a blank
/// line and the body), and the one-line notes Helm itself writes in front of a message (a finished
/// wait, an attention note). The picture is made of what is left; anything else stays the
/// message's own words.
pub(crate) fn prompt_words(text: &str) -> &str {
    let t = text.trim_start();
    // A message from another chat: the header line, the paragraph that follows it, a blank line,
    // then the body. A title may hold quotes itself, so the blank line is what ends the frame.
    if let Some(rest) = t.strip_prefix("[Message from another chat:") {
        if let Some((_, body)) = rest.split_once("\n\n") {
            let body = body.trim();
            if !body.is_empty() {
                return body;
            }
        }
    }
    // The notes Helm writes in front of a message: `[Wait finished] …` and `[Attention] …`, a few
    // lines with no blank line inside. Words after the first blank line are the message's own;
    // a note with nothing after it is left whole, so the picture still has words to work from.
    for p in ["[Wait finished]", "[Attention]"] {
        if let Some((_, body)) = t.strip_prefix(p).and_then(|rest| rest.split_once("\n\n")) {
            let body = body.trim();
            if !body.is_empty() {
                return body;
            }
        }
    }
    text
}

// ---- the work done off the async runtime -------------------------------------------------------

/// Everything the blocking part needs for one call.
struct Job<'a> {
    owner: &'a ImageGen,
    comfy: Comfy,
    base_url: String,
    graph: Value,
    model_name: String,
    title: String,
    prompt: String,
    negative: String,
    width: u32,
    height: u32,
    steps: u32,
    seeds: Vec<u64>,
    slug: String,
    out_dir: PathBuf,
    need_gb: u32,
    free_after: bool,
    any_local: bool,
    limits: Limits,
    /// The id ComfyUI's websocket knows this round by, so its preview frames reach only it.
    client_id: String,
    /// The picture the jobs start from, for an edit workflow: put in ComfyUI's input folder
    /// before the first job.
    start: Option<StartPicture>,
    stop: &'a AtomicBool,
    events: &'a dyn PictureEvents,
}

/// A picture a round starts from, read and checked before anything is contacted.
struct StartPicture {
    bytes: Vec<u8>,
    ext: &'static str,
    denoise: f64,
}

impl StartPicture {
    fn mime(&self) -> &'static str {
        match self.ext {
            "jpg" => "image/jpeg",
            "webp" => "image/webp",
            _ => "image/png",
        }
    }
}

/// One saved picture.
struct Saved {
    path: PathBuf,
}

/// Why a call failed, and whether a file was saved before it did.
struct Failure {
    msg: String,
    saved: bool,
}

fn fail(msg: impl Into<String>) -> Failure {
    Failure {
        msg: msg.into(),
        saved: false,
    }
}

fn unreachable_msg(base: &str) -> String {
    format!(
        "ComfyUI does not answer at {base}. Start ComfyUI, or set its program in Settings > Image generation so Helm can start it, then send the message again."
    )
}

impl Job<'_> {
    /// Steps 4 to 10. Nothing is posted until ComfyUI answers, the card has room and the folder is
    /// usable; once anything is posted, ComfyUI is asked to free the card on every way out.
    fn run(&self) -> Result<Vec<Saved>, Failure> {
        let stats = match self.comfy.get("/system_stats", self.limits.reach) {
            Ok(r) if r.ok() => r.body,
            _ => return Err(fail(unreachable_msg(&self.base_url))),
        };
        self.check_memory(&stats)?;
        self.ready_folder()?;
        // One round at a time holds the picture lock, so one name for the starting picture is
        // enough; ComfyUI reads a replaced file afresh (its Load Image node hashes the file).
        let image = match &self.start {
            Some(p) => self
                .comfy
                .upload_image(&format!("start.{}", p.ext), p.mime(), &p.bytes)
                .map_err(|e| match e {
                    NetError::Unreachable(_) => fail(unreachable_msg(&self.base_url)),
                    NetError::Other(m) => fail(format!(
                        "ComfyUI could not take the picture to start from: {m}."
                    )),
                })?,
            None => String::new(),
        };
        self.events.planned(&PicturePlan {
            title: self.title.clone(),
            prompt: self.prompt.clone(),
            seeds: self.seeds.clone(),
            width: self.width,
            height: self.height,
            started: self.start.is_some(),
        });
        let posted = Mutex::new(Vec::new());
        let done = AtomicBool::new(false);
        // The websocket opens before the first job goes in, so no frame of it is missed.
        let watch = crate::preview::connect(&self.base_url, &self.client_id, self.limits.reach);
        let events = self.events;
        let out = std::thread::scope(|scope| {
            if let Some(socket) = watch {
                let (posted, done) = (&posted, &done);
                scope.spawn(move || crate::preview::read(socket, posted, done, events));
            }
            let out = self.post_and_collect(&posted, &image);
            done.store(true, Ordering::SeqCst);
            out
        });
        let any_posted = !posted.lock().unwrap_or_else(|p| p.into_inner()).is_empty();
        if self.free_after && any_posted {
            self.comfy.free();
        }
        out
    }

    fn check_memory(&self, stats: &Value) -> Result<(), Failure> {
        let (_, card) = comfy::read_stats(stats);
        let Some(card) = card else {
            // No figures (a CPU device or an older ComfyUI): nothing to check against.
            return Ok(());
        };
        let need = u64::from(self.need_gb) * 1_073_741_824;
        if self.need_gb == 0 || card.free_to_comfy >= need {
            return Ok(());
        }
        let holder = if self.any_local {
            "another program, perhaps a local model that is answering another chat,"
        } else {
            "another program"
        };
        Err(fail(format!(
            "Not enough free graphics memory for {}: {} GB of {} GB is free to ComfyUI and it needs about {} GB, and {holder} holds the rest. Free the graphics card, or lower the memory figure in Settings > Image generation, then send the message again.",
            self.model_name,
            comfy::gb(card.free_to_comfy),
            comfy::gb(card.total),
            self.need_gb
        )))
    }

    fn ready_folder(&self) -> Result<(), Failure> {
        std::fs::create_dir_all(&self.out_dir).map_err(|e| {
            fail(format!(
                "The folder {} could not be made: {e}.",
                self.out_dir.display()
            ))
        })?;
        settings::folder_has_no_links(&self.out_dir)
            .map_err(|why| fail(format!("{} {why}", self.out_dir.display())))
    }

    /// Post a job per seed, then take each in turn: wait, fetch, save and hand it to the chat. A
    /// failure stops the jobs not yet done.
    fn post_and_collect(
        &self,
        posted: &Mutex<Vec<String>>,
        image: &str,
    ) -> Result<Vec<Saved>, Failure> {
        let list = || posted.lock().unwrap_or_else(|p| p.into_inner());
        for seed in &self.seeds {
            match self.post_one(*seed, image) {
                Ok(id) => list().push(id),
                Err(f) => {
                    let ids = list().clone();
                    self.comfy.cancel(&ids);
                    return Err(f);
                }
            }
        }
        let ids = list().clone();
        let mut saved = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            let result = self
                .wait(id)
                .and_then(|entry| self.fetch_and_save(&entry, self.seeds[i]));
            match result {
                Ok(s) => {
                    self.events.landed(i, &s.path);
                    saved.push(s);
                }
                Err(mut f) => {
                    let rest = &ids[i..];
                    self.comfy.cancel(rest);
                    if self.stop.load(Ordering::SeqCst) {
                        self.see_it_stop(rest);
                    }
                    f.saved = !saved.is_empty();
                    return Err(f);
                }
            }
        }
        Ok(saved)
    }

    /// After a Stop: ComfyUI was told to drop the jobs. One it still runs or holds after the
    /// grace time (an interrupt is ignored while it loads a model) is ended by closing the ComfyUI
    /// Helm started; one the user started is left as it is.
    fn see_it_stop(&self, ids: &[String]) {
        let until = Instant::now() + self.limits.stop_grace;
        loop {
            // A ComfyUI that no longer answers holds nothing.
            let held = ids.iter().any(|id| self.queued(id).unwrap_or(false));
            if !held {
                return;
            }
            if Instant::now() >= until {
                break;
            }
            std::thread::sleep(self.limits.poll);
        }
        if self.owner.started_comfy() {
            self.events
                .note("ComfyUI did not let go of the picture, so Helm is closing it…");
            self.owner.end_started();
        }
    }

    fn post_one(&self, seed: u64, image: &str) -> Result<String, Failure> {
        let prefix = format!("helm/{}", self.slug);
        let graph = workflow::fill(
            &self.graph,
            &Fill {
                prompt: &self.prompt,
                negative: &self.negative,
                width: self.width,
                height: self.height,
                seed,
                steps: self.steps,
                prefix: &prefix,
                image,
                denoise: self.start.as_ref().map_or(1.0, |p| p.denoise),
            },
        );
        let id = uuid::Uuid::new_v4().to_string();
        let body = json!({"prompt": graph, "prompt_id": id, "client_id": self.client_id});
        let reply: Reply =
            self.comfy
                .post("/prompt", &body, comfy::MANAGE)
                .map_err(|e| match e {
                    NetError::Unreachable(_) => fail(unreachable_msg(&self.base_url)),
                    NetError::Other(m) => fail(format!("ComfyUI could not take the job: {m}")),
                })?;
        if reply.status == 400 {
            return Err(fail(format!(
                "ComfyUI refused the workflow: {}",
                comfy::graph_refusal(&reply.body)
            )));
        }
        if !reply.ok() {
            return Err(fail(format!(
                "ComfyUI answered {} when given the job.",
                reply.status
            )));
        }
        Ok(reply.body["prompt_id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or(id))
    }

    /// Wait for one job's history entry, within the deadline for one picture (counted from when
    /// the job before it finished, since ComfyUI runs them one after another). On a failure the
    /// caller stops this job and the ones after it.
    fn wait(&self, id: &str) -> Result<Value, Failure> {
        let deadline = Instant::now() + self.limits.deadline;
        let mut empty = 0u32;
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return Err(fail(STOPPED));
            }
            if Instant::now() >= deadline {
                return Err(fail(format!(
                    "The picture was not ready within {} s, so Helm stopped the job. A first picture loads the model from disk and can take a while: send the message again.",
                    self.limits.deadline.as_secs()
                )));
            }
            if let Some(entry) = self.history(id)? {
                if entry["status"]["status_str"].as_str() == Some("error") {
                    return Err(fail(format!(
                        "ComfyUI could not make the picture: {}",
                        comfy::execution_error(&entry)
                    )));
                }
                let done = entry["status"]["completed"].as_bool() == Some(true)
                    || entry["status"]["status_str"].as_str() == Some("success");
                if done {
                    return Ok(entry);
                }
            } else {
                empty += 1;
                // A job that is in neither the queue nor the history was dropped (ComfyUI was
                // restarted, or someone cleared its queue). The history is read once more first,
                // since the job may have finished between the two looks.
                if empty.is_multiple_of(QUEUE_CHECK_EVERY)
                    && !self.queued(id)?
                    && self.history(id)?.is_none()
                {
                    return Err(fail("ComfyUI dropped the job before it finished."));
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(self.limits.poll.min(left));
        }
    }

    fn history(&self, id: &str) -> Result<Option<Value>, Failure> {
        let r = self
            .comfy
            .get(&format!("/history/{id}"), comfy::MANAGE)
            .map_err(|e| {
                fail(format!(
                    "ComfyUI stopped answering while making the picture: {e}."
                ))
            })?;
        Ok(r.body.get(id).filter(|e| e.is_object()).cloned())
    }

    fn queued(&self, id: &str) -> Result<bool, Failure> {
        let r = self.comfy.get("/queue", comfy::MANAGE).map_err(|e| {
            fail(format!(
                "ComfyUI stopped answering while making the picture: {e}."
            ))
        })?;
        let has = |k: &str| {
            r.body[k]
                .as_array()
                .is_some_and(|q| q.iter().any(|j| j[1].as_str() == Some(id)))
        };
        Ok(has("queue_running") || has("queue_pending"))
    }

    /// The job's picture: the first one it saved (a job is one picture of the round; a workflow
    /// that saves more per job shows the first), fetched and saved in the output folder.
    fn fetch_and_save(&self, entry: &Value, seed: u64) -> Result<Saved, Failure> {
        let outputs = entry["outputs"].as_object().cloned().unwrap_or_default();
        let first = outputs
            .values()
            .flat_map(|out| out["images"].as_array().cloned().unwrap_or_default())
            .find(|img| img["type"].as_str() == Some("output"));
        let Some(img) = first else {
            return Err(fail(
                "ComfyUI finished the job but saved no picture: the workflow needs a Save Image node.",
            ));
        };
        let name = img["filename"].as_str().unwrap_or("");
        let sub = img["subfolder"].as_str().unwrap_or("");
        let bytes = self
            .comfy
            .view(name, sub, "output")
            .map_err(|e| fail(format!("The finished picture could not be fetched: {e}.")))?;
        let ext = picture_kind(&bytes).ok_or_else(|| {
            fail(format!(
                "ComfyUI's file {name} is not a PNG, JPEG or WebP picture."
            ))
        })?;
        let path = save_new(&self.out_dir, &format!("{}-{seed}", self.slug), ext, &bytes).map_err(
            |e| {
                fail(format!(
                    "The picture could not be saved in {}: {e}.",
                    self.out_dir.display()
                ))
            },
        )?;
        Ok(Saved { path })
    }
}

/// The file ending for a picture's first bytes, or `None` when it is not one Helm shows.
pub(crate) fn picture_kind(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// Write `bytes` as `<stem>.<ext>` in `dir`, or `<stem>-2.<ext>`, `-3`... when the name is taken.
/// The bytes go to a temporary name first and are renamed into place, so a half-written file
/// never carries the final name.
fn save_new(dir: &Path, stem: &str, ext: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    let tmp = dir.join(format!(".{stem}-{}.part", uuid::Uuid::new_v4().simple()));
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    for n in 1..1_000 {
        let name = if n == 1 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}-{n}.{ext}")
        };
        let path = dir.join(name);
        if std::fs::symlink_metadata(&path).is_ok() {
            continue;
        }
        return match std::fs::rename(&tmp, &path) {
            Ok(()) => Ok(path),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e)
            }
        };
    }
    let _ = std::fs::remove_file(&tmp);
    Err(std::io::Error::other("too many pictures with that name"))
}

// ---- one message ------------------------------------------------------------------------------

impl ImageGen {
    /// Blocking. Make the pictures for one message of a picture chat: `ask.model` is the image
    /// model's id in the settings, `ask.prompt` the person's words as they wrote them, `ask.count`
    /// how many pictures (each from its own seed). `events` hears a short line when something slow
    /// starts (waiting for another picture, starting ComfyUI), the round's plan just before its
    /// jobs go in, and each picture as it is saved; `stop` set by the chat's Stop ends the wait or
    /// the jobs. An `Err` is the sentence the chat shows.
    pub fn make_picture(
        &self,
        ask: PictureAsk<'_>,
        stop: &AtomicBool,
        events: &dyn PictureEvents,
    ) -> Result<Made, String> {
        let note = |line: &str| events.note(line);
        let s: Settings = self.settings();
        if !s.enabled {
            return Err("Image generation is switched off in Settings > Image generation, so no picture was made.".to_owned());
        }
        let model = s.model(Some(ask.model))?.clone();
        // Front matter a message carries is not part of the picture: it is left out of the prompt.
        let prompt = prompt_words(ask.prompt).trim();
        if prompt.is_empty() {
            return Err(
                "There is nothing to make a picture of: write what the picture should show."
                    .to_owned(),
            );
        }
        if prompt.chars().count() > MAX_PROMPT {
            return Err(format!(
                "That message is longer than {MAX_PROMPT} characters, which is more than a picture prompt may be. Send a shorter one."
            ));
        }
        if prompt.chars().any(helm_core::hidden::is_hidden_char) {
            return Err("That message holds invisible or direction-changing characters, which a picture prompt may not. Send it again without them.".to_owned());
        }
        // A round that starts from a picture uses the model's edit workflow when it has one.
        let edit_graph = match ask.start {
            None => None,
            Some(_) if model.workflow.is_empty() => Some(workflow::builtin_edit()),
            Some(_) if !model.edit_workflow.is_empty() => {
                Some(workflow::read_edit_file(&model.edit_workflow)?)
            }
            Some(_) => None,
        };
        let start = match (ask.start, &edit_graph) {
            (Some(p), Some(_)) => Some(read_start(p.file, p.denoise)?),
            _ => None,
        };
        let graph = match edit_graph {
            Some(g) => g,
            None if model.workflow.is_empty() => workflow::builtin(),
            None => workflow::read_file(&model.workflow)?,
        };
        let seeded = workflow::mentions(&graph, "seed");
        // A workflow that takes no seed makes the same picture every time: one is enough.
        let count = if seeded {
            ask.count.clamp(MIN_COUNT, MAX_COUNT)
        } else {
            1
        };
        let mut seeds: Vec<u64> = Vec::with_capacity(count as usize);
        // No edit workflow: the picture's own seed makes the first picture, so the same words
        // come out close to it.
        if start.is_none() {
            if let Some(seed) = ask.start.and_then(|p| p.seed) {
                seeds.push(seed & MAX_SEED);
            }
        }
        while seeds.len() < count as usize {
            let seed = random_seed();
            if !seeds.contains(&seed) {
                seeds.push(seed);
            }
        }
        // One round at a time, across every picture chat.
        let _one = self.wait_for_turn(stop, &note)?;
        let card = self.wait_for_card(stop, &note)?;
        let comfy = self.comfy(&s.base_url);
        if !answers(&comfy, self.limits.reach) {
            self.start_comfy(&s, &comfy, stop, &note)?;
        }
        let title = comfy::cut(
            &format!("{}: {}", model.name, comfy::cut(prompt, 80)),
            MAX_TITLE,
        );
        let job = Job {
            owner: self,
            comfy,
            base_url: s.base_url.clone(),
            graph,
            model_name: model.name.clone(),
            title: title.clone(),
            prompt: prompt.to_owned(),
            negative: String::new(),
            width: SIDE,
            height: SIDE,
            steps: model.steps.unwrap_or(DEFAULT_STEPS),
            seeds,
            slug: slug(prompt),
            out_dir: s.output_dir(),
            need_gb: s.need_gb,
            free_after: s.free_after,
            any_local: card.any_local,
            limits: self.limits,
            client_id: format!("helm-{}", uuid::Uuid::new_v4().simple()),
            start,
            stop,
            events,
        };
        let saved = job.run().map_err(|f| {
            if f.saved {
                format!(
                    "{} Some pictures were already saved in {}.",
                    f.msg,
                    job.out_dir.display()
                )
            } else {
                f.msg
            }
        })?;
        let mut notes = Vec::new();
        if !seeded {
            notes.push(format!(
                "{} makes one picture per message. Its workflow has no random seed to vary, so more would all look the same (see Settings, Image generation).",
                model.name
            ));
        }
        if job.start.is_none() && ask.start.is_some_and(|p| p.attached) {
            notes.push(format!(
                "{} cannot start from a picture (it has no edit workflow), so these were made from the words alone.",
                model.name
            ));
        }
        Ok(Made {
            title,
            pictures: saved.into_iter().map(|p| p.path).collect(),
            note: (!notes.is_empty()).then(|| notes.join(" ")),
        })
    }

    /// The picture lock: taken at once, or after the picture before it, saying so while it waits.
    fn wait_for_turn(
        &self,
        stop: &AtomicBool,
        note: &dyn Fn(&str),
    ) -> Result<std::sync::MutexGuard<'_, ()>, String> {
        let mut said = false;
        loop {
            match self.one.try_lock() {
                Ok(g) => return Ok(g),
                Err(std::sync::TryLockError::Poisoned(p)) => return Ok(p.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => {}
            }
            if stop.load(Ordering::SeqCst) {
                return Err(STOPPED.to_owned());
            }
            if !said {
                note("Waiting for another picture to finish…");
                said = true;
            }
            std::thread::sleep(WAIT_STEP);
        }
    }

    /// What the card holds. A game: no picture now. A local model being made ready for a turn may
    /// not hold its memory yet, so the card would look free and both would load onto it: wait for
    /// it, within [`LOADING_WAIT`].
    fn wait_for_card(&self, stop: &AtomicBool, note: &dyn Fn(&str)) -> Result<CardState, String> {
        let until = Instant::now() + LOADING_WAIT;
        let mut said = false;
        loop {
            let card = self.card.as_ref().map(|c| c()).unwrap_or_default();
            if card.game {
                return Err("A game has the graphics card, so no picture was made. Send the message again after the game closes.".to_owned());
            }
            if !card.loading {
                return Ok(card);
            }
            if stop.load(Ordering::SeqCst) {
                return Err(STOPPED.to_owned());
            }
            if Instant::now() >= until {
                return Err("A local model was still loading onto the graphics card, so no picture was made. Send the message again in a minute.".to_owned());
            }
            if !said {
                note("Waiting for a local model to finish loading…");
                said = true;
            }
            std::thread::sleep(WAIT_STEP);
        }
    }
}

/// The picture a round starts from, read and checked: a PNG, JPEG or WebP of at most
/// [`comfy::MAX_PICTURE`], with the denoise kept within 0 to 1.
fn read_start(file: &Path, denoise: f64) -> Result<StartPicture, String> {
    let fail = |why: String| format!("The picture to start from cannot be used: {why}");
    let meta = std::fs::metadata(file).map_err(|e| fail(format!("{e}.")))?;
    if !meta.is_file() || meta.len() > comfy::MAX_PICTURE {
        return Err(fail(format!(
            "it is not a picture file of at most {} MB.",
            comfy::MAX_PICTURE / 1_048_576
        )));
    }
    let bytes = std::fs::read(file).map_err(|e| fail(format!("{e}.")))?;
    let ext = picture_kind(&bytes)
        .ok_or_else(|| fail("it is not a PNG, JPEG or WebP picture.".to_owned()))?;
    let denoise = if denoise.is_finite() {
        denoise.clamp(0.0, 1.0)
    } else {
        1.0
    };
    Ok(StartPicture {
        bytes,
        ext,
        denoise,
    })
}

/// Whether ComfyUI answers at its address within `reach`.
pub(crate) fn answers(comfy: &Comfy, reach: Duration) -> bool {
    matches!(comfy.get("/system_stats", reach), Ok(r) if r.ok())
}
