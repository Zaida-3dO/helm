//! `app_make_image`: make pictures with an image model in the user's own ComfyUI and show them in
//! the chat as a gallery.
//!
//! The call runs in this order, and stops at the first step that refuses:
//!
//! 1. switched off: refuse, naming the setting to switch it on;
//! 2. one request at a time: a second waits for the first;
//! 3. a game holds the graphics card, or a local model is loading onto it (`local_lock_state`):
//!    refuse;
//! 4. ComfyUI does not answer at its address: refuse (Helm does not start it);
//! 5. not enough graphics memory free to ComfyUI: refuse with the figures, posting nothing and
//!    unloading nothing;
//! 6. post one job per picture; a graph ComfyUI refuses comes back with its node errors;
//! 7. wait for the jobs, within a deadline under the tool's timeout, stopping them if it passes;
//! 8. fetch each picture (PNG, JPEG or WebP only) and
//! 9. save it in the output folder without overwriting anything;
//! 10. ask ComfyUI to unload its models, when the setting says so, whether the jobs worked or not;
//! 11. show the pictures as a gallery card (`shown_images_add`);
//! 12. answer with the gallery and the files.

use crate::comfy::{self, Comfy, NetError, Reply};
use crate::settings::{self, Settings};
use crate::workflow::{self, Fill};
use crate::{ImageGen, Limits};
use helm_hosttools::{HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

const MAX_PROMPT: usize = 2_000;
const MAX_TITLE: usize = 120;
pub const MAX_COUNT: u32 = 4;
const MIN_SIDE: u32 = 256;
const MAX_SIDE: u32 = 2_048;
const DEFAULT_SIDE: u32 = 1_024;
/// Seeds stay within what a JavaScript number holds exactly, so they read back unchanged.
const MAX_SEED: u64 = (1 << 53) - 1;
/// Steps for a workflow whose model names no count of its own.
const DEFAULT_STEPS: u32 = 20;
/// Every how many empty looks at a job's history Helm checks it is still queued.
const QUEUE_CHECK_EVERY: u32 = 5;
const MAX_SHOWN: usize = 20;
/// The dispatcher's limit for the whole call.
const TIMEOUT_MS: u64 = 300_000;
// The call's own deadline ends first, so its clean-up runs before the call is dropped.
const _: () = assert!(Limits::NORMAL.deadline.as_millis() < TIMEOUT_MS as u128);

const FIELDS: [&str; 9] = [
    "prompt", "count", "width", "height", "seed", "steps", "model", "negative", "title",
];

fn refused(msg: impl Into<String>) -> ToolError {
    ToolError::refused(msg)
}

/// The checked arguments.
#[derive(Clone, Debug)]
pub(crate) struct Args {
    pub prompt: String,
    pub count: u32,
    pub width: u32,
    pub height: u32,
    pub seed: Option<u64>,
    pub steps: Option<u32>,
    pub model: Option<String>,
    pub negative: String,
    pub title: Option<String>,
}

fn no_hidden(what: &str, s: &str) -> Result<(), ToolError> {
    if s.chars().any(helm_core::hidden::is_hidden_char) {
        return Err(refused(format!(
            "{what} cannot hold invisible or direction-changing characters."
        )));
    }
    Ok(())
}

fn whole(
    obj: &serde_json::Map<String, Value>,
    k: &str,
    lo: u64,
    hi: u64,
) -> Result<Option<u64>, ToolError> {
    match obj.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .filter(|n| (lo..=hi).contains(n))
            .map(Some)
            .ok_or_else(|| refused(format!("{k} is a whole number from {lo} to {hi}."))),
    }
}

fn text(obj: &serde_json::Map<String, Value>, k: &str) -> Result<Option<String>, ToolError> {
    match obj.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim().to_owned()).filter(|s| !s.is_empty())),
        Some(_) => Err(refused(format!("{k} must be text."))),
    }
}

