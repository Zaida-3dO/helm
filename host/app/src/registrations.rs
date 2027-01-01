//! The registration file: one line per crate that serves `api` ops, owns SQLite tables, adds a
//! shared service or contributes to worker launches.
//!
//! To add a crate: depend on it in `host/app/Cargo.toml`, then add one line below in each function
//! it takes part in. Nothing else in the app changes (`host/README.md`).

use helm_core::db::MigrationRegistry;
use helm_gatekeeper::route::{Caps, Limiter};
use helm_ipc::{EventSink, OpRegistry, Services};
use std::sync::Arc;

pub fn ops(reg: &mut OpRegistry) {
    helm_core::ops::register_ops(reg);
    helm_chats::register_ops(reg);
    helm_actions::register_ops(reg);
    helm_projects::register_ops(reg);
    helm_panel::register_ops(reg);
    helm_search::register_ops(reg);
    helm_shell::register_ops(reg);
    helm_terminal::register_ops(reg);
    helm_mcp::register_ops(reg);
    helm_consent::register_ops(reg);
    helm_hosttools::register_ops(reg);
    helm_usage::register_ops(reg);
    helm_itemlinks::register_ops(reg);
    helm_schedules::register_ops(reg);
    helm_afk::register_ops(reg);
    helm_gatekeeper::register_ops(reg);
    helm_localmodels::register_ops(reg);
    helm_spanish::register_ops(reg);
    helm_relay::register_ops(reg);
    helm_updates::register_ops(reg);
    helm_github::register_ops(reg);
    helm_webtools::register_ops(reg);
    helm_imagegen::register_ops(reg);
    helm_paid::register_ops(reg);
    helm_saved::register_ops(reg);
    helm_library::register_ops(reg);
    helm_logins::register_ops(reg);
    crate::loginimport::register_ops(reg);
    helm_skills::register_ops(reg);
    helm_claudechats::register_ops(reg);
    helm_backup::register_ops(reg);
    helm_profiles::register_ops(reg);
    helm_pages::register_ops(reg);
    helm_devices::register_ops(reg);
    crate::pet::register_ops(reg);
    crate::petworld::register_ops(reg);
    helm_dictation::register_ops(reg);
    helm_desktop::register_ops(reg);
    helm_memindex::register_ops(reg);
    helm_services::register_ops(reg);
    helm_health::register_ops(reg);
    // Settings -> Hub's launcher switch: window-only, no agent tool reaches it.
    helm_launcher::register_ops(reg);
}

pub fn migrations(reg: &mut MigrationRegistry) {
    helm_core::ops::register_migrations(reg);
    helm_chats::register_migrations(reg);
    helm_actions::register_migrations(reg);
    helm_projects::register_migrations(reg);
    helm_panel::register_migrations(reg);
    helm_search::register_migrations(reg);
    helm_claudechats::register_migrations(reg);
    helm_consent::register_migrations(reg);
    helm_hosttools::register_migrations(reg);
    helm_usage::register_migrations(reg);
    helm_itemlinks::register_migrations(reg);
    helm_schedules::register_migrations(reg);
    reg.initializer("retired-tables", helm_core::db::retired::drop_tables);
    helm_afk::register_migrations(reg);
    helm_gatekeeper::register_migrations(reg);
    helm_localmodels::register_migrations(reg);
    helm_spanish::register_migrations(reg);
    helm_waits::register_migrations(reg);
    helm_webtools::register_migrations(reg);
    helm_imagegen::register_migrations(reg);
    helm_paid::register_migrations(reg);
    helm_saved::register_migrations(reg);
    helm_library::register_migrations(reg);
    helm_logins::register_migrations(reg);
    helm_profiles::register_migrations(reg);
    helm_pages::register_migrations(reg);
    helm_devices::register_migrations(reg);
    helm_dictation::register_migrations(reg);
    helm_memindex::register_migrations(reg);
    helm_relay::register_migrations(reg);
}

