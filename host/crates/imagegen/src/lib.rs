//! Pictures made on this PC with ComfyUI.
//!
//! | module | what |
//! |---|---|
//! | [`settings`] | the `imageGeneration` record: ComfyUI's address, the folder, the memory check, the image models |
//! | [`workflow`] | the built-in Ming-Image graph, workflow files and filling their placeholders |
//! | [`comfy`] | the requests to ComfyUI |
//! | `ext` | the `imageGeneration` key of `app_get_settings` / `app_update_settings` |
//! | `tool` | the `app_make_image` host tool |
//! | `ops` | the ops behind Settings > Image generation |
//!
//! **What Helm does and does not do.** Helm attaches to a ComfyUI the user started themselves, on
//! this machine (the address rule allows loopback only, so a prompt never leaves the PC). It
//! contacts ComfyUI only when a chat calls `app_make_image` or the user presses Test: never at
//! start-up or on a timer, and never while the feature is switched off. It never starts or stops
//! ComfyUI, and it never unloads another program's models: when the graphics card is full the tool
//! says so, with the figures and the route to free it.
//!
//! **One picture model, many workflows.** An image model is a ComfyUI API workflow with a name.
//! Ming-Image 0.2 is built in; any other workflow file can be added beside it, with placeholders
//! for the prompt, size, seed and steps ([`workflow`]).
//!
//! **The test switch.** In debug builds, when `HELM_TEST_LOCAL_SERVERS` is `off` (the same switch
//! that keeps local model servers out of a test run), nothing is contacted and ComfyUI reads as not
//! answering. Release builds ignore it.
//!
//! Ops (Settings > Image generation; the renderer only): `image_gen_get` → `{settings,
//! defaultOutputFolder}`, `image_gen_save {settings}` (the fields to change) → the same, and
//! `image_gen_test` → `{ok, message, version?, device?, freeGb?, totalGb?, missingNodes}`. The
//! `image_gen` event tells the page something changed.

pub mod comfy;
mod ext;
mod ops;
pub mod settings;
#[cfg(test)]
mod tests;
mod tool;
pub mod workflow;

pub use ext::{settings_extension, settings_extension_with, EVENT, KEY as SETTING_KEY};

use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_ipc::{EventSink, OpRegistry, Services};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// The same switch local model servers read: `off` keeps a debug run off the network.
pub const TEST_ENV: &str = "HELM_TEST_LOCAL_SERVERS";

/// How long each stage of a call may take.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// The first contact (`/system_stats`): a running ComfyUI answers at once.
    pub reach: Duration,
    /// The wait between two looks at a job's progress.
    pub poll: Duration,
    /// The whole call, kept under the tool's own timeout so the clean-up (stopping the job,
    /// freeing the card) still runs before the call is dropped.
    pub deadline: Duration,
}

impl Limits {
    pub const NORMAL: Limits = Limits {
        reach: Duration::from_secs(3),
        poll: Duration::from_millis(750),
        deadline: Duration::from_secs(270),
    };
}

/// The image generation service: the settings and the one door to ComfyUI.
pub struct ImageGen {
    db: Arc<Database>,
    /// Folders pictures are never saved in (Helm's own data).
    private: Vec<PathBuf>,
    /// Contact nothing (the debug test switch).
    off: bool,
    limits: Limits,
    /// One picture request at a time: a second waits for the first, within its own deadline.
    one: tokio::sync::Mutex<()>,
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
            one: tokio::sync::Mutex::new(()),
        }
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
}

pub fn register_migrations(reg: &mut helm_core::db::MigrationRegistry) {
    reg.initializer("image-gen-settings", settings::init);
}

pub fn register_ops(reg: &mut OpRegistry) {
    ops::register_ops(reg);
}

/// `app_make_image`.
pub fn register_host_tools(r: &mut helm_hosttools::HostToolRegistry) {
    tool::register_host_tools(r);
}

/// The service. Needs the database (and the profile, to keep pictures out of it) in place.
pub fn register_services(services: &mut Services, _events: &Arc<dyn EventSink>) {
    let Some(db) = services.get::<Database>() else {
        log::warn!("image generation: no database; the tool answers that it is unavailable");
        return;
    };
    let profile_dir = services.get::<Profile>().map(|p| p.dir.clone());
    services.insert(Arc::new(ImageGen::new(db, profile_dir)));
}
