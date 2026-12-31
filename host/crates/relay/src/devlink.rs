//! The device wire over the hub line.
//!
//! [`HubLink`] is the production [`DeviceLink`]: frames the device crate sends go up the line the
//! relay client keeps open, and the `devices`, `dev_call`, `dev_result` and `dev_push` frames the
//! hub sends come back down to whoever subscribed. A frame is sent only while the line is up and
//! is never queued for a later line, so a request that cannot go fails at once and says so.
//!
//! [`attach`] wires the host side: it builds the production chat port, starts the service that
//! answers other devices (and carries the ports forwarded between PCs), hands it the app's event
//! tap, and has the device announce itself after the household switches on every new line.

use crate::client::{Client, DeviceSink, LineHandle, LineState};
use crate::{telegram, voice};
use helm_chats::ChatRuntime;
use helm_devices::host::HostPort;
use helm_devices::link::{BoxFut, DeviceLink, FrameCb};
use helm_devices::serve::{ChatPort, ChatState, PortResult, SentFile, TypedOn};
use helm_devices::wire::{
    AnswerArgs, ArchiveArgs, ConsentDecideArgs, CreateArgs, DeviceInfo, DevicePerson, FastModeArgs,
    ForkArgs, Frame, Hello, MarkReadArgs, MoveProfileArgs, MuteArgs, OrganizeArgs, RemoteChat,
    RenameArgs, RollOverArgs, RolloverSizeArgs, SetModelArgs, ShareArgs, SidebarStateArgs,
};
use helm_devices::{EventTap, Service};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

type Hook = Arc<dyn Fn() + Send + Sync>;
type Cb = Arc<dyn Fn(Frame) + Send + Sync>;
type PersonFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;
type PeopleFn = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub struct HubLink {
    line: Arc<LineHandle>,
    /// Reads the hub person this machine is paired as from the saved connection.
    read_person: PersonFn,
    /// Reads the hub people of this install's linked profiles, the home profile's first: who
    /// this PC acts for.
    read_people: PeopleFn,
    /// That person, read when the link was made and again on every new line (a new pairing
    /// always brings a new line).
    person: Mutex<Option<String>>,
    // Callbacks are kept as `Arc`s and copied out before they run, so one that calls back into
    // the link (to subscribe, or to send) never finds its locks held.
    frames: Mutex<Vec<Cb>>,
    ups: Mutex<Vec<Hook>>,
    downs: Mutex<Vec<Hook>>,
}

impl HubLink {
    pub fn new(
        line: Arc<LineHandle>,
        read_person: PersonFn,
        read_people: PeopleFn,
    ) -> Arc<HubLink> {
        let person = read_person();
        Arc::new(HubLink {
            line,
            read_person,
            read_people,
            person: Mutex::new(person),
            frames: Mutex::new(Vec::new()),
            ups: Mutex::new(Vec::new()),
            downs: Mutex::new(Vec::new()),
        })
    }

    /// Run `hook` whenever a new line comes up, after the household switches went up.
    pub fn on_up(&self, hook: impl Fn() + Send + Sync + 'static) {
        lock(&self.ups).push(Arc::new(hook));
    }

    /// Run `hook` whenever the line goes down.
    pub fn on_down(&self, hook: impl Fn() + Send + Sync + 'static) {
        lock(&self.downs).push(Arc::new(hook));
    }
}

impl DeviceLink for HubLink {
    fn send(&self, frame: Frame) -> bool {
        self.line.device_frame(frame.to_value())
    }

    fn subscribe(&self, cb: FrameCb) {
        lock(&self.frames).push(Arc::from(cb));
    }

    fn up(&self) -> bool {
        self.line.state() == LineState::Online
    }

    fn person_id(&self) -> Option<String> {
        lock(&self.person).clone()
    }

    /// The hub people this PC acts for, read from the profiles table as it is now — a profile
    /// linked or removed since the line came up counts at once. With no profiles table yet the
    /// line's own person is all there is, as before.
    fn people(&self) -> Vec<String> {
        let people = (self.read_people)();
        if people.is_empty() {
            self.person_id().into_iter().collect()
        } else {
            people
        }
    }
}

impl DeviceSink for HubLink {
    fn frame(&self, frame: Value) {
        // A frame of a type this build does not know is ignored, as an old Helm ignores ours.
        let Some(f) = Frame::from_value(frame) else {
            return;
        };
        let cbs = lock(&self.frames).clone();
        for cb in cbs {
            cb(f.clone());
        }
    }