/// Shared services a crate adds for op handlers (`ctx.services.need::<T>()`), called once at
/// startup after the app's own services (database, profile, clock, platform, chat runtime, shell)
/// are in place, so a crate can read those here. Signature for a crate's function:
/// `pub fn register_services(services: &mut helm_ipc::Services, events: &Arc<dyn EventSink>)`.
pub fn services(services: &mut Services, events: &Arc<dyn EventSink>) {
    helm_shell::register_services(services, events);
    helm_projects::register_services(services, events);
    helm_terminal::register_services(services, events);
    helm_panel::register_services(services, events);
    helm_mcp::register_services(services, events);
    // Saved website logins: after the MCP store, which saving one adds its site to.
    helm_logins::register_services(services, events);
    // Knowledge layers changing on this PC wake the knowledge sync (the relay hangs on it).
    services.insert(Arc::new(helm_skills::sync::Trigger::default()));
    helm_usage::register_services(services, events);
    helm_schedules::register_services(services, events);
    helm_waits::register_services(services, events);
    // Saved for later: the reminder sweep's service.
    helm_saved::register_services(services, events);

    helm_afk::register_services(services, events);
    // The question gate, installed on the chat runtime before any chat can raise a card.
    helm_gatekeeper::register_services(services, events);
    helm_localmodels::register_services(services, events);
    // The pay-as-you-go service, and the one door chats reach every model but Claude through.
    helm_paid::register_services(services, events);
    install_models(services);
    // The Spanish layer: the learner and its timer. After the local models, before the relay.
    helm_spanish::register_services(services, events);
    // The live-dictation session slot the composer's microphone drives.
    helm_dictation::register_services(services);
    helm_desktop::register_services(services);
    helm_relay::register_services(services, events);
    // The household library's mirror: after the relay, which puts the hub client in place.
    helm_library::register_services(services, events);
    // The memory indexer drives the hub's search index over that line.
    if let Some(line) = services.get::<helm_relay::index_line::IndexLine>() {
        helm_memindex::register_services(services, events, line);
    }
    // Graphics memory is kept free for speech-to-text only once it is set up: a dictation server
    // saved, or the phone's voice screen used with this PC.
    if let (Some(local), Some(db), Some(profile)) = (
        services.get::<helm_localmodels::LocalService>(),
        services.get::<helm_core::db::Database>(),
        services.get::<helm_core::profile::Profile>(),
    ) {
        let voice_tag = helm_relay::voice::tag_path(&profile.dir);
        local.set_speech_probe(Arc::new(move || {
            let dictation = db
                .snapshot(|tx| {
                    Ok::<_, helm_core::db::DbError>(
                        helm_dictation::settings::load(tx).stt_url.is_some(),
                    )
                })
                .unwrap_or(false);
            dictation || voice_tag.exists()
        }));
    }
    // Where chat events reach the service that answers other devices.
    helm_devices::register_services(services, events);
    // The people the hub names become profiles here.
    services.insert(Arc::new(helm_profiles::people_sync()));
    helm_updates::register_services(services, events);
    helm_github::register_services(services, events);
    // The Brave key and the gate that tells launches whether to list web search.
    helm_webtools::register_services(services, events);
    // The ComfyUI connection behind picture chats; it contacts nothing until a picture is asked for.
    helm_imagegen::register_services(services, events);
    // A page pinned from a chat is filed under that chat's profile.
    if let Some(db) = services.get::<helm_core::db::Database>() {
        services.insert(Arc::new(helm_pages::ChatProfileLookup(Arc::new(
            PageProfiles { db },
        ))));
    }
    // One copy of the profile every night; a failure shows with the reminders.
    if let (Some(db), Some(profile)) = (
        services.get::<helm_core::db::Database>(),
        services.get::<helm_core::profile::Profile>(),
    ) {
        let (notes, events) = (db.clone(), events.clone());
        helm_backup::nightly::start(
            db,
            (*profile).clone(),
            Box::new(move |title, message| {
                let posted = notes.write(|tx| {
                    helm_schedules::store::post_host_note(
                        tx,
                        "nightly-backup",
                        title,
                        message,
                        helm_core::now_ms(),
                    )
                });
                match posted {
                    Ok(()) => events.emit(helm_ipc::AppEvent::new("schedules")),
                    Err(e) => log::warn!("nightly backup: could not post a note: {e:?}"),
                }
            }),
        );
    }
    services.insert(Arc::new(host_tools()));
    // The topics other crates add to app_help (rules, skills).
    let help = Arc::new(helm_hosttools::help::HelpProviders::default());
    services.insert(help.clone());
    if let (Some(db), Some(profile)) = (
        services.get::<helm_core::db::Database>(),
        services.get::<helm_core::profile::Profile>(),
    ) {
        helm_skills::help::register(
            &help,
            profile.dir.clone(),
            Arc::new(RuleFacts {
                inner: helm_skills::launch::DbLookup { db: db.clone() },
                profile_dir: profile.dir.clone(),
            }),
        );
        helm_projects::startup::register_help(&help, db);
    }
    // Settings that live outside the preference table but that chats read and change.
    let mut extensions = vec![helm_localmodels::settings_extension()];
    if let Some(web) = services.get::<helm_webtools::WebSearch>() {
        extensions.push(helm_webtools::settings_extension(web));
    }
    if let Some(img) = services.get::<helm_imagegen::ImageGen>() {
        extensions.push(helm_imagegen::settings_extension_with(
            img.private_roots().to_vec(),
        ));
    }
    extensions.push(helm_paid::settings_extension(
        services.get::<helm_paid::Paid>(),
    ));
    // What a chat may only stage for the user to approve: where the voice goes for dictation.
    extensions.push(helm_dictation::ext::settings_extension());
    // Servers a chat has opted in to plain http on the private network, with Undo.
    if let Some(store) = services.get::<helm_mcp::McpStore>() {
        extensions.push(helm_mcp::unencrypted::settings_extension(store));
    }
    // The working mode: chats read it and may stage a change; only the user's approval writes it.
    if let Some(db) = services.get::<helm_core::db::Database>() {
        extensions.push(helm_gatekeeper::wmode_ext::extension(
            db,
            services.get::<helm_chats::ChatRuntime>(),
        ));
    }
    // The Telegram new-chat defaults: chats read the whole policy, change only model and effort.
    if let Some(profile) = services.get::<helm_core::profile::Profile>() {
        // A change to the Telegram groups closes the idle workers of the group chats it touched.
        let groups_changed = services
            .get::<helm_core::db::Database>()
            .zip(services.get::<helm_chats::ChatRuntime>())
            .map(|(db, rt)| helm_relay::tg_groups::retire_changed(db, rt, profile.dir.clone()));
        // A change to the voice policy's model or effort is told to the hub, which keeps the
        // person's AI choice for the phone and Telegram.
        let voice_changed = services
            .get::<helm_relay::voice_sink::ChatVoice>()
            .map(|voice| voice.ai_reporter());
        extensions.push(helm_relay::settings_extension_with(
            &profile.dir,
            groups_changed,
            voice_changed,
        ));
        // The Claude Code launch switches kept in claude-runtime.json.
        extensions.push(helm_chats::runtime_ext::settings_extension(
            profile.dir.clone(),
        ));
        // The background services shown on the Health page (services.json).
        extensions.push(helm_services::settings_extension(profile.dir.clone()));
        // A chat's edits to the rules and skills, which Undo puts back.
        extensions.push(helm_skills::undo::settings_extension(&profile.dir));
    }
    // The settings the Settings pages keep in their own tables: AFK, the gatekeeper, the action
    // buttons, the side panel's vaults and eye toggle, worktrees, the board's address, the people
    // of this Helm and this computer's name. A chat changes them itself; only what could not be
    // undone or acts for the user is staged.
    if let Some(afk) = services.get::<helm_afk::AfkService>() {
        extensions.push(helm_afk::settings_key::settings_extension(afk));
    }
    // Whether Helm keeps Claude Code up to date by itself.
    if let Some(claude) = services.get::<helm_updates::claude_code::ClaudeUpdates>() {
        extensions.push(helm_updates::claude_code::settings_extension(claude));
    }
    extensions.push(helm_gatekeeper::settings_key::settings_extension());
    extensions.push(helm_actions::settings_extension());
    extensions.push(helm_schedules::settings_key::settings_extension());
    extensions.push(helm_devices::settings_key::settings_extension());
    extensions.extend(helm_projects::settings_keys::settings_extensions(services));
    extensions.extend(helm_profiles::settings_keys::settings_extensions(services));
    extensions.extend(helm_spanish::settings_extensions(services));
    extensions.push(helm_profiles::chat_fields::settings_extension());
    extensions.push(helm_chats::starter::settings_extension());
    extensions.push(helm_chats::end_check::settings_extension());
    extensions.push(helm_projects::fields::settings_extension());
    extensions.push(helm_mcp::settings_key::settings_extension());
    extensions.push(helm_logins::settings_extension());
    if let Some(profile) = services.get::<helm_core::profile::Profile>() {
        let mut private = vec![profile.dir.clone()];
        if let Ok(d) = helm_core::profile::default_profile_dir() {
            private.push(d);
        }
        extensions.extend(helm_panel::settings_key::settings_extensions(private));
    }
    // Whether this PC is connected to the hub, read only (never the address, token or ids).
    extensions.extend(helm_relay::hub_view::settings_extension(services));
    // The household's device list, read only: a chat sees the devices and whether they are up.
    extensions.push(helm_devices::devices_view_key::settings_extension(services));
    services.insert(Arc::new(helm_hosttools::SettingsExtensions(extensions)));
    // What the generic writer cannot know about a few preference keys' values.
    let rules = crate::pref_rules::pref_rules(services, events);
    services.insert(Arc::new(rules));
    let profile = services.get::<helm_core::profile::Profile>();
    services.insert(Arc::new(worker_lines(
        profile.as_deref().map(|p| p.dir.as_path()),
    )));
    // Other crates reach running workers through the chat runtime (helm_hosttools::lines).
    if let Some(rt) = services.get::<helm_chats::ChatRuntime>() {
        services.insert(Arc::new(helm_hosttools::LaunchRecords(rt.clone())));
        services.insert(Arc::new(helm_hosttools::Broadcaster(rt.clone())));
        // What a chat is about to save for later chats is read first, by the same short-lived
        // helper that judges its questions.
        services.insert(Arc::new(helm_skills::judge::ReaderHandle(Arc::new(
            SaveReader {
                rt,
                limits: std::sync::Mutex::new(Limiter::with_caps(SAVE_READER_CAPS)),
            },
        ))));
    }
    services.insert(Arc::new(allow_kinds()));
    services.insert(Arc::new(helm_consent::ConsentWake::default()));
    // Set once the op dispatcher exists (attach_host_tools): approved changes apply under it.
    services.insert(Arc::new(helm_consent::MaintenanceLock::default()));
    // The MCP crate decides each launch's native-server flags.
    if let (Some(gate), Some(db)) = (
        services.get::<helm_mcp::RepoGate>(),
        services.get::<helm_core::db::Database>(),
    ) {
        let store = services.get::<helm_mcp::McpStore>();
        if let Some(store) = &store {
            // The launch contributors are built before the services; the prompt's memory line
            // reads the store through this cell once it is set.
            let _ = MCP_STORE.set(store.clone());
        }
        services.insert(Arc::new(helm_hosttools::McpLaunchGate(Arc::new(
            McpLaunchFlags { gate, db, store },
        ))));
    } else {
        log::warn!("MCP launch gate unavailable: launches keep native MCP on and disable nothing");
    }
}