pub(crate) fn arguments(a: &Value) -> Result<Args, ToolError> {
    let obj = a
        .as_object()
        .ok_or_else(|| refused("The arguments must be an object."))?;
    if let Some(k) = obj.keys().find(|k| !FIELDS.contains(&k.as_str())) {
        return Err(refused(format!(
            "{k} is not an argument of app_make_image ({}).",
            FIELDS.join(", ")
        )));
    }
    let prompt = text(obj, "prompt")?
        .filter(|p| p.chars().count() <= MAX_PROMPT)
        .ok_or_else(|| refused(format!("prompt is required: 1-{MAX_PROMPT} characters.")))?;
    no_hidden("prompt", &prompt)?;
    let negative = text(obj, "negative")?.unwrap_or_default();
    if negative.chars().count() > MAX_PROMPT {
        return Err(refused(format!(
            "negative is at most {MAX_PROMPT} characters."
        )));
    }
    no_hidden("negative", &negative)?;
    let side = |k: &str| -> Result<u32, ToolError> {
        let n = whole(obj, k, u64::from(MIN_SIDE), u64::from(MAX_SIDE))?
            .unwrap_or(u64::from(DEFAULT_SIDE)) as u32;
        if !n.is_multiple_of(16) {
            return Err(refused(format!(
                "{k} must be a multiple of 16 (such as 768, 1024 or 1344)."
            )));
        }
        Ok(n)
    };
    let (width, height) = (side("width")?, side("height")?);
    let title = text(obj, "title")?;
    if let Some(t) = &title {
        if t.chars().count() > MAX_TITLE {
            return Err(refused(format!("title is at most {MAX_TITLE} characters.")));
        }
        no_hidden("title", t)?;
    }
    Ok(Args {
        prompt,
        count: whole(obj, "count", 1, u64::from(MAX_COUNT))?.unwrap_or(1) as u32,
        width,
        height,
        seed: whole(obj, "seed", 0, MAX_SEED)?,
        steps: whole(obj, "steps", 1, u64::from(settings::MAX_STEPS))?.map(|n| n as u32),
        model: text(obj, "model")?,
        negative,
        title,
    })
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

// ---- the work done off the async runtime -------------------------------------------------------

/// Everything the blocking part needs for one call.
struct Job {
    comfy: Comfy,
    base_url: String,
    graph: Value,
    model_name: String,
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
    deadline: Instant,
}

/// One saved picture.
struct Saved {
    path: PathBuf,
    seed: u64,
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
        "ComfyUI does not answer at {base}. Helm does not start it: start ComfyUI, or correct imageGeneration.baseUrl with app_update_settings."
    )
}

