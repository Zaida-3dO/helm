//! Pictures made on this PC with ComfyUI.
//!
//! | module | what |
//! |---|---|
//! | [`settings`] | the `imageGeneration` record: ComfyUI's address and program, the folder, the memory check, the image models |
//! | [`workflow`] | the built-in Ming-Image graph, workflow files and filling their placeholders |
//! | [`comfy`] | the requests to ComfyUI |
//! | [`picture`] | one picture-chat message turned into pictures |
//! | `preview` | ComfyUI's live preview frames, read from its websocket while the pictures are made |
//! | [`managed`] | starting ComfyUI when its program is set, and stopping only the one Helm started |
//! | `ext` | the `imageGeneration` key of `app_get_settings` / `app_update_settings` |
//! | `ops` | the ops behind Settings > Image generation |
//!
//! **Where pictures come from.** A picture chat (a chat whose model is `image/<modelId>`) sends
//! each of the person's messages here, word for word, as the prompt; the chats crate shows the
//! saved pictures as a gallery card. This crate implements the chats crate's
//! [`helm_chats::pictures::Pictures`] for that.
//!
//! **What Helm does and does not do.** Helm talks to a ComfyUI on this machine only (the address
//! rule allows loopback only, so a prompt never leaves the PC). It contacts ComfyUI for a picture,
//! for the user's Test, and to show the picker whether ComfyUI answers (a short look, remembered
//! for a few seconds, and only while the feature is switched on): never at start-up or on a timer.
//! When the settings name ComfyUI's program, a picture that finds ComfyUI not answering starts it
//! ([`managed`]); Helm stops only a ComfyUI it started itself, by the recorded process, never one
//! the user started. Before a picture the chats crate unloads the loaded local text models.
//!
//! **One picture model, many workflows.** An image model is a ComfyUI API workflow with a name.
//! Ming-Image 0.2 is built in; any other workflow file can be added beside it, with placeholders
//! for the prompt, size, seed and steps ([`workflow`]). A model may also have an edit workflow,
//! which starts from a picture (Ming-Image has one built in): a picture chat uses it when a round
//! builds on an earlier picture or one the person attached.
//!
//! **The test switch.** In debug builds, when `HELM_TEST_LOCAL_SERVERS` is `off` (the same switch
//! that keeps local model servers out of a test run), nothing is contacted or started and ComfyUI
//! reads as not answering. Release builds ignore it.
//!
//! Ops (Settings > Image generation; the renderer only): `image_gen_get` -> `{settings,
//! defaultOutputFolder}`, `image_gen_save {settings}` (the fields to change) -> the same, and
//! `image_gen_test` -> `{ok, message, version?, device?, freeGb?, totalGb?, missingNodes}`. The
//! `image_gen` event tells the page something changed.

pub mod comfy;
mod ext;
pub mod managed;
mod ops;
pub mod picture;
mod preview;
pub mod settings;
#[cfg(test)]
mod tests;
pub mod workflow;

pub use ext::{settings_extension, settings_extension_with, EVENT, KEY as SETTING_KEY};

use helm_chats::types::{ImageModelInfo, ImageStatus};
use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_ipc::{EventSink, OpRegistry, Services};
use picture::CardState;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The same switch local model servers read: `off` keeps a debug run off the network.
pub const TEST_ENV: &str = "HELM_TEST_LOCAL_SERVERS";

/// How long each stage of a call may take.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// The first contact (`/system_stats`): a running ComfyUI answers at once.
    pub reach: Duration,
    /// The wait between two looks at a job's progress.
    pub poll: Duration,
    /// One picture, from the job before it finishing (or the posting, for the first) to the
    /// saved file.
    pub deadline: Duration,
    /// After a Stop, how long ComfyUI has to drop the jobs before the ComfyUI Helm started is
    /// closed.
    pub stop_grace: Duration,
}

impl Limits {
    pub const NORMAL: Limits = Limits {
        reach: Duration::from_secs(3),
        poll: Duration::from_millis(750),
        deadline: Duration::from_secs(270),
        stop_grace: Duration::from_secs(10),
    };
}

/// How long the picker's look at whether ComfyUI answers is remembered, and how long it waits.
const LOOK_FOR: Duration = Duration::from_secs(10);
const LOOK_WAIT: Duration = Duration::from_millis(400);

/// Reads what the graphics card is busy with (from the local model servers).
pub type CardProbe = Arc<dyn Fn() -> CardState + Send + Sync>;

/// The image generation service: the settings and the one door to ComfyUI.
pub struct ImageGen {
    db: Arc<Database>,
    /// Folders pictures are never saved in (Helm's own data).
    private: Vec<PathBuf>,
    /// Contact nothing and start nothing (the debug test switch).
    off: bool,
    limits: Limits,
    /// One picture at a time, across every chat: a second waits for the first.
    one: Mutex<()>,
    /// What the graphics card is busy with; none reads as free.
    card: Option<CardProbe>,
    /// The picker's last look at ComfyUI: the address, when, and whether it answered.
    look: Mutex<Option<(String, Instant, bool)>>,
    /// The ComfyUI Helm started itself, in a tree of its own (Windows), so stopping it ends the
    /// whole tree and nothing else. Held for as long as that ComfyUI runs: the job is killed when
    /// it is closed, so it must never drop while ComfyUI is up.
    tree: Mutex<Option<helm_localmodels::launched::Tree>>,
}