/// Tells the pages crate which profile a chat belongs to.
struct PageProfiles {
    db: Arc<helm_core::db::Database>,
}

impl helm_pages::ChatProfiles for PageProfiles {
    fn profile_of(&self, chat_id: &str) -> Option<String> {
        self.db
            .snapshot(|tx| helm_profiles::store::profile_of_chat(tx, chat_id))
            .ok()
            .flatten()
            .map(|p| p.id)
    }
}

/// The MCP store, for the prompt section that mentions the shared memories (set once the
/// services exist; a launch before that, or in a test, simply has no such line).
static MCP_STORE: std::sync::OnceLock<Arc<helm_mcp::McpStore>> = std::sync::OnceLock::new();

/// The `knowledge` prompt section: the folder's project note and the shared-memories line.
fn knowledge_section(db: &Arc<helm_core::db::Database>) -> helm_hosttools::KnowledgeSection {
    let note_db = db.clone();
    helm_hosttools::KnowledgeSection {
        note: Arc::new(move |chat: &str| helm_projects::note::note_text_for_chat(&note_db, chat)),
        hub: Arc::new(|| {
            let servers = MCP_STORE.get()?.load().ok()?;
            helm_mcp::presets::connected_memory_server(&servers)
        }),
    }
}

/// The launch's MCP flags from the MCP crate's repository gate and native switch: native off
/// adds `--strict-mcp-config`; held repository servers go to the CLI's disabled list.
struct McpLaunchFlags {
    gate: Arc<helm_mcp::RepoGate>,
    db: Arc<helm_core::db::Database>,
    store: Option<Arc<helm_mcp::McpStore>>,
}

impl helm_hosttools::McpLaunchSource for McpLaunchFlags {
    fn for_launch(&self, _chat_id: &str, cwd: &std::path::Path) -> helm_hosttools::McpLaunch {
        let all_on = helm_mcp::repo_gate::all_on(&self.db);
        // The servers Helm already provides, by the names a folder might give them: a repository
        // file that defines one of them again must not load a second copy beside it.
        let provided: std::collections::BTreeSet<String> = self
            .store
            .as_ref()
            .and_then(|s| s.load().ok())
            .map(|servers| {
                servers
                    .iter()
                    .filter(|s| s.enabled)
                    .flat_map(|s| [s.id.clone(), s.name.clone()])
                    .map(|n| helm_mcp::repo_gate::normalize(&n))
                    .collect()
            })
            .unwrap_or_default();
        let g = self.gate.for_launch_with(
            cwd,
            all_on && helm_mcp::repo_gate::native_on(&self.db),
            &provided,
        );
        let any_enabled = self
            .store
            .as_ref()
            .and_then(|s| {
                s.load()
                    .map_err(|e| log::warn!("MCP config unreadable at launch: {e}"))
                    .ok()
            })
            .is_some_and(|l| l.iter().any(|s| s.enabled));
        let gmail = self
            .store
            .as_ref()
            .is_some_and(|s| helm_mcp::google::gmail_launch(all_on, s));
        let helm_servers = all_on && any_enabled;
        helm_hosttools::McpLaunch {
            native: g.native,
            disabled: g.disabled,
            helm_servers,
            gmail_accounts: gmail,
        }
    }
}