    fn line_up(&self) {
        let person = (self.read_person)();
        *lock(&self.person) = person;
        let hooks = lock(&self.ups).clone();
        for h in hooks {
            h();
        }
    }

    fn line_down(&self) {
        let hooks = lock(&self.downs).clone();
        for h in hooks {
            h();
        }
    }
}

/// The host port with this crate's channel claims bolted on. The plain port reads the profiles
/// table only, so its Telegram and voice claims are the defaults (the home profile's on, the
/// others' off); this answers `people` from each profile's own policy files, which is what the
/// switches in Settings → Hub actually set. Everything else goes straight through.
///
/// A method left out here still compiles when the trait has a default for it, and the PC then
/// answers other PCs with that default: the test below keeps the list whole.
struct ChannelPort {
    port: Arc<HostPort>,
    db: Arc<helm_core::db::Database>,
    profile_dir: PathBuf,
}

impl ChatPort for ChannelPort {
    fn people(&self) -> Vec<DevicePerson> {
        let rows = match self
            .db
            .snapshot(|tx| helm_profiles::store::linked_claims(tx))
        {
            Ok(rows) => rows,
            Err(_) => return Vec::new(),
        };
        crate::people::migrate(&self.profile_dir, &self.db);
        rows.into_iter()
            .map(|(profile_id, person_id, is_home)| {
                let tg = crate::people::telegram_paths(&self.profile_dir, &profile_id);
                let vo = crate::people::voice_paths(&self.profile_dir, &profile_id);
                let sp = crate::speaker::paths(&self.profile_dir, &profile_id);
                let tg = telegram::load_file(&tg.policy);
                DevicePerson {
                    person_id,
                    telegram: telegram::takes_telegram(&tg, is_home),
                    stand_in: telegram::stands_in(&tg, is_home),
                    voice: voice::takes_voice(&voice::load_file(&vo.policy), is_home),
                    speaker: crate::speaker::takes_speaker(
                        &crate::speaker::load_file(&sp.policy),
                        is_home,
                    ),
                }
            })
            .collect()
    }

