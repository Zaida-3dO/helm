//! The service everything here hangs on: the keys, the limit, the list of models, the relay and
//! the runs under way.

use crate::budget::Budget;
use crate::keys::{self, Service};
use crate::net::Bases;
use crate::openrouter::{Catalogue, Model};
use crate::relay::Relay;
use crate::store::{self, Settings};
use crate::types::PaidView;
use helm_chats::failure::PAID_STOPPED;
use helm_chats::local::LocalServer;
use helm_chats::types::PaidModelInfo;
use helm_chats::ChatRuntime;
use helm_core::credentials::CredentialStore;
use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_ipc::{AppEvent, EventSink, Services};
use helm_platform::private::PrivateRoots;
use helm_platform::Platform;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};

pub struct Paid {
    pub(crate) db: Arc<Database>,
    pub(crate) creds: Arc<CredentialStore>,
    pub(crate) bases: Bases,
    pub(crate) catalogue: Arc<Catalogue>,
    pub(crate) budget: Arc<Budget>,
    relay: Arc<Relay>,
    pub(crate) events: Arc<dyn EventSink>,
    /// Where each run keeps its copies of what it sends.
    pub(crate) dir: PathBuf,
    /// Helm's own folders: nothing is sent from them or saved into them.
    pub(crate) private: Vec<PathBuf>,
    pub(crate) runtime: OnceLock<ChatRuntime>,
    /// The runs under way, each with its stop flag.
    pub(crate) working: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

/// A refusal as a chat shows it, marked as one about the person's money.
pub(crate) fn stopped(why: &str) -> String {
    format!("{PAID_STOPPED} {why}")
}

pub(crate) const NO_TEXT_KEY: &str =
    "no OpenRouter key is saved. Add it in Settings > Pay as you go.";

impl Paid {
    pub fn new(
        db: Arc<Database>,
        creds: CredentialStore,
        bases: Bases,
        profile_dir: &std::path::Path,
        private: Vec<PathBuf>,
        events: Arc<dyn EventSink>,
    ) -> Arc<Self> {
        let creds = Arc::new(creds);
        let catalogue = Arc::new(Catalogue::new(
            profile_dir.join("catalogue").join("openrouter.json"),
            &bases.openrouter,
        ));
        let budget = Budget::new(db.clone());
        let told = events.clone();
        let relay = Relay::new(
            db.clone(),
            creds.clone(),
            bases.clone(),
            catalogue.clone(),
            budget.clone(),
            Arc::new(move |chat: &str| {
                told.emit(AppEvent::new(crate::EVENT).with("chatId", chat.to_owned()));
            }),
        );
        Arc::new(Self {
            db,
            creds,
            bases,
            catalogue,
            budget,
            relay,
            events,
            dir: profile_dir.join("paid-media"),
            private,
            runtime: OnceLock::new(),
            working: Mutex::default(),
        })
    }

    pub(crate) fn changed(&self, chat: Option<&str>) {
        let e = AppEvent::new(crate::EVENT);
        self.events.emit(match chat {
            Some(c) => e.with("chatId", c.to_owned()),
            None => e,
        });
    }

    pub(crate) fn private_roots(&self) -> PrivateRoots {
        PrivateRoots::new(&self.private)
    }

    pub fn settings(&self) -> Settings {
        self.db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(store::load(tx)))
            .unwrap_or_else(|_| Settings {
                // A limit that cannot be read is not the default one.
                monthly_limit_usd: 0.0,
                ..Settings::default()
            })
    }

    pub fn has_key(&self, service: Service) -> bool {
        keys::read(&self.creds, service).is_some()
    }

    /// The picker's models. One the service no longer offers is left out.
    pub fn picker_models(&self, s: &Settings) -> Vec<PaidModelInfo> {
        let ready = self.has_key(Service::OpenRouter);
        s.models
            .iter()
            .filter_map(|id| self.catalogue.get(id))
            .map(|m| m.info(ready))
            .collect()
    }