/// Every crate's host tools. Each crate adds one
/// `register_host_tools` line; the built registry is a shared service the request channel reads.
pub fn host_tools() -> helm_hosttools::HostToolRegistry {
    let mut reg = helm_hosttools::HostToolRegistry::new();
    helm_chats::register_host_tools(&mut reg);
    helm_hosttools::register_host_tools(&mut reg);
    helm_consent::register_host_tools(&mut reg);
    helm_mcp::register_host_tools(&mut reg);
    helm_itemlinks::register_host_tools(&mut reg);
    helm_gatekeeper::register_host_tools(&mut reg);
    helm_relay::register_host_tools(&mut reg);
    helm_library::register_host_tools(&mut reg);
    helm_logins::register_host_tools(&mut reg);
    helm_waits::register_host_tools(&mut reg);
    helm_usage::register_host_tools(&mut reg);
    helm_localmodels::register_host_tools(&mut reg);
    helm_webtools::register_host_tools(&mut reg);
    helm_paid::register_host_tools(&mut reg);
    helm_skills::register_host_tools(&mut reg);
    helm_dictation::register_host_tools(&mut reg);
    helm_desktop::register_host_tools(&mut reg);
    helm_memindex::register_host_tools(&mut reg);
    helm_projects::startup::register_host_tools(&mut reg);
    helm_health::register_host_tools(&mut reg);
    helm_spanish::register_host_tools(&mut reg);
    // Last: groups, the core list, merged tools, short descriptions and app_help.
    helm_hosttools::surface::apply(&mut reg);
    reg
}

/// The worker-message registry (plan-review change 2): handlers for worker lines the chats actor
/// does not own, and lines each worker gets at start. Each crate adds one `register_worker_lines`
/// line.
pub fn worker_lines(profile_dir: Option<&std::path::Path>) -> helm_hosttools::WorkerLines {
    let mut l = helm_hosttools::WorkerLines::new();
    helm_mcp::register_worker_lines(&mut l);
    helm_usage::register_worker_lines(&mut l);
    helm_chats::submit::register_worker_lines(&mut l);
    // Rule notes: answer each worker's tool-call check and remember what it acknowledged.
    if let Some(dir) = profile_dir {
        helm_skills::triggers::register_worker_lines(&mut l, dir.to_path_buf());
    }
    l
}

/// The folder compare rule triggers need: plain form, forward slashes, lower case (the profile
/// folder is held verbatim while a chat's folder is stored plain).
fn norm_folder(s: &str) -> String {
    let s = s.replace('\\', "/");
    let s = match s.strip_prefix("//?/UNC/") {
        Some(rest) => format!("//{rest}"),
        None => s.strip_prefix("//?/").map(str::to_owned).unwrap_or(s),
    };
    s.trim_end_matches('/').to_lowercase()
}

/// Who a chat is, as rule triggers see it: the plain lookup (profile, project, folder) plus what
/// only the app can answer: whether it runs chats of its own, and whether it came in through a
/// relay channel or runs right on the profile folder. A home chat pointed at a git folder keeps its
/// household rules instead of reading as a coding chat, and the rules for orchestrating chats on
/// top when it has started some.
struct RuleFacts {
    inner: helm_skills::launch::DbLookup,
    profile_dir: std::path::PathBuf,
}

impl helm_skills::launch::ChatLookup for RuleFacts {
    fn of_chat(&self, chat_id: &str) -> helm_skills::launch::ChatKnowledge {
        let mut who = self.inner.of_chat(chat_id);
        who.orchestrating = self
            .inner
            .db
            .snapshot(|tx| helm_chats::store::has_open_children(tx, chat_id))
            .unwrap_or(false);
        // Say what the chat *is*, not that it has no folder: a tool call carries its own cwd and
        // the launch prefers what the worker reports, so clearing the folder here would be undone
        // at both places. The flag decides the kind wherever the folder goes; the folder stays for
        // path triggers to read.
        who.household = who.cwd.as_deref().is_some_and(|c| {
            norm_folder(c) == norm_folder(&self.profile_dir.to_string_lossy())
                || helm_relay::channel::channel_of_folder(&self.profile_dir, c).is_some()
        }) || helm_relay::channel::kept_channel(&self.inner.db, chat_id).is_some();
        who
    }
}

/// Give the chats their models: the local servers, with the pay-as-you-go ones beside them where
/// that service is in place.
fn install_models(services: &Services) {
    let (Some(rt), Some(local)) = (
        services.get::<helm_chats::ChatRuntime>(),
        services.get::<helm_localmodels::LocalService>(),
    ) else {
        return;
    };
    match services.get::<helm_paid::Paid>() {
        Some(paid) => rt.set_local_models(helm_paid::router::Router::new(local, paid)),
        None => rt.set_local_models(local),
    }
}

/// Attach host tools to the chat runtime once the op dispatcher exists.
pub fn attach_host_tools(
    runtime: &helm_chats::ChatRuntime,
    dispatcher: &Arc<helm_ipc::Dispatcher>,
) {
    runtime.attach_host(host_seam(dispatcher));
    if let Some(lock) = dispatcher
        .ctx()
        .services
        .get::<helm_consent::MaintenanceLock>()
    {
        lock.set(dispatcher.maintenance());
    }
    start_consent_upkeep(runtime, dispatcher.ctx());
    // Copies of sent pictures made for Explorer and the picture app: remove the stale ones.
    if let Some(db) = dispatcher.ctx().services.get::<helm_core::db::Database>() {
        runtime
            .handle()
            .spawn_blocking(move || helm_chats::message_images::sweep_view_copies(&db));
    }
    // Auto-AFK signals and the 30 s AFK tick.
    helm_afk::start(runtime, &dispatcher.ctx().services);
    // The plan-usage meter's own reads, and when a chat the plan's limits stopped may go on.
    helm_usage::start(runtime, &dispatcher.ctx().services);
    helm_localmodels::start(runtime, dispatcher);
    // Clips and pictures that were being made when Helm last stopped.
    helm_paid::start(runtime, &dispatcher.ctx().services);
    // The outbound line to the hub (off until a connection is saved).
    helm_relay::start(
        runtime.handle(),
        dispatcher.ctx(),
        host_seam(dispatcher).tools,
    );
    helm_relay::attach_ops(dispatcher); // Telegram into chats
                                        // Declared waits: the watcher loops and the delivery of their messages.
    helm_waits::start(runtime, &dispatcher.ctx().services);
    // Saved items: the reminder sweep, five seconds at worst.
    helm_saved::start(runtime, &dispatcher.ctx().services);
    // The household library: the mirror syncs on the line's notices and every ten minutes.
    helm_library::start(runtime.handle(), dispatcher.ctx());
    // Memory indexing: the thread that keeps the hub's search index current (off until switched on).
    helm_memindex::start(&dispatcher.ctx().services);
}