    fn device(&self) -> DeviceInfo {
        self.port.device()
    }
    fn typed_on(&self, chat_id: &str) -> Option<TypedOn> {
        self.port.typed_on(chat_id)
    }
    fn set_typed_on(&self, chat_id: &str, typed: TypedOn) {
        self.port.set_typed_on(chat_id, typed)
    }
    fn clear_typed_on(&self, chat_id: &str, before: i64) {
        self.port.clear_typed_on(chat_id, before)
    }
    fn run_allowed(&self) -> bool {
        self.port.run_allowed()
    }
    fn hello(&self) -> BoxFut<'_, PortResult<Hello>> {
        self.port.hello()
    }
    fn hello_as(&self, person_id: String) -> BoxFut<'_, PortResult<Hello>> {
        self.port.hello_as(person_id)
    }
    fn reserved_ports(&self) -> Vec<u16> {
        self.port.reserved_ports()
    }
    fn remote_chat(&self, record: helm_chats::types::ChatRecord) -> RemoteChat {
        self.port.remote_chat(record)
    }
    fn chats(&self, since: i64) -> BoxFut<'_, PortResult<(Vec<RemoteChat>, i64)>> {
        self.port.chats(since)
    }
    fn chat(&self, chat_id: String) -> BoxFut<'_, PortResult<ChatState>> {
        self.port.chat(chat_id)
    }
    fn rows_since(
        &self,
        chat_id: String,
        since: i64,
        limit: i64,
    ) -> BoxFut<'_, PortResult<(Vec<helm_chats::types::MessageRow>, bool)>> {
        self.port.rows_since(chat_id, since, limit)
    }
    fn page(
        &self,
        chat_id: String,
        before: Option<i64>,
        limit: usize,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.page(chat_id, before, limit)
    }
    fn page_stack(
        &self,
        chat_id: String,
        before: Option<i64>,
        after: Option<i64>,
        around: Option<i64>,
        stack: bool,
        limit: usize,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port
            .page_stack(chat_id, before, after, around, stack, limit)
    }
    fn chat_stack(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.chat_stack(chat_id)
    }
    fn stack_find(
        &self,
        chat_id: String,
        query: String,
        include_activity: Option<bool>,
        limit: Option<i64>,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port
            .stack_find(chat_id, query, include_activity, limit)
    }
    fn claim_send(&self, client_id: &str, chat_id: &str) -> PortResult<bool> {
        self.port.claim_send(client_id, chat_id)
    }
    fn release_send(&self, client_id: &str) {
        self.port.release_send(client_id)
    }
    fn send(
        &self,
        chat_id: String,
        client_id: String,
        text: String,
        from: Option<String>,
        device: DeviceInfo,
        files: Vec<SentFile>,
        page: Option<helm_devices::wire::PageOrigin>,
        kind: Option<String>,
        extra: helm_devices::serve::SendExtra,
    ) -> BoxFut<'_, PortResult<()>> {
        self.port.send(
            chat_id, client_id, text, from, device, files, page, kind, extra,
        )
    }
    fn chat_call(&self, a: helm_devices::wire::ChatCallArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.chat_call(a)
    }
    fn stop(&self, chat_id: String, no_resend: bool) -> BoxFut<'_, PortResult<()>> {
        self.port.stop(chat_id, no_resend)
    }
    fn answer(&self, a: AnswerArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.answer(a)
    }
    fn consent(&self, chat_id: String) -> BoxFut<'_, PortResult<Vec<Value>>> {
        self.port.consent(chat_id)
    }
    fn consent_decide(&self, a: ConsentDecideArgs, via: String) -> BoxFut<'_, PortResult<()>> {
        self.port.consent_decide(a, via)
    }
    fn consent_states(&self, chat_id: String) -> BoxFut<'_, PortResult<Vec<Value>>> {
        self.port.consent_states(chat_id)
    }
    fn create(&self, a: CreateArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.create(a)
    }
    fn set_model(&self, a: SetModelArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.set_model(a)
    }
    fn set_fast_mode(&self, a: FastModeArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.set_fast_mode(a)
    }
    fn set_rollover(&self, a: RolloverSizeArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.set_rollover(a)
    }

    fn set_sidebar_state(&self, a: SidebarStateArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.set_sidebar_state(a)
    }
    fn rename(&self, a: RenameArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.rename(a)
    }
    fn archive(&self, a: ArchiveArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.archive(a)
    }
    fn share(&self, a: ShareArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.share(a)
    }
    fn fork(&self, a: ForkArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.fork(a)
    }
    fn compact(&self, chat_id: String) -> BoxFut<'_, PortResult<()>> {
        self.port.compact(chat_id)
    }
    fn roll_over(&self, a: RollOverArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.roll_over(a)
    }
    fn edit_open(&self, a: helm_devices::wire::EditOpenArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.edit_open(a)
    }
    fn resend(&self, a: helm_devices::wire::ResendArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.resend(a)
    }
    fn delete(&self, chat_id: String) -> BoxFut<'_, PortResult<()>> {
        self.port.delete(chat_id)
    }
    fn side_resolve(
        &self,
        a: helm_devices::wire::SideResolveArgs,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.side_resolve(a)
    }
    fn skills(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.skills(chat_id)
    }
    fn cost(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.cost(chat_id)
    }
    fn context(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.context(chat_id)
    }
    fn export_markdown(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.export_markdown(chat_id)
    }
    fn organize(&self, a: OrganizeArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.organize(a)
    }
    fn mark_unread(&self, chat_id: String) -> BoxFut<'_, PortResult<()>> {
        self.port.mark_unread(chat_id)
    }
    fn mark_read(&self, a: MarkReadArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.mark_read(a)
    }
    fn set_muted(&self, a: MuteArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.set_muted(a)
    }
    fn move_profile(&self, a: MoveProfileArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.move_profile(a)
    }
    fn set_permission(
        &self,
        a: helm_devices::wire::SetPermissionArgs,
    ) -> BoxFut<'_, PortResult<()>> {
        self.port.set_permission(a)
    }
    fn verbosity_get(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.verbosity_get(chat_id)
    }
    fn verbosity_set(
        &self,
        a: helm_devices::wire::VerbositySetArgs,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.verbosity_set(a)
    }
    fn gather_get(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.gather_get(chat_id)
    }
    fn gather_set(&self, a: helm_devices::wire::GatherSetArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.gather_set(a)
    }
    fn picture_count_get(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.picture_count_get(chat_id)
    }
    fn picture_count_set(
        &self,
        a: helm_devices::wire::PictureCountSetArgs,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.picture_count_set(a)
    }
    fn picture_pick(&self, a: helm_devices::wire::PictureRefArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.picture_pick(a)
    }
    fn picture_variations(
        &self,
        a: helm_devices::wire::PictureRefArgs,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.picture_variations(a)
    }
    fn context_on(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.context_on(chat_id)
    }
    fn quick_open(&self, a: helm_devices::wire::QuickOpenArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.quick_open(a)
    }
    fn chat_folder(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.chat_folder(chat_id)
    }
    fn panel_read(&self, a: helm_devices::serve::PanelRead) -> BoxFut<'_, PortResult<Value>> {
        self.port.panel_read(a)
    }
    fn attachment(
        &self,
        a: helm_devices::wire::AttachmentGetArgs,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.attachment(a)
    }
    fn pages_list(&self, who: helm_devices::serve::PageScope) -> BoxFut<'_, PortResult<Value>> {
        self.port.pages_list(who)
    }
    fn pages_files(
        &self,
        who: helm_devices::serve::PageScope,
        a: helm_devices::wire::PageRefArgs,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.pages_files(who, a)
    }
    fn pages_read(
        &self,
        who: helm_devices::serve::PageScope,
        a: helm_devices::wire::PagesReadArgs,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.pages_read(who, a)
    }
    fn panel_stage(
        &self,
        a: helm_devices::wire::PanelStageArgs,
        stage: bool,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.panel_stage(a, stage)
    }
    fn board_connection(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.board_connection(chat_id)
    }
    fn board_read(&self, a: helm_devices::wire::BoardReadArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.board_read(a)
    }
    fn board_cancel(
        &self,
        a: helm_devices::wire::BoardCancelArgs,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.board_cancel(a)
    }
    fn warm(&self, chat_id: String) -> BoxFut<'_, PortResult<()>> {
        self.port.warm(chat_id)
    }
    fn tool_stop(&self, a: helm_devices::wire::ToolStopArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.tool_stop(a)
    }
    fn submission(&self, a: helm_devices::wire::SubmissionArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.submission(a)
    }
    fn checkpoint(&self, a: helm_devices::wire::CheckpointArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.checkpoint(a)
    }
    fn title_suggest(&self, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.title_suggest(chat_id)
    }
    fn attention_rows(&self, chat_ids: Vec<String>) -> BoxFut<'_, PortResult<Value>> {
        self.port.attention_rows(chat_ids)
    }
    fn item_links(&self, chat_ids: Vec<String>) -> BoxFut<'_, PortResult<Value>> {
        self.port.item_links(chat_ids)
    }
    fn snooze(&self, a: helm_devices::wire::SnoozeArgs) -> BoxFut<'_, PortResult<()>> {
        self.port.snooze(a)
    }
    fn address(&self, chat_id: String) -> BoxFut<'_, PortResult<()>> {
        self.port.address(chat_id)
    }
    fn defaults_get(&self, person_id: String, chat_id: String) -> BoxFut<'_, PortResult<Value>> {
        self.port.defaults_get(person_id, chat_id)
    }
    fn defaults_set(
        &self,
        person_id: String,
        a: helm_devices::wire::DefaultsArgs,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.defaults_set(person_id, a)
    }
    fn project_create(
        &self,
        a: helm_devices::wire::ProjectCreateArgs,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.project_create(a)
    }
    fn project_set(&self, a: helm_devices::wire::ProjectSetArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.project_set(a)
    }
    fn project_set_as(
        &self,
        person_id: String,
        a: helm_devices::wire::ProjectSetArgs,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.project_set_as(person_id, a)
    }
    fn chat_brief(&self, chat_id: String) -> BoxFut<'_, PortResult<Option<RemoteChat>>> {
        self.port.chat_brief(chat_id)
    }
    fn shown(&self, local_op: &'static str, args: Value) -> BoxFut<'_, PortResult<Value>> {
        self.port.shown(local_op, args)
    }
    fn blob_read(&self, a: helm_devices::wire::BlobReadArgs) -> BoxFut<'_, PortResult<Value>> {
        self.port.blob_read(a)
    }
    fn mcp_list(&self) -> BoxFut<'_, PortResult<Value>> {
        self.port.mcp_list()
    }
    fn computer(&self, from: String, args: Value) -> BoxFut<'_, PortResult<Value>> {
        self.port.computer(from, args)
    }
    fn browser(&self, key: String, person: String, args: Value) -> BoxFut<'_, PortResult<Value>> {
        self.port.browser(key, person, args)
    }
    fn move_step(
        &self,
        from: DeviceInfo,
        person_id: String,
        step: helm_devices::wire::MoveOp,
    ) -> BoxFut<'_, PortResult<Value>> {
        self.port.move_step(from, person_id, step)
    }
    fn move_went(&self, move_id: String, device: String) -> BoxFut<'_, PortResult<bool>> {
        self.port.move_went(move_id, device)
    }
    fn move_offered(&self, chat_id: &str, device: &str) -> bool {
        self.port.move_offered(chat_id, device)
    }
}