impl ImageGen {
    pub fn new(db: Arc<Database>, profile_dir: Option<PathBuf>) -> Self {
        let off = cfg!(debug_assertions)
            && std::env::var(TEST_ENV).is_ok_and(|v| v.trim().eq_ignore_ascii_case("off"));
        Self {
            db,
            private: settings::private_roots(&profile_dir.into_iter().collect::<Vec<_>>()),
            off,
            limits: Limits::NORMAL,
            one: Mutex::new(()),
            card: None,
            look: Mutex::new(None),
            tree: Mutex::new(None),
        }
    }

    /// Read the graphics card's state through `probe` before each picture.
    pub fn with_card(mut self, probe: CardProbe) -> Self {
        self.card = Some(probe);
        self
    }

    /// A service for tests: short waits, and the test switch ignored so a stub on loopback can
    /// answer.
    #[cfg(test)]
    pub(crate) fn for_test(db: Arc<Database>, profile_dir: PathBuf, limits: Limits) -> Self {
        Self {
            off: false,
            limits,
            ..Self::new(db, Some(profile_dir))
        }
    }

    pub fn settings(&self) -> settings::Settings {
        self.db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(settings::load(tx)))
            .unwrap_or_default()
    }

    /// The folders the folder rule keeps pictures out of.
    pub fn private_roots(&self) -> &[PathBuf] {
        &self.private
    }

    pub(crate) fn comfy(&self, base: &str) -> comfy::Comfy {
        comfy::Comfy::new(base, self.off)
    }

    /// Whether ComfyUI answers at `base`, for the picker: a short look, remembered for a while.
    fn answers_now(&self, base: &str) -> bool {
        if let Some((at, when, yes)) = self.look.lock().unwrap().as_ref() {
            if at == base && when.elapsed() < LOOK_FOR {
                return *yes;
            }
        }
        let yes = picture::answers(&self.comfy(base), LOOK_WAIT);
        *self.look.lock().unwrap() = Some((base.to_owned(), Instant::now(), yes));
        yes
    }

    /// The image models with one status word each, as the picker shows them. Switched off: every
    /// model is listed as `off`, so the picker can say why it cannot be chosen.
    pub fn catalogue(&self) -> Vec<ImageModelInfo> {
        let s = self.settings();
        let status = if !s.enabled {
            ImageStatus::Off
        } else if self.one.try_lock().is_err() || self.answers_now(&s.base_url) {
            // A picture being made means ComfyUI is up; no need to ask it.
            ImageStatus::Running
        } else if !s.program.is_empty() && !self.off {
            ImageStatus::Startable
        } else {
            ImageStatus::Stopped
        };
        s.models
            .iter()
            .map(|m| ImageModelInfo {
                id: helm_chats::local::picture_id(&m.id),
                name: m.name.clone(),
                status,
                best_for: m.best_for.clone(),
            })
            .collect()
    }

    /// Whether a chat may be made with, or switched to, the image model `model`.
    pub fn check_model(&self, model: &str) -> Result<(), String> {
        let s = self.settings();
        if !s.enabled {
            return Err("Image generation is switched off. Switch it on in Settings > Image generation first.".to_owned());
        }
        if s.models.iter().any(|m| m.id == model) {
            return Ok(());
        }
        let names: Vec<String> = s.models.iter().map(|m| m.name.clone()).collect();
        Err(format!(
            "There is no image model called {model}. The image models are: {}.",
            names.join(", ")
        ))
    }
}

/// The image generation service as picture chats use it.
struct ChatPictures(Arc<ImageGen>);

impl helm_chats::pictures::Pictures for ChatPictures {
    fn catalogue(&self) -> Vec<ImageModelInfo> {
        self.0.catalogue()
    }

    fn check(&self, model: &str) -> Result<(), String> {
        self.0.check_model(model)
    }

    fn make(
        &self,
        ask: helm_chats::pictures::PictureAsk<'_>,
        stop: &AtomicBool,
        events: &dyn helm_chats::pictures::PictureEvents,
    ) -> Result<helm_chats::pictures::PictureMade, String> {
        self.0
            .make_picture(ask, stop, events)
            .map(|m| helm_chats::pictures::PictureMade {
                title: m.title,
                pictures: m.pictures,
                note: m.note,
            })
    }

    fn evict(&self) {
        self.0.stop_started_comfy();
    }
}

pub fn register_migrations(reg: &mut helm_core::db::MigrationRegistry) {
    reg.initializer("image-gen-settings", settings::init);
}

pub fn register_ops(reg: &mut OpRegistry) {
    ops::register_ops(reg);
}

/// The service, and picture chats' door to it. Needs the database (and the profile, to keep
/// pictures out of it) in place; reads the graphics card's state from the local model servers when
/// they are registered first.
pub fn register_services(services: &mut Services, _events: &Arc<dyn EventSink>) {
    let Some(db) = services.get::<Database>() else {
        log::warn!("image generation: no database; picture chats are not available");
        return;
    };
    let profile_dir = services.get::<Profile>().map(|p| p.dir.clone());
    let mut svc = ImageGen::new(db, profile_dir);
    if let Some(local) = services.get::<helm_localmodels::LocalService>() {
        svc = svc.with_card(Arc::new(move || {
            let v = local.lock_view();
            CardState {
                game: v.state == helm_localmodels::types::LockKind::Game,
                loading: v.loading,
                any_local: v.any_local,
            }
        }));
    }
    let svc = Arc::new(svc);
    services.insert(Arc::new(helm_chats::pictures::PictureSeam(Arc::new(
        ChatPictures(svc.clone()),
    ))));
    services.insert(svc);
}