/// The consent upkeep: every minute, and at once after a decision,
/// expire overdue requests and grants and deliver each decision to its agent once, as an app note
/// under a fixed submission id (so a retry can never deliver it twice).
pub fn start_consent_upkeep(runtime: &helm_chats::ChatRuntime, ctx: &helm_ipc::OpCtx) {
    let (Some(db), Some(kinds)) = (
        ctx.services.get::<helm_core::db::Database>(),
        ctx.services.get::<helm_consent::AllowKinds>(),
    ) else {
        return;
    };
    let wake = ctx.services.get::<helm_consent::ConsentWake>();
    let events = ctx.events.clone();
    let rt = runtime.clone();
    runtime.handle().spawn(async move {
        loop {
            consent_tick(&rt, &db, &kinds, &events);
            let wait = tokio::time::sleep(std::time::Duration::from_secs(60));
            match &wake {
                Some(w) => {
                    tokio::select! { _ = wait => {}, _ = w.0.notified() => {} }
                }
                None => wait.await,
            }
        }
    });
}

fn consent_tick(
    rt: &helm_chats::ChatRuntime,
    db: &helm_core::db::Database,
    kinds: &helm_consent::AllowKinds,
    events: &Arc<dyn EventSink>,
) {
    let now = helm_core::now_ms();
    let up = match helm_consent::store::upkeep(db, kinds, now) {
        Ok(u) => u,
        Err(e) => return log::warn!("consent upkeep: {}", e.message),
    };
    for chat in up.changed_chats {
        events.emit(helm_ipc::AppEvent::new("consent").with("chatId", chat));
    }
    // Pending Allow requests count in the attention summary; it emits only when it changed.
    rt.publish_attention();
    for d in up.deliveries {
        let sent = helm_chats::submit::host_send(
            rt,
            helm_chats::submit::HostSend {
                chat_id: &d.chat_id,
                submission_id: &d.submission_id,
                text: &d.text,
                origin: helm_chats::types::SubmissionOrigin::App,
                page: None,
                // The upkeep note names what it is: the user's decision relayed, or the notice
                // that the request expired.
                kind: helm_chats::types::MessageKind::parse(d.kind),
                wait: None,
            },
        );
        match sent {
            Ok(_) => {}
            // Gone or archived: the agent cannot be told; stop retrying. A stopping chat
            // ("busy") or a full house ("capacity") is retried at the next tick.
            Err(e) if e.code == "not_found" || e.code == "refused" => {
                log::info!(
                    "consent decision for {} not deliverable: {}",
                    d.chat_id,
                    e.message
                )
            }
            Err(e) => {
                log::warn!(
                    "consent decision for {}: {}; retrying",
                    d.chat_id,
                    e.message
                );
                continue;
            }
        }
        let _ = helm_consent::store::mark_delivered(db, &d.request_id, now);
    }
}

/// The host-tool seam: the registry, the worker lines, the op dispatcher's maintenance lock (so
/// mutating tools never overlap maintenance ops) and the dispatcher itself, which tools that act
/// through `api` ops call.
pub fn host_seam(dispatcher: &Arc<helm_ipc::Dispatcher>) -> helm_chats::HostSeam {
    let ctx = dispatcher.ctx();
    let registry = ctx
        .services
        .get::<helm_hosttools::HostToolRegistry>()
        .unwrap_or_else(|| Arc::new(host_tools()));
    let lines = ctx
        .services
        .get::<helm_hosttools::WorkerLines>()
        .unwrap_or_else(|| {
            let profile = ctx.services.get::<helm_core::profile::Profile>();
            Arc::new(worker_lines(profile.as_deref().map(|p| p.dir.as_path())))
        });
    let ops: Arc<dyn helm_hosttools::OpInvoker> = dispatcher.clone();
    helm_chats::HostSeam {
        ctx: ctx.clone(),
        tools: Arc::new(
            helm_hosttools::HostTools::new(registry)
                .with_maintenance(dispatcher.maintenance())
                .with_ops(ops),
        ),
        lines,
    }
}

/// Every allow kind (consent). Each crate adds one `register_allow_kinds` line.
pub fn allow_kinds() -> helm_consent::AllowKinds {
    let mut k = helm_consent::AllowKinds::new();
    helm_consent::register_allow_kinds(&mut k);
    helm_relay::register_allow_kinds(&mut k);
    helm_mcp::gmail::register_allow_kinds(&mut k);
    helm_mcp::owner_step::register_allow_kinds(&mut k);
    helm_mcp::server_change::register_allow_kinds(&mut k);
    helm_memindex::register_allow_kinds(&mut k);
    helm_logins::register_allow_kinds(&mut k);
    helm_paid::register_allow_kinds(&mut k);
    k
}

/// Reads what a chat is about to save, through the chat runtime.
struct SaveReader {
    rt: Arc<helm_chats::ChatRuntime>,
    limits: std::sync::Mutex<Limiter>,
}

/// How much reading saves may cost: as much as the question judge, except that none waits its turn,
/// because a call is waiting on each. Past it the plain checks decide.
const SAVE_READER_CAPS: Caps = Caps {
    running: 2,
    waiting: 0,
    per_hour: 60,
};

impl helm_skills::judge::Reader for SaveReader {
    fn may_read(&self, chat_id: &str) -> bool {
        // A chat that cannot be looked up is not read either.
        self.rt
            .db()
            .snapshot(|tx| helm_chats::on_local_model(tx, chat_id))
            .is_ok_and(|local| local == Some(false))
    }

    fn ask(&self, job: &serde_json::Value) -> Result<serde_json::Value, String> {
        // While the plan's limit is reached no helper can answer, so none is started.
        if helm_core::plan_limits::claude_shut(self.rt.db(), helm_core::now_ms()).is_some() {
            return Err("Claude is at its limit".into());
        }
        let limits = || self.limits.lock().unwrap_or_else(|p| p.into_inner());
        let slot = limits()
            .admit(helm_core::now_ms())
            .map_err(|_| "enough saves are being read")?;
        let answer = self.rt.spawner().run_gatekeeper(job);
        let mut limits = limits();
        limits.release(slot);
        // The helper's own failure comes back as an answer that names it.
        if answer.as_ref().map_or(true, |a| a.get("error").is_some()) {
            limits.note_failure(helm_core::now_ms());
        }
        answer
    }

    fn said(&self, chat_id: &str) -> Vec<String> {
        // The person's own words: a message from another chat or from Helm is not theirs.
        const OWN: [&str; 5] = ["typed", "answer", "remote", "telegram", "voice"];
        self.rt
            .db()
            .snapshot(|tx| helm_chats::triage::recent_turns(tx, chat_id))
            .unwrap_or_default()
            .iter()
            .filter(|t| t["from"].as_str().is_some_and(|f| OWN.contains(&f)))
            .filter_map(|t| t["text"].as_str().map(str::to_owned))
            .collect()
    }
}