    pub fn view(&self) -> Result<PaidView, String> {
        let settings = self.settings();
        let month = self.budget.month()?;
        let recent = self
            .db
            .snapshot(|tx| store::recent(tx))
            .map_err(|e: rusqlite::Error| format!("The spends could not be read: {e}"))?;
        let shown = |p: PathBuf| p.to_string_lossy().into_owned();
        Ok(PaidView {
            has_text_key: self.has_key(Service::OpenRouter),
            has_media_key: self.has_key(Service::Fal),
            monthly_limit_usd: month.limit,
            spent_usd: month.spent,
            reserved_usd: month.held,
            chats_may_use: settings.chats_may_use,
            models: self.picker_models(&settings),
            output_folder: settings.output_folder,
            default_video_folder: shown(default_video_folder()),
            default_picture_folder: shown(helm_imagegen::settings::default_output_folder()),
            recent,
        })
    }

    // ---- what a chat on a paid model asks -------------------------------------------------------

    /// Whether `model` can answer now, as far as is known without asking anyone.
    fn usable(&self, model: &str) -> Result<Model, String> {
        if !self.has_key(Service::OpenRouter) {
            return Err(stopped(NO_TEXT_KEY));
        }
        let m = self.catalogue.get(model).ok_or_else(|| {
            stopped(&format!(
                "OpenRouter does not offer {model} now. Give the chat another model."
            ))
        })?;
        let month = self.budget.month().map_err(|e| stopped(&e))?;
        if month.left() <= 0.0 {
            return Err(stopped(&format!(
                "the {} monthly limit is reached. Raise it in Settings > Pay as you go.",
                crate::budget::usd(month.limit)
            )));
        }
        Ok(m)
    }

    pub(crate) fn label(&self, model: &str) -> String {
        self.catalogue
            .get(model)
            .map_or_else(|| model.to_owned(), |m| m.name)
    }

    pub(crate) fn can_run(&self, model: &str) -> bool {
        self.usable(model).is_ok()
    }

    pub(crate) fn prepare(&self, model: &str) -> Result<String, String> {
        self.usable(model).map(|m| m.id)
    }

    /// What a worker of `chat` needs to reach `model`: the relay's address and a token for it.
    pub(crate) fn server(&self, model: &str, chat: Option<&str>) -> Result<LocalServer, String> {
        // Titles, unfinished sentences and the like belong to nobody's chosen model.
        let chat = chat.ok_or_else(|| stopped("small jobs do not run on a paid model."))?;
        let m = self.usable(model)?;
        let (base_url, key) = self.relay.admit(chat, &m.id).map_err(|e| stopped(&e))?;
        Ok(LocalServer {
            base_url,
            key,
            context_tokens: Some(m.context),
            max_output_tokens: Some(m.answer_limit()),
            lean: true,
            vision: Some(m.vision),
            paid: true,
        })
    }

    pub(crate) fn model(&self, model: &str) -> Option<Model> {
        self.catalogue.get(model)
    }
}

/// `Videos\Helm` in the user's home folder, beside `Pictures\Helm`.
pub fn default_video_folder() -> PathBuf {
    let pictures = helm_imagegen::settings::default_output_folder();
    match pictures.parent().and_then(|p| p.parent()) {
        Some(home) => home.join("Videos").join("Helm"),
        None => pictures,
    }
}

/// Put the service in place. Needs the database, profile and platform. Contacts nobody.
pub fn register_services(services: &mut Services, events: &Arc<dyn EventSink>) {
    let (Some(db), Some(profile), Some(platform)) = (
        services.get::<Database>(),
        services.get::<Profile>(),
        services.get::<Platform>(),
    ) else {
        log::warn!("pay as you go: no database, profile or platform; it stays off");
        return;
    };
    let creds = CredentialStore::new(
        &profile.path("credentials"),
        &profile.hash,
        platform.keychain.clone(),
    );
    services.insert(Paid::new(
        db,
        creds,
        Bases::from_env(),
        &profile.dir,
        helm_imagegen::settings::private_roots(std::slice::from_ref(&profile.dir)),
        events.clone(),
    ));
}

/// Once chats can be reached: take up the runs that were under way when Helm last stopped.
pub fn start(runtime: &ChatRuntime, services: &Services) {
    let Some(paid) = services.get::<Paid>() else {
        return;
    };
    let _ = paid.runtime.set(runtime.clone());
    let resumed = std::thread::Builder::new()
        .name("paid-resume".into())
        .spawn(move || paid.resume());
    if let Err(e) = resumed {
        log::error!("pay as you go: the runs under way could not be taken up: {e}");
    }
}