impl Job {
    /// Steps 4 to 10. Nothing is posted until ComfyUI answers, the card has room and the folder is
    /// usable; once anything is posted, ComfyUI is asked to free the card on every way out.
    fn run(&self) -> Result<Vec<Saved>, Failure> {
        let stats = match self.comfy.get("/system_stats", self.limits.reach) {
            Ok(r) if r.ok() => r.body,
            _ => return Err(fail(unreachable_msg(&self.base_url))),
        };
        self.check_memory(&stats)?;
        self.ready_folder()?;
        let mut posted = Vec::new();
        let out = self.post_and_collect(&mut posted);
        if self.free_after && !posted.is_empty() {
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
            "local models are loaded"
        } else {
            "not Helm's"
        };
        Err(fail(format!(
            "Not enough free graphics memory for {}: {} GB of {} GB is free to ComfyUI and it needs about {} GB. Another program (a local model server: {holder}) holds the rest. Nothing was unloaded. If the user agrees, free the card with app_gpu {{action: unload, confirm: true}}, call again, then app_gpu {{action: reload}}.",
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

    fn post_and_collect(&self, posted: &mut Vec<String>) -> Result<Vec<Saved>, Failure> {
        for seed in &self.seeds {
            match self.post_one(*seed) {
                Ok(id) => posted.push(id),
                Err(f) => {
                    self.comfy.cancel(posted);
                    return Err(f);
                }
            }
        }
        let mut saved = Vec::new();
        for (i, id) in posted.iter().enumerate() {
            let result = self
                .wait(id)
                .and_then(|entry| self.fetch_and_save(&entry, self.seeds[i], &mut saved));
            if let Err(mut f) = result {
                self.comfy.cancel(&posted[i..]);
                f.saved = !saved.is_empty();
                return Err(f);
            }
        }
        Ok(saved)
    }

    fn post_one(&self, seed: u64) -> Result<String, Failure> {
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
            },
        );
        let id = uuid::Uuid::new_v4().to_string();
        let body = json!({"prompt": graph, "prompt_id": id, "client_id": "helm"});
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

    /// Wait for one job's history entry. On a failure the caller stops this job and the ones
    /// after it.
    fn wait(&self, id: &str) -> Result<Value, Failure> {
        let mut empty = 0u32;
        loop {
            if Instant::now() >= self.deadline {
                return Err(fail(format!(
                    "The picture was not ready within {} s, so Helm stopped the job. A first picture loads the model from disk and can take a while: try again, perhaps with fewer pictures or a smaller size.",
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
            let left = self.deadline.saturating_duration_since(Instant::now());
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

    fn fetch_and_save(
        &self,
        entry: &Value,
        seed: u64,
        saved: &mut Vec<Saved>,
    ) -> Result<(), Failure> {
        let mut found = 0;
        let outputs = entry["outputs"].as_object().cloned().unwrap_or_default();
        for out in outputs.values() {
            for img in out["images"].as_array().into_iter().flatten() {
                if img["type"].as_str() != Some("output") || saved.len() >= MAX_SHOWN {
                    continue;
                }
                let name = img["filename"].as_str().unwrap_or("");
                let sub = img["subfolder"].as_str().unwrap_or("");
                let bytes = self.comfy.view(name, sub, "output").map_err(|e| {
                    fail(format!("The finished picture could not be fetched: {e}."))
                })?;
                let ext = picture_kind(&bytes).ok_or_else(|| {
                    fail(format!(
                        "ComfyUI's file {name} is not a PNG, JPEG or WebP picture."
                    ))
                })?;
                let path = save_new(&self.out_dir, &format!("{}-{seed}", self.slug), ext, &bytes)
                    .map_err(|e| {
                    fail(format!(
                        "The picture could not be saved in {}: {e}.",
                        self.out_dir.display()
                    ))
                })?;
                saved.push(Saved { path, seed });
                found += 1;
            }
        }
        if found == 0 {
            return Err(fail(
                "ComfyUI finished the job but saved no picture: the workflow needs a Save Image node.",
            ));
        }
        Ok(())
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

// ---- the call ----------------------------------------------------------------------------------

impl ImageGen {
    pub(crate) async fn make(&self, ctx: &ToolCtx, a: Value) -> ToolResult {
        let started = Instant::now();
        let args = arguments(&a)?;
        let s: Settings = self.settings();
        if !s.enabled {
            return Err(refused(format!(
                "Image generation is off: switch it on with app_update_settings {{imageGeneration: {{enabled: true}}}} once ComfyUI runs at {}.",
                s.base_url
            )));
        }
        let model = s.model(args.model.as_deref()).map_err(refused)?.clone();
        let graph = if model.workflow.is_empty() {
            workflow::builtin()
        } else {
            workflow::read_file(&model.workflow).map_err(refused)?
        };
        let seeded = workflow::mentions(&graph, "seed");
        let deadline = Instant::now() + self.limits.deadline;
        let _one = tokio::time::timeout_at(deadline.into(), self.one.lock())
            .await
            .map_err(|_| {
                refused("Another picture request is still running; try again when it is done.")
            })?;
        // A game holds the card: no picture now. A missing or failing lock reads as no lock, and
        // a lock the user set by hand means they freed the card, so the call goes on.
        let lock = ctx
            .op("local_lock_state", json!({}))
            .await
            .unwrap_or(Value::Null);
        if lock["state"].as_str() == Some("game") {
            return Err(refused(
                "A game has the graphics card; try again after it closes.",
            ));
        }
        // A local model being started or loaded for a turn may not hold its memory yet, so the
        // card would look free and both would load onto it.
        if lock["loading"].as_bool() == Some(true) {
            return Err(refused(
                "A local model is loading onto the graphics card; try again in a minute.",
            ));
        }
        let first = args.seed.unwrap_or_else(random_seed);
        let job = Job {
            comfy: self.comfy(&s.base_url),
            base_url: s.base_url.clone(),
            graph,
            model_name: model.name.clone(),
            prompt: args.prompt.clone(),
            negative: args.negative.clone(),
            width: args.width,
            height: args.height,
            steps: args.steps.or(model.steps).unwrap_or(DEFAULT_STEPS),
            seeds: (0..u64::from(args.count))
                .map(|i| (first + i) & MAX_SEED)
                .collect(),
            slug: slug(&args.prompt),
            out_dir: s.output_dir(),
            need_gb: s.need_gb,
            free_after: s.free_after,
            any_local: lock["anyLocal"].as_bool() == Some(true),
            limits: self.limits,
            deadline,
        };
        let (width, height) = (job.width, job.height);
        let saved = tokio::task::spawn_blocking(move || job.run())
            .await
            .unwrap_or_else(|e| Err(fail(format!("The picture request failed: {e}"))))
            .map_err(|f| {
                if f.saved {
                    ToolError::maybe(format!("{} Some pictures were already saved.", f.msg))
                } else {
                    refused(f.msg)
                }
            })?;
        let title = args.title.clone().unwrap_or_else(|| {
            comfy::cut(
                &format!("{}: {}", model.name, comfy::cut(&args.prompt, 80)),
                MAX_TITLE,
            )
        });
        let images: Vec<Value> = saved
            .iter()
            .map(|p| {
                json!({
                    "path": p.path.to_string_lossy(),
                    "caption": format!("seed {} \u{b7} {width}\u{d7}{height}", p.seed),
                })
            })
            .collect();
        let files: Vec<Value> = saved
            .iter()
            .map(|p| json!({"path": p.path.to_string_lossy(), "seed": p.seed, "width": width, "height": height}))
            .collect();
        let shown = ctx
            .op(
                "shown_images_add",
                json!({"chatId": ctx.caller_chat_id, "title": title, "images": images}),
            )
            .await
            .map_err(|e| {
                let paths: Vec<String> = saved.iter().map(|p| p.path.display().to_string()).collect();
                ToolError::maybe(format!(
                    "The pictures were saved ({}) but could not be shown in the chat: {} Show them with app_show_images.",
                    paths.join(", "),
                    e.public
                ))
            })?;
        let mut answer = json!({
            "galleryId": shown["galleryId"],
            "count": shown["count"],
            "model": model.name,
            "files": files,
            "seconds": started.elapsed().as_secs(),
        });
        if !seeded {
            answer["note"] = json!("This workflow has no {{seed}} placeholder, so every picture from it looks the same.");
        }
        Ok(answer)
    }
}

async fn make_image(ctx: ToolCtx, a: Value) -> ToolResult {
    let svc = ctx
        .services
        .get::<ImageGen>()
        .ok_or_else(|| refused("Image generation is not available here."))?;
    svc.make(&ctx, a).await
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.async_tool(
        ToolSpec::write(
            "app_make_image",
            "Make new pictures from a text prompt with an image model (Ming-Image by default) in the user's own ComfyUI on this PC, save them, and show them in the chat as a gallery card. prompt describes the picture; count is 1-4; width and height are 256-2048 in steps of 16 (default 1024); seed repeats a picture; model names another image model. Answers {galleryId, count, model, files}. The card shows itself: do not repeat the paths.",
            json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string", "minLength": 1, "maxLength": MAX_PROMPT, "description": "What the picture shows: subject, style, light, framing."},
                    "count": {"type": "integer", "minimum": 1, "maximum": MAX_COUNT, "description": "How many pictures (each gets the next seed)."},
                    "width": {"type": "integer", "minimum": MIN_SIDE, "maximum": MAX_SIDE, "multipleOf": 16},
                    "height": {"type": "integer", "minimum": MIN_SIDE, "maximum": MAX_SIDE, "multipleOf": 16},
                    "seed": {"type": "integer", "minimum": 0, "maximum": MAX_SEED, "description": "The same seed and prompt give the same picture; random when left out."},
                    "steps": {"type": "integer", "minimum": 1, "maximum": settings::MAX_STEPS, "description": "Sampling steps; the model's own default when left out."},
                    "model": {"type": "string", "description": "An image model's id or name from imageGeneration.models."},
                    "negative": {"type": "string", "maxLength": MAX_PROMPT, "description": "What to keep out, for workflows that take it."},
                    "title": {"type": "string", "maxLength": MAX_TITLE, "description": "The gallery's heading."}
                },
                "required": ["prompt"],
                "additionalProperties": false
            }),
        )
        .self_locking()
        .large()
        .timeout_ms(TIMEOUT_MS)
        .group("chats")
        .guidelines(
            "Call it when the user asks for a new picture, illustration or image. It needs image generation switched on (imageGeneration in app_get_settings) and ComfyUI already running; Helm never starts ComfyUI. One request runs at a time, and a first picture can take a minute or more while the model loads. When it says the graphics card is full, tell the user and offer to free it: only with their yes, call app_gpu {action: unload, confirm: true}, make the picture, then app_gpu {action: reload}. It never unloads anything itself.",
        ),
        make_image,
    );
}