/// Launch contributors: what each crate adds to every worker launch (`PATH`
/// prefixes, variables, system-prompt fragments; `helm_workers::contrib`). Each crate adds one
/// `add` line. Nothing contributed means a launch identical to one without this seam.
pub fn launch_contributors(
    db: &Arc<helm_core::db::Database>,
) -> helm_workers::contrib::LaunchContributors {
    // The prompt addendum layer owns the system-prompt text: one contributor
    // composing every section. Each crate adds one `register_section` line.
    let mut a = helm_hosttools::Addendum::new();
    a.register_section(Arc::new(helm_hosttools::sections::RepliesSection {
        db: db.clone(),
    }))
    .register_section(Arc::new(helm_hosttools::sections::AdoptedSection {
        id: "links",
        order: 20,
        inner: Arc::new(helm_panel::vault::VaultInstructions { db: db.clone() }),
    }))
    // Pictures and choices are not in a chat's own tool list: this line says where they are.
    .register_section(Arc::new(helm_hosttools::StaticSection {
        id: "cards",
        order: 35,
        text: helm_hosttools::show_images::CARDS_ADDENDUM,
    }))
    // The household library: where the phone's pictures and files land, and the one tool that
    // reaches them.
    .register_section(Arc::new(helm_hosttools::StaticSection {
        id: "library",
        order: 36,
        text: helm_library::LIBRARY_ADDENDUM,
    }))
    .register_section(Arc::new(knowledge_section(db)))
    .register_section(Arc::new(helm_itemlinks::ItemLinksSection))
    // How the user wants chats to work (run to completion, or check in), first in the addendum.
    .register_section(Arc::new(helm_gatekeeper::workmode::WorkmodeSection {
        db: db.clone(),
    }));
    // The knowledge layers: who a chat is for (its profile and project), and the rules of everyone
    // and of that person.
    if let Some(profile_dir) = db.path().parent() {
        let lookup = Arc::new(RuleFacts {
            inner: helm_skills::launch::DbLookup { db: db.clone() },
            profile_dir: profile_dir.to_path_buf(),
        });
        helm_skills::launch::set_lookup(lookup.clone());
        // What one version of a model has to be told, in the chats on that version only.
        a.register_section(Arc::new(helm_chats::advice::AdviceSection {
            db: db.clone(),
            profile_dir: profile_dir.to_path_buf(),
        }));
        a.register_section(Arc::new(helm_relay::channel::ChannelSection {
            db: db.clone(),
            profile_dir: profile_dir.to_path_buf(),
        }));
        a.register_section(Arc::new(helm_skills::launch::RulesSection::new(
            profile_dir.to_path_buf(),
            lookup,
        )));
    }
    let mut c = helm_workers::contrib::LaunchContributors::new();
    // Whose chat this is opens the system prompt, ahead of the addendum.
    c.add(Arc::new(helm_profiles::launch::WhoLaunch {
        db: db.clone(),
    }));
    // Where the chat sits (its board and folder), and the switch for the startup Stop hook.
    c.add(Arc::new(helm_projects::launch::ProjectLaunch {
        db: db.clone(),
    }));
    c.add(Arc::new(a));
    // A speaker chat is kept to its tool list, and a lean one gets a prompt of its own.
    if let Some(profile_dir) = db.path().parent() {
        c.add(Arc::new(helm_relay::lean::LeanSpeaker::new(
            profile_dir.to_path_buf(),
        )));
        // A Telegram group's chat runs lean and is kept to its group's few tools. The last
        // contributor to say a chat runs lean wins, so this one comes after the speaker's.
        c.add(Arc::new(helm_relay::tg_groups::GroupLaunch::new(
            profile_dir.to_path_buf(),
        )));
    }
    // The git stand-in goes first on every chat's PATH.
    if let Some(profile_dir) = db.path().parent() {
        c.add(Arc::new(helm_projects::guard::GitGuard::new(
            db.clone(),
            profile_dir.to_path_buf(),
        )));
    }
    c
}

#[cfg(test)]
mod host_tool_tests {
    use std::sync::Arc;