/// Start answering other devices: needs the relay client, the app's event tap and the chat
/// runtime among the services, and the op dispatcher for what changes a chat.
pub fn attach(dispatcher: &Arc<helm_ipc::Dispatcher>) {
    let services = &dispatcher.ctx().services;
    let (Some(client), Some(tap), Some(rt)) = (
        services.get::<Client>(),
        services.get::<EventTap>(),
        services.get::<ChatRuntime>(),
    ) else {
        return;
    };
    let line = client.handle();
    let reader = client.clone();
    let read_people: PeopleFn = match services.get::<helm_core::db::Database>() {
        Some(db) => {
            let db = db.clone();
            Arc::new(move || {
                db.snapshot(|tx| helm_profiles::store::linked_person_ids(tx))
                    .unwrap_or_default()
            }) as PeopleFn
        }
        None => Arc::new(Vec::new),
    };
    let link = HubLink::new(
        line.clone(),
        Arc::new(move || reader.paired_person()),
        read_people,
    );
    let port: Arc<dyn ChatPort> = match (
        services.get::<helm_core::db::Database>(),
        services.get::<helm_core::profile::Profile>(),
    ) {
        (Some(db), Some(prof)) => Arc::new(ChannelPort {
            port: HostPort::new(dispatcher.clone()),
            db: db.clone(),
            profile_dir: prof.dir.clone(),
        }),
        // Without the profiles table the plain port answers with the old single-person claim.
        _ => HostPort::new(dispatcher.clone()),
    };
    let service = Service::new(port, link.clone(), rt.handle().clone());
    let announce = service.clone();
    link.on_up(move || announce.announce());
    // Ports forwarded either way end with the line; the window hears when its list changes.
    let down = service.clone();
    link.on_down(move || down.line_down());
    let events = dispatcher.ctx().events.clone();
    service.on_forwards_changed(move || {
        events.emit(helm_ipc::AppEvent::new("devices_forwards_changed"))
    });
    // The watching side: this PC's copy of the other devices' chats, and the routing of the
    // chat ops that name one.
    if let (Some(db), Some(slot), Some(routes)) = (
        services.get::<helm_core::db::Database>(),
        services.get::<helm_devices::MirrorSlot>(),
        services.get::<helm_chats::remote::RemoteSlot>(),
    ) {
        let mirror = helm_devices::Mirror::new(
            db,
            link.clone(),
            dispatcher.ctx().events.clone(),
            rt.handle().clone(),
            services.get::<helm_devices::PeopleSync>(),
            services.get::<helm_chats::clock::Clock>(),
        );
        let up = mirror.clone();
        link.on_up(move || up.line_up());
        let down = mirror.clone();
        link.on_down(move || down.line_down());
        routes.attach(Arc::new(mirror.clone()));
        tap.attach_mirror(mirror.clone());
        slot.attach(mirror);
        helm_devices::moves::resume(dispatcher.ctx(), rt.handle());
    }
    tap.attach(service.clone());
    client.attach_devices(link);
    // A line that came up before this ran has already passed its announcement.
    if line.state() == LineState::Online {
        service.announce();
    }
}

#[cfg(test)]
mod tests {
    /// The names of the methods written at the first level of the block that starts at `head`.
    fn methods(source: &str, head: &str) -> Vec<String> {
        let source = source.replace("\r\n", "\n");
        let body = source.split_once(head).expect("the block is there").1;
        let body = body.split_once("\n}\n").expect("the block ends").0;
        body.lines()
            .filter_map(|l| l.strip_prefix("    fn "))
            .map(|l| l.split(['(', '<']).next().unwrap_or_default().to_owned())
            .collect()
    }

    #[test]
    fn the_channel_port_passes_every_call_on() {
        let asked = methods(
            include_str!("../../devices/src/serve.rs"),
            "pub trait ChatPort",
        );
        let passed = methods(
            include_str!("devlink.rs"),
            "impl ChatPort for ChannelPort {",
        );
        let missing: Vec<_> = asked.iter().filter(|m| !passed.contains(m)).collect();
        assert!(asked.len() > 50, "the trait was read: {}", asked.len());
        assert!(missing.is_empty(), "not passed on: {missing:?}");
    }
}