    /// Building the registry panics on a bad, unreserved, dropped or duplicate tool.
    #[test]
    fn every_host_tool_registers() {
        let reg = super::host_tools();
        for name in reg.names() {
            assert!(name.starts_with("app_"));
        }
        // A tool renamed out from under this list would be open to chats anyone may speak in.
        for name in helm_hosttools::dispatch::REACHES_CHATS {
            assert!(reg.names().any(|n| n == name), "{name} is no tool");
        }
        let names = |k: helm_hosttools::LaunchKeys| -> Vec<String> {
            reg.for_launch(&k).into_iter().map(|e| e.name).collect()
        };
        // Tool-surface baseline: every optional feature off, then the exact delta each adds.
        // A new tool, or one leaking past its condition, fails here.
        let base = [
            "app_this_chat",
            "app_palettes",
            "app_list_chats",
            "app_read_chat",
            "app_open_chat",
            "app_send_message",
            "app_create_chat",
            "app_fork_chat",
            "app_update_chat",
            "app_set_chat_archived",
            "app_stop_chat",
            "app_flag_attention",
            "app_roll_over",
            "app_queue_status",
            "app_queue_action",
            "app_list_projects",
            "app_create_project",
            "app_update_project",
            "app_read_project_context",
            "app_update_project_context",
            "app_worktree_status",
            "app_register_checkout",
            "app_get_settings",
            "app_update_settings",
            "app_list_attention",
            "app_list_failures",
            "app_update_attention",
            "app_list_saved_items",
            "app_save_item",
            "app_update_saved_item",
            "app_list_schedules",
            "app_create_schedule",
            "app_update_schedule",
            "app_cancel_schedule",
            "app_end_schedule",
            "app_feedback",
            "app_feedback_summary",
            "app_ide_context",
            "app_show_images",
            "app_offer_options",
            "app_progress",
            "app_pin_page",
            "app_list_pages",
            "app_open_panel",
            "app_forward_port",
            "app_list_forwards",
            "app_close_forward",
            "app_update",
            "app_request_allow",
            "app_list_mcp_servers",
            "app_add_mcp_server",
            "app_edit_mcp_server",
            "app_update_mcp_server",
            "app_remove_mcp_server",
            "app_allow_click_site",
            "app_set_mcp_secret",
            "app_set_mcp_level",
            "app_google_sign_in",
            "app_link_item",
            "app_gather_mode",
            "app_telegram_ask",
            "app_telegram_send",
            "app_telegram_gate",
            "app_telegram_standing",
            "app_telegram_group_send",
            "app_telegram_group_react",
            "app_telegram_group_note",
            "app_voice_show",
            "app_stage_settings",
            "app_channel_pc",
            "app_list_library",
            "app_read_library_item",
            "app_add_library_item",
            "app_update_library_item",
            "app_delete_library_item",
            "app_create_library_album",
            "app_update_library_album",
            "app_show_library_items",
            "app_logins",
            "app_wait_for",
            "app_background_result",
            "app_usage_summary",
            "app_gpu",
            "app_watch_video",
            "app_make_media",
            "app_list_knowledge",
            "app_save_rule",
            "app_save_memory",
            "app_remove_rule",
            "app_add_skill",
            "app_remove_skill",
            "app_computer",
            "app_memory_index",
            "app_startup_done",
            "app_project_startup",
            "app_health",
            "app_spanish_votes",
            "app_help",
            // The merged tools come after every tool; the tools above stay callable by their names.
            "app_chat",
            "app_attention",
            "app_schedule",
            "app_mcp_servers",
            "app_project",
            "app_saved",
            "app_knowledge",
            "app_pages",
            "app_settings",
            "app_library",
        ];
        assert_eq!(names(Default::default()), base);
        let delta = |k: helm_hosttools::LaunchKeys| -> Vec<String> {
            names(k)
                .into_iter()
                .filter(|n| !base.contains(&n.as_str()))
                .collect()
        };
        let pm = helm_hosttools::LaunchKeys {
            projects_mode: true,
            ..Default::default()
        };
        assert_eq!(delta(pm), ["app_repo_locations"]);
        let all = helm_hosttools::LaunchKeys {
            all_settings: true,
            ..Default::default()
        };
        assert!(
            delta(all).is_empty(),
            "the all-settings switch alone adds no tool"
        );
        let both = helm_hosttools::LaunchKeys {
            projects_mode: true,
            all_settings: true,
            ..Default::default()
        };
        assert_eq!(delta(both), ["app_repo_locations", "app_update_repo"]);
        let mcp = helm_hosttools::LaunchKeys {
            mcp_enabled: true,
            ..Default::default()
        };
        // MCP on alone lists no Gmail tools; they ride the host's own served condition — an
        // enabled Google accounts server with at least one signed-in account. (app_mcp_tools
        // itself is the worker's, not the host's.)
        assert!(
            delta(mcp).is_empty(),
            "the MCP switch alone adds no Gmail tool: {:?}",
            delta(mcp)
        );
        let gmail = helm_hosttools::LaunchKeys {
            mcp_enabled: true,
            gmail_accounts: true,
            ..Default::default()
        };
        assert_eq!(
            delta(gmail),
            [
                "app_gmail_search",
                "app_gmail_read",
                "app_gmail_thread",
                "app_gmail_labels",
                "app_gmail_label",
                "app_gmail_drafts",
                "app_gmail_draft",
                "app_gmail_trash",
                "app_gmail_send"
            ]
        );
        let web = helm_hosttools::LaunchKeys {
            web_tools: true,
            ..Default::default()
        };
        assert_eq!(delta(web), ["app_web_search"]);
        let local_without_key = helm_hosttools::LaunchKeys {
            local_chat: true,
            ..Default::default()
        };
        assert!(
            delta(local_without_key).is_empty(),
            "a local chat is offered web search only when the launch says a key is set"
        );
        let restricted = helm_hosttools::LaunchKeys {
            restricted: true,
            web_tools: true,
            ..both
        };
        assert!(names(restricted).is_empty());
        // The channel's cap covers the largest request any tool accepts.
        assert!(reg.largest_request() <= 32 * 1024);
        // The seam main.rs attaches can run ops (tools that act through them would refuse
        // everything otherwise).
        let d = Arc::new(helm_ipc::Dispatcher::new(
            helm_ipc::OpRegistry::new(),
            helm_ipc::OpCtx {
                services: Arc::new(helm_ipc::Services::new()),
                events: Arc::new(helm_ipc::NullSink),
            },
            false,
        ));
        assert!(super::host_seam(&d).tools.has_ops());
        // Building the kinds panics on a bad or duplicate kind; debug builds carry the test kind.
        let kinds = super::allow_kinds();
        assert_eq!(kinds.get("test_action").is_some(), cfg!(debug_assertions));
        assert!(kinds.applies_on_allow("protected_settings"));
        assert!(kinds.applies_on_allow("mcp_server_change"));
    }
}

#[cfg(test)]
mod launch_tests {
    /// A new folder for `test`, with a database in it.
    fn profile(test: &str) -> (std::path::PathBuf, std::sync::Arc<helm_core::db::Database>) {
        let now = helm_core::now_ms();
        let dir = std::env::temp_dir().join(format!("helm-{test}-{}-{now}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut reg = helm_core::db::MigrationRegistry::new();
        super::migrations(&mut reg);
        let db = helm_core::db::Database::open(&dir.join("t.sqlite3"), &reg).unwrap();
        (dir, std::sync::Arc::new(db))
    }

    /// The link-hint fragment reaches every launch: the list is not empty and adds a
    /// system-prompt fragment teaching the clickable link forms.
    #[test]
    fn launch_contributors_add_the_vault_instructions() {
        let (dir, db) = profile("launch");
        let list = super::launch_contributors(&db);
        assert!(!list.is_empty());
        let extras = list.collect(&helm_workers::contrib::LaunchCtx {
            chat_id: "c",
            cwd: "C:/w",
        });
        let prompt = helm_workers::contrib::system_prompt(&extras).unwrap_or_default();
        // The file-link part is always there; the vault part needs a known vault on the machine.
        assert!(
            prompt.contains("Helm shows your links in a side panel"),
            "the fragment teaches the clickable link forms"
        );
        assert_eq!(extras.lean, None, "an ordinary chat does not run lean");
        // A chat in a Telegram group's folder runs lean whatever else the list says, and is kept
        // to the group tools.
        let group = dir.join("tg-groups").join("someone").join("g100");
        let lean = list
            .collect(&helm_workers::contrib::LaunchCtx {
                chat_id: "c",
                cwd: &group.to_string_lossy(),
            })
            .lean
            .expect("a group chat runs lean");
        assert_eq!(
            lean.host_tools,
            ["app_telegram_group_send", "app_telegram_group_react"]
        );
    }

    /// A chat on the home folder is a house chat, and stays one once it has chats of its own.
    #[test]
    fn what_kind_of_chat_it_is_does_not_change_when_it_starts_others() {
        use helm_skills::launch::ChatLookup;
        let (dir, db) = profile("kind-of-chat");
        let facts = super::RuleFacts {
            inner: helm_skills::launch::DbLookup { db: db.clone() },
            profile_dir: dir.clone(),
        };
        for (cwd, household) in [(dir.clone(), true), (dir.join("work"), false)] {
            let cwd = cwd.to_string_lossy().into_owned();
            let chat = |parent: Option<&str>| {
                db.write(|tx| {
                    let id = helm_chats::store::create_chat(tx, &cwd, None, None, 1)?;
                    tx.execute(
                        "UPDATE chats SET parent_chat_id = ?2 WHERE id = ?1",
                        [Some(id.as_str()), parent],
                    )?;
                    Ok::<_, rusqlite::Error>(id)
                })
                .unwrap()
            };
            let id = chat(None);
            for with_children in [false, true] {
                if with_children {
                    chat(Some(&id));
                }
                let who = facts.of_chat(&id);
                assert_eq!(
                    (who.household, who.orchestrating),
                    (household, with_children),
                    "{cwd}"
                );
            }
        }
    }
}

#[cfg(test)]
mod surface_tests {
    use helm_hosttools::{CatalogueEntry, LaunchKeys};

    /// What the model is sent for one listed tool.
    fn sent(e: &CatalogueEntry) -> usize {
        serde_json::to_string(
            &serde_json::json!({"name": e.name, "description": e.description, "inputSchema": e.input_schema}),
        )
        .unwrap()
        .len()
    }

    fn everything_on() -> LaunchKeys {
        LaunchKeys {
            projects_mode: true,
            all_settings: true,
            mcp_enabled: true,
            gmail_accounts: true,
            web_tools: true,
            ..Default::default()
        }
    }

    /// What a chat pays for Helm's tools. A chat's own list holds only the core tools; the rest are
    /// found by group, and families are merged. The caps leave a little room: a tool added to the
    /// core list, or a description grown past its cap, fails here.
    ///
    /// The caps were set to the measured current list plus a small margin — a few hundred
    /// characters and one visible tool over what this PC prints with `HELM_PRINT_BUDGET=1`
    /// today. Nothing was added to or trimmed from the core list for them; they leave room so
    /// ordinary drift trips here instead of cutting teaching agents need. Trimming wordy
    /// descriptions is a separate job, not something these numbers stand for.
    #[test]
    fn a_chats_own_tool_list_stays_small_and_every_description_stays_short() {
        let reg = super::host_tools();
        for (label, keys, listed_cap, visible_cap) in [
            // Three more for the Telegram group tools: never core, found on demand, and the only
            // tools a group's own chat may call. One more for app_telegram_standing: never core,
            // found on demand under telegram. app_library is the same shape as app_saved — never
            // core, found on demand under library, its eight members aliases.
            // 500 characters more for app_roll_over, listed so that a chat sees it can do it itself.
            // One more listed by name since the two rating tools no longer sit behind one.
            // One more for app_palettes, one for app_health: never core, read by the phone app.
            // One more for app_logins: never core, found on demand under logins.
            // One more for app_spanish_votes: never core, read by the scheduled review.
            // One more for app_make_media: never core, found on demand under media.
            ("default", LaunchKeys::default(), 12_500, 63),
            ("everything on", everything_on(), 13_500, 75),
        ] {
            let all = reg.for_launch(&keys);
            let visible: Vec<_> = all.iter().filter(|e| e.alias_of.is_none()).collect();
            let listed: Vec<_> = visible.iter().filter(|e| e.core).collect();
            let chars: usize = listed.iter().map(|e| sent(e)).sum();
            if std::env::var("HELM_PRINT_BUDGET").is_ok() {
                println!(
                    "BUDGET {label}: {} entries, {} visible, {} listed ({chars} chars); visible total {} chars",
                    all.len(),
                    visible.len(),
                    listed.len(),
                    visible.iter().map(|e| sent(e)).sum::<usize>()
                );
            }
            assert!(
                chars <= listed_cap,
                "{label}: the core tools are {chars} characters, over {listed_cap}"
            );
            assert!(
                visible.len() <= visible_cap,
                "{label}: {} tools",
                visible.len()
            );
            for e in &visible {
                assert!(
                    e.description.chars().count() <= 520,
                    "{} has a {}-character description; the rest belongs in its guidelines",
                    e.name,
                    e.description.chars().count()
                );
                assert!(!e.group.is_empty(), "{} has no group", e.name);
            }
            // A merged tool's old names stay in the catalogue, marked, so they still answer.
            for f in reg.facades() {
                for (_, member) in f.actions {
                    if let Some(e) = all.iter().find(|e| e.name == *member) {
                        assert_eq!(e.alias_of.as_ref().map(|a| a.tool.as_str()), Some(f.name));
                    }
                }
            }
        }
        // Every help topic fits the cap, in parts if need be, and the merged tools say all they do.
        let every = helm_hosttools::LaunchKeys {
            projects_mode: true,
            all_settings: true,
            mcp_enabled: true,
            gmail_accounts: true,
            web_tools: true,
            ..Default::default()
        };
        for name in reg.names() {
            // The worker's own tools have no topic: no launch lists them.
            if reg.get(name).unwrap().spec.availability.when == helm_hosttools::Condition::Worker {
                continue;
            }
            let topic = format!("tool/{name}");
            let mut part = 1;
            loop {
                let t = if part == 1 {
                    topic.clone()
                } else {
                    format!("{topic}#{part}")
                };
                let v = helm_hosttools::help::answer(&reg, None, "c", &every, Some(&t), 0).unwrap();
                assert!(
                    v["text"].as_str().unwrap().chars().count()
                        <= helm_hosttools::help::MAX_TOPIC_CHARS
                );
                if v.get("continues").is_none() {
                    break;
                }
                part += 1;
            }
        }
        for f in reg.facades() {
            assert!(
                f.guidelines.chars().count() <= helm_hosttools::help::MAX_TOPIC_CHARS,
                "{}",
                f.name
            );
            for (action, _) in f.actions {
                helm_hosttools::help::answer(
                    &reg,
                    None,
                    "c",
                    &every,
                    Some(&format!("tool/{}/{action}", f.name)),
                    0,
                )
                .unwrap();
            }
        }
    }
}
