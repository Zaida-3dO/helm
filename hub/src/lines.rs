//! The relay lines of every connected machine.
//!
//! One [`Line`] per client, made the first time that client connects and kept for the life of the
//! hub: a newer connection from the same client replaces the older one inside its `Line`, while
//! different clients' lines coexist. A person's messages are routed by [`Lines::route_for`]:
//! the PC that person pinned, else the one that took their last message, else their own PCs,
//! else any PC that acts for them ([`PersonRoute`] wraps it for the Telegram bridge). A frame
//! naming the person it acts for is checked against what the sending machine may do before it
//! is tagged with that person.
//!
//! Household questions (`peer` frames) are answered here too: each line's forwarding task hands
//! them to `peer.rs` and sends the `peer_result` back down the line they came from. The voice
//! frames go to the receiver [`Lines::voice_receiver`] hands out (dropped while there is none).
//! The device and knowledge frames (`device`, `dev`, `dev_push`, `kn_pull`, `kn_put`) are answered
//! here too, by `devices.rs` and `knowledge.rs`; a line coming up or dropping refreshes the
//! household's device list. A machine's speech heartbeat (`speech_beat`) is noted here too: it goes
//! to the hub's own view of the speech server's health, never to another machine's bridge.
//! Everything else a line sends up (the Telegram frames) goes to the one receiver [`Lines::new`]
//! returns.

use crate::auth::{Client, Scope};
use crate::devices;
use crate::knowledge;
use crate::launcher::{self, Launchers, Machine, Plan, Reason};
use crate::peer::{self, Asker};
use crate::registry::Registry;
use crate::relay::{Channel, Line, Route, Upstream};
use crate::server::AppState;
use crate::stt::SttHealth;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::mpsc;

/// How many `tg_file` uploads may be in flight across the whole hub at once, whichever lines
/// they came in on: one semaphore on [`Lines`], shared by every line. Each one holds its base64
/// frame (~67 MB at most), the decoded bytes (up to 50 MB) and the request body built from them,
/// three to four times the file; a task that merely waits still carries the frame, so an
/// uncapped burst of them would bury a home hub. Unlike a device call an over-cap upload is
/// refused now — with `telegram_file_result ok:false` — rather than queued: nothing was sent,
/// and the asking PC can retry shortly. Only a `tg_file` frame may be that big at all; any
/// other type over the ordinary limit ends its line before it is parsed (`relay::oversize`).
const MAX_FILE_UPLOADS: usize = 2;

/// How long none of a person's PCs has been up before another household PC takes their Telegram:
/// long enough that a restart or a dropped line does not hand a conversation to another PC.
const STAND_IN_AFTER_MS: i64 = 2 * 60_000;

/// What a `route_pin` asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RouteWish {
    /// The PC that asks takes the channel.
    ThisPc,
    /// The PC of this name does.
    Machine(String),
    /// Automatic routing decides again.
    Automatic,
    /// Nothing changes; only the answer is wanted.
    Show,
}

#[derive(Clone)]
struct Slot {
    person_id: i64,
    machine: String,
    line: Arc<Line>,
    /// Whether the client's token has the `peer` scope, as of its last connection.
    peer: bool,
}

/// What a line sent up that is not a call result: the person it acts for, the machine that sent
/// it, and the frame. The sender travels with it so an answer can go back to that machine — a
/// question one PC asked is not another PC's to answer.
pub type PersonUpstream = (i64, i64, Upstream);

pub struct Lines {
    slots: Mutex<HashMap<i64, Slot>>,
    upstream: mpsc::UnboundedSender<PersonUpstream>,
    /// For the household questions: who the people and their machines are.
    registry: Arc<Mutex<Registry>>,
    /// Where the voice frames go, once the voice bridge asked for them.
    voice: Mutex<Option<mpsc::UnboundedSender<PersonUpstream>>>,
    /// Where a room speaker's reply frames go, once the speaker bridge asked for them.
    speaker: Mutex<Option<mpsc::UnboundedSender<PersonUpstream>>>,
    /// The hub's state, for the knowledge frames (they read and write the store). Set by
    /// [`Lines::bind`] when the router is made.
    state: Mutex<Option<Weak<AppState>>>,
    /// For each person and channel, the client that acknowledged that person's last message
    /// there. Second only to a stored pin when [`Lines::route_for`] picks; a client that is no
    /// longer a candidate (line down, no longer acts for them, channel off) simply never wins.
    sticky: Mutex<HashMap<(i64, Channel), i64>>,
    /// PCs chosen for a person's channel while they were off: each is told to take it, once, when
    /// it next says what it takes. Choosing again while the hub forgot this (a restart) asks again.
    owed_takes: Mutex<HashMap<(i64, Channel), i64>>,
    /// When the hub started, in Unix ms, and [`STAND_IN_AFTER_MS`] (a test shortens it).
    started_at: i64,
    stand_in_after: AtomicI64,
    /// The Telegram bot, while it runs, so a profile's `tg_link` / `tg_unlink` / `tg_status` can
    /// be answered on the line that asked (see `telegram.rs`).
    telegram: Mutex<Option<Weak<crate::telegram::Telegram>>>,
    /// The hub's view of the speech server's health, and its health port, while the speech line is
    /// on ([`Lines::bind_speech`]): where each machine's `speech_beat` frame goes.
    speech: Mutex<Option<(Arc<SttHealth>, u16)>>,
    /// Each machine's launcher line, and what the hub has done to start or wake it.
    launchers: Arc<Launchers>,
    /// The hub-wide cap on file uploads in flight ([`MAX_FILE_UPLOADS`]).
    file_uploads: Arc<tokio::sync::Semaphore>,
    /// Whether the hub renders Telegram text as HTML, put in every line's `welcome`. Set once at
    /// startup, before any line connects ([`Lines::set_html`]).
    html: AtomicBool,
}

impl Lines {
    /// The launcher lines (`launcher.rs`), which start Helm on a PC that is not running it.
    pub fn launchers(&self) -> &Arc<Launchers> {
        &self.launchers
    }

    /// Let the lines reach the Telegram bot, for the link questions a profile asks. Called by
    /// [`crate::telegram::Telegram::attach`].
    pub fn bind_telegram(&self, bot: &Arc<crate::telegram::Telegram>) {
        *self.telegram.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::downgrade(bot));
    }

    /// The bot, while it runs.
    pub fn telegram(&self) -> Option<Arc<crate::telegram::Telegram>> {
        self.telegram
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(Weak::upgrade)
    }

    /// Where speech heartbeats go: the hub's own view of the speech server's health, and the port
    /// of its health address. Called once at startup when the speech line is on, before any line
    /// connects; until then `speech_beat` frames are ignored.
    pub fn bind_speech(&self, health: Arc<SttHealth>, port: u16) {
        *self.speech.lock().unwrap_or_else(|p| p.into_inner()) = Some((health, port));
    }

    /// The speech server's health port while the speech line is on: put in every `welcome` so a
    /// machine that hosts the server itself can check its own loopback address without being told
    /// where the hub reaches it. `None`: no speech line on this hub.
    pub fn speech_port(&self) -> Option<u16> {
        let g = self.speech.lock().unwrap_or_else(|p| p.into_inner());
        g.as_ref().map(|(_, port)| *port)
    }

    fn speech_health(&self) -> Option<Arc<SttHealth>> {
        let g = self.speech.lock().unwrap_or_else(|p| p.into_inner());
        g.as_ref().map(|(health, _)| health.clone())
    }

    /// The registry, plus the receiver for everything the lines send up. Each frame is tagged
    /// with its person so the Telegram bridge of that person handles it.
    pub fn new(registry: Arc<Mutex<Registry>>) -> (Self, mpsc::UnboundedReceiver<PersonUpstream>) {
        let (upstream, rx) = mpsc::unbounded_channel();
        (
            Lines {
                slots: Mutex::new(HashMap::new()),
                upstream,
                launchers: Arc::new(Launchers::new(registry.clone())),
                registry,
                voice: Mutex::new(None),
                speaker: Mutex::new(None),
                telegram: Mutex::new(None),
                speech: Mutex::new(None),
                state: Mutex::new(None),
                sticky: Mutex::new(HashMap::new()),
                owed_takes: Mutex::new(HashMap::new()),
                started_at: crate::telegram::now_ms(),
                stand_in_after: AtomicI64::new(STAND_IN_AFTER_MS),
                file_uploads: Arc::new(tokio::sync::Semaphore::new(MAX_FILE_UPLOADS)),
                html: AtomicBool::new(false),
            },
            rx,
        )
    }

    /// Whether the hub renders Telegram text as HTML, so every line's `welcome` announces `html`.
    /// Called once at startup, before any machine connects; lines made afterwards take it too.
    pub fn set_html(&self, html: bool) {
        self.html.store(html, Ordering::SeqCst);
        for slot in self.lock().values() {
            slot.line.set_html(html);
        }
    }

    /// Let the lines reach the hub's state (the knowledge store). Called once by the router.
    pub fn bind(&self, state: &Arc<AppState>) {
        *self.state.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::downgrade(state));
    }

    /// The hub's state, while the router is alive.
    pub fn app_state(&self) -> Option<Arc<AppState>> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(Weak::upgrade)
    }

    /// The client registry the lines answer from.
    pub fn registry(&self) -> &Arc<Mutex<Registry>> {
        &self.registry
    }

    /// Whether the client's token carries the `peer` scope (false for a client never seen).
    pub fn is_peer(&self, client_id: i64) -> bool {
        self.lock().get(&client_id).is_some_and(|s| s.peer)
    }

    /// Every connected line whose token has the `peer` scope, with its client id.
    pub fn peer_lines(&self) -> Vec<(i64, Arc<Line>)> {
        self.lock()
            .iter()
            .filter(|(_, s)| s.peer && s.line.is_up())
            .map(|(id, s)| (*id, s.line.clone()))
            .collect()
    }

    /// Send `frame` down every connected `peer` line.
    pub fn broadcast_peers(&self, frame: &Value) {
        for (_, line) in self.peer_lines() {
            line.send(frame);
        }
    }

    /// The receiver for the voice frames the lines send up, tagged with their person. A second
    /// call replaces the first receiver's feed.
    pub fn voice_receiver(&self) -> mpsc::UnboundedReceiver<PersonUpstream> {
        let (tx, rx) = mpsc::unbounded_channel();
        *self.voice.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
        rx
    }

    fn voice_sink(&self) -> Option<mpsc::UnboundedSender<PersonUpstream>> {
        self.voice.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The receiver for the speaker frames the lines send up, tagged with their person. A second
    /// call replaces the first receiver's feed. These frames never reach the voice or Telegram
    /// receivers, whatever is or is not listening here.
    pub fn speaker_receiver(&self) -> mpsc::UnboundedReceiver<PersonUpstream> {
        let (tx, rx) = mpsc::unbounded_channel();
        *self.speaker.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
        rx
    }

    fn speaker_sink(&self) -> Option<mpsc::UnboundedSender<PersonUpstream>> {
        self.speaker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Slot>> {
        self.slots.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The line of `client`, made on first use. Must run inside the tokio runtime (a task
    /// forwards the line's upstream frames).
    pub fn line_for(self: &Arc<Self>, client: &Client) -> Arc<Line> {
        let mut slots = self.lock();
        if let Some(slot) = slots.get_mut(&client.id) {
            // A renamed machine keeps its line.
            slot.machine.clone_from(&client.machine);
            slot.peer = client.has(Scope::Peer);
            return slot.line.clone();
        }
        let (line, mut rx) = Line::in_namespace(client.id as u64);
        let line = Arc::new(line);
        line.set_html(self.html.load(Ordering::SeqCst));
        let weak = Arc::downgrade(self);
        let client_id = client.id;
        line.on_change(move |up| {
            // A machine whose relay line is up has started: the wait for a launch is over.
            if let Some(lines) = weak.upgrade() {
                lines.launchers.relay_changed(client_id, up);
            }
            devices::on_line_change(&weak, client_id);
        });
        let (tx, person_id) = (self.upstream.clone(), client.person_id);
        let machine = client.machine.clone();
        let asker = Asker {
            person_id,
            person: client.person.clone(),
            allowed: client.has(Scope::Peer),
        };
        let (lines, own_line) = (self.clone(), line.clone());
        let dev_calls = Arc::new(tokio::sync::Semaphore::new(devices::MAX_DEV_CALLS));
        let ix_calls = Arc::new(tokio::sync::Semaphore::new(4));
        let file_uploads = self.file_uploads.clone();
        tokio::spawn(async move {
            while let Some((claimed, u)) = rx.recv().await {
                match u {
                    // Each question is answered on a task of its own: a slow machine must not
                    // hold up the Telegram frames behind it.
                    Upstream::Peer { id, op, args } => {
                        let (lines, line, asker) = (lines.clone(), own_line.clone(), asker.clone());
                        tokio::spawn(async move {
                            let answer =
                                peer::answer(&lines.registry, &lines, &asker, &op, &args).await;
                            line.send(&peer::result_frame(&id, answer));
                        });
                    }
                    // The household's devices and knowledge. These are handled in order, on this
                    // task, except a device call, which waits for another machine.
                    Upstream::Device {
                        uid,
                        name,
                        run,
                        people,
                    } => {
                        devices::on_device(&lines, client_id, &uid, &name, run, &people);
                        lines.settle_takes(client_id);
                    }
                    Upstream::PersonEnsure { id, name } => {
                        if !lines.is_peer(client_id) {
                            own_line.send(&devices::person_result_error(
                                &id,
                                "This machine's token cannot use the household.",
                            ));
                            continue;
                        }
                        let frame = match lines.registry.lock() {
                            Ok(mut r) => match r.ensure_person_created(&name) {
                                Ok((p, created)) => {
                                    if created {
                                        eprintln!("household: {} made person {}", machine, p.name);
                                    }
                                    devices::person_result_ok(&id, &p, created)
                                }
                                Err(e) => devices::person_result_error(&id, &e.to_string()),
                            },
                            Err(_) => {
                                devices::person_result_error(&id, "the registry is unavailable")
                            }
                        };
                        own_line.send(&frame);
                    }
                    Upstream::RoutePin {
                        id,
                        person_id,
                        channel,
                        clear,
                        machine,
                        show,
                    } => {
                        let want = match (show, clear, machine) {
                            (true, ..) => RouteWish::Show,
                            (_, true, _) => RouteWish::Automatic,
                            (_, _, Some(name)) => RouteWish::Machine(name),
                            _ => RouteWish::ThisPc,
                        };
                        let frame = lines.on_route_pin(client_id, &id, &person_id, &channel, want);
                        own_line.send(&frame);
                    }
                    // A profile asking about its own Telegram link. Answered on the line that
                    // asked, since the answer is a link for that person to tap on their phone.
                    up @ Upstream::TgAdmin { .. } => match lines.telegram() {
                        Some(bot) => {
                            let frame = bot.answer_admin(&lines, client_id, &up);
                            own_line.send(&frame);
                        }
                        None => {
                            // Still answered with the id it was asked with and the matching
                            // result type, or the profile waits out its own timeout instead of
                            // saying why.
                            own_line.send(&crate::telegram::no_bot_answer(&up));
                        }
                    },
                    // A profile asking the bot to speak in one of its groups. Answered on the line
                    // that asked, on a task of its own: it waits for the Bot API.
                    up @ Upstream::TgGroup { .. } => match lines.telegram() {
                        Some(bot) => {
                            let (lines, line) = (lines.clone(), own_line.clone());
                            tokio::spawn(async move {
                                let frame = bot.answer_group(&lines, client_id, &up).await;
                                line.send(&frame);
                            });
                        }
                        None => {
                            own_line.send(&crate::telegram::no_bot_answer(&up));
                        }
                    },
                    // A profile asking the bot to put one file on a phone. Answered on the line
                    // that asked, on a task of its own: it waits for the Bot API upload. Whose
                    // phone is checked before the bridge sees it: an unnamed ask goes to this
                    // machine's own person, and one naming someone else only lands if this
                    // machine may act for them.
                    up @ Upstream::TgFile { .. } => match lines.telegram() {
                        Some(bot) => {
                            // The upload's big bytes sit in this frame the moment it arrives, so
                            // the cap is taken before the task starts: over-cap asks are refused
                            // now instead of piling frames up behind the bridge's lock.
                            let Ok(permit) = file_uploads.clone().try_acquire_owned() else {
                                own_line.send(&crate::telegram::file_busy_answer(&up));
                                continue;
                            };
                            let target = match &claimed {
                                None => person_id,
                                Some(p) => match p.trim().parse::<i64>() {
                                    Ok(pid) if lines.may_act_as(client_id, pid) => pid,
                                    _ => {
                                        // The named person is machine-controlled text of any
                                        // length; the log line keeps a bounded copy.
                                        let shown: String = p.chars().take(60).collect();
                                        eprintln!(
                                            "relay: refused a file ask from {machine} naming person {shown:?}"
                                        );
                                        own_line.send(&crate::telegram::file_not_yours_answer(&up));
                                        continue;
                                    }
                                },
                            };
                            let line = own_line.clone();
                            tokio::spawn(async move {
                                let frame = bot.answer_file(target, &up).await;
                                line.send(&frame);
                                drop(permit);
                            });
                        }
                        None => {
                            own_line.send(&crate::telegram::no_bot_answer(&up));
                        }
                    },
                    // A profile asking the bot to send, edit, pin, unpin or delete a message
                    // in a private chat. Answered on the line that asked, on a task of its
                    // own: it waits for the Bot API. Whose phone is checked before the bridge
                    // sees it, exactly as for a file ask: an unnamed ask goes to this machine's
                    // own person, and one naming someone else only lands if this machine may
                    // act for them.
                    up @ Upstream::TgMessage { .. } => match lines.telegram() {
                        Some(bot) => {
                            let target = match &claimed {
                                None => person_id,
                                Some(p) => match p.trim().parse::<i64>() {
                                    Ok(pid) if lines.may_act_as(client_id, pid) => pid,
                                    _ => {
                                        // The named person is machine-controlled text of any
                                        // length; the log line keeps a bounded copy.
                                        let shown: String = p.chars().take(60).collect();
                                        eprintln!(
                                            "relay: refused a message ask from {machine} naming person {shown:?}"
                                        );
                                        own_line
                                            .send(&crate::telegram::message_not_yours_answer(&up));
                                        continue;
                                    }
                                },
                            };
                            let line = own_line.clone();
                            tokio::spawn(async move {
                                let frame = bot.answer_message(target, &up).await;
                                line.send(&frame);
                            });
                        }
                        None => {
                            own_line.send(&crate::telegram::no_bot_answer(&up));
                        }
                    },
                    Upstream::Dev {
                        id,
                        to,
                        op,
                        args,
                        size,
                        persons,
                    } => {
                        let Ok(permit) = dev_calls.clone().try_acquire_owned() else {
                            own_line.send(&devices::busy(&id));
                            continue;
                        };
                        let (lines, line) = (lines.clone(), own_line.clone());
                        tokio::spawn(async move {
                            let reply = devices::route(
                                &lines, client_id, id, &to, &op, args, size, &persons,
                            )
                            .await;
                            line.send(&reply);
                            drop(permit);
                        });
                    }
                    Upstream::DevPush {
                        to,
                        sub,
                        seq,
                        event,
                    } => devices::push(&lines, client_id, &to, sub, seq, event),
                    // The search index's frames. Each runs on a task of its own (the database
                    // work is on the blocking pool); a machine that floods them is told to wait.
                    Upstream::Ix {
                        kind,
                        id,
                        frame,
                        size,
                    } => {
                        let Ok(permit) = ix_calls.clone().try_acquire_owned() else {
                            own_line.send(&serde_json::json!({
                                "type": crate::index::reply_type(&kind), "id": id,
                                "ok": false, "error": "The index is busy; try again shortly.",
                            }));
                            continue;
                        };
                        let (lines, line) = (lines.clone(), own_line.clone());
                        tokio::spawn(async move {
                            let reply = crate::index::answer_frame(
                                &lines, client_id, &kind, &id, frame, size,
                            )
                            .await;
                            line.send(&reply);
                            drop(permit);
                        });
                    }
                    Upstream::KnPull { id, since, limit } => {
                        own_line.send(&knowledge::pull_frame(&lines, client_id, &id, since, limit));
                    }
                    Upstream::KnPut {
                        id,
                        layer,
                        path,
                        base_seq,
                        sha256,
                        deleted,
                        body,
                    } => {
                        let put = knowledge::PutFrame {
                            layer: &layer,
                            path: &path,
                            base_seq,
                            sha256: &sha256,
                            deleted,
                            body: body.as_deref(),
                        };
                        let (reply, changed) = knowledge::put_frame(&lines, client_id, &id, &put);
                        own_line.send(&reply);
                        if let Some(seq) = changed {
                            lines.broadcast_peers(&serde_json::json!({
                                "type": "kn_changed",
                                "seq": seq,
                            }));
                        }
                    }
                    // The machine that runs the speech server saying whether its own health check
                    // answers. It is stamped with when it arrived, not when it was sent: a beat
                    // held up in a late batch counts as current from now. Unbound (no speech line
                    // on this hub): ignored silently.
                    Upstream::SpeechBeat { up, detail } => {
                        if let Some(health) = lines.speech_health() {
                            let was_open = health.is_down();
                            let first = !health.has_beat_from(client_id);
                            if first {
                                eprintln!(
                                    "stt: first speech heartbeat from {machine}: {}",
                                    if up { "up" } else { "down" }
                                );
                            }
                            if health.note_beat(
                                client_id,
                                crate::telegram::now_ms(),
                                up,
                                detail.as_deref(),
                            ) {
                                eprintln!(
                                    "stt: {machine} says its speech server does not answer; outage opened"
                                );
                            } else if was_open && !health.is_down() {
                                eprintln!(
                                    "stt: {machine} says its speech server answers again; the outage it opened is over"
                                );
                            }
                        }
                    }
                    // A Telegram or voice frame that named a person is checked before it can be
                    // tagged with them; one naming someone this machine cannot act for is
                    // dropped and logged, so a wrong or dishonest person id never reaches the
                    // person's bridges. A frame that named no one, or one that is not a
                    // person-bearing kind, is tagged with the machine's own person, as always.
                    other if other.takes_person() => {
                        let tag = match &claimed {
                            Some(p) => match p.trim().parse::<i64>() {
                                Ok(pid) if lines.may_act_as(client_id, pid) => pid,
                                _ => {
                                    // The named person is sender-controlled text of any length;
                                    // the log line keeps a bounded copy.
                                    let shown: String = p.chars().take(60).collect();
                                    eprintln!(
                                        "relay: dropped a frame from {machine} naming person {shown:?}"
                                    );
                                    continue;
                                }
                            },
                            None => person_id,
                        };
                        if let Some(ch) = sticky_channel(&other) {
                            lines.note_sticky(tag, ch, client_id);
                        }
                        if other.is_voice() {
                            // The voice bridge's frames are dropped until it has asked for them.
                            if let Some(voice) = lines.voice_sink() {
                                let _ = voice.send((tag, client_id, other));
                            }
                        } else if other.is_speaker() {
                            // Likewise the speaker bridge's: with the speaker line off they are
                            // dropped, never handed to another lane's bridge.
                            if let Some(speaker) = lines.speaker_sink() {
                                let _ = speaker.send((tag, client_id, other));
                            }
                        } else {
                            let _ = tx.send((tag, client_id, other));
                        }
                    }
                    other => {
                        let _ = tx.send((person_id, client_id, other));
                    }
                }
            }
        });
        slots.insert(
            client.id,
            Slot {
                person_id,
                machine: client.machine.clone(),
                line: line.clone(),
                peer: client.has(Scope::Peer),
            },
        );
        line
    }

    /// The line of a client, if it ever connected.
    pub fn get(&self, client_id: i64) -> Option<Arc<Line>> {
        self.lock().get(&client_id).map(|s| s.line.clone())
    }

    /// The connected line that a frame for `person_id` on `channel` went down, found by the
    /// connection it went down. Generations are unique per client, so this finds the same line
    /// again even after the route has moved to another machine — which is what keeps a message
    /// with the machine it went to, and lets an answer go back where the question was asked.
    /// A line that is not a candidate for that person and channel is never found.
    pub fn up_on_candidate(
        &self,
        person_id: i64,
        channel: Channel,
        generation: u64,
    ) -> Option<Arc<Line>> {
        // A PC that stood in finishes what it was given, also once the person's own is back.
        self.candidate_views(person_id, channel)
            .into_iter()
            .chain(self.stand_in_views(person_id, channel))
            .map(|(_, _, _, line)| line)
            .find(|line| line.generation() == Some(generation))
    }

    /// The most recently active connected line of a person.
    pub fn best_up(&self, person_id: i64) -> Option<Arc<Line>> {
        self.lock()
            .values()
            .filter(|s| s.person_id == person_id && s.line.is_up())
            .max_by_key(|s| s.line.activity())
            .map(|s| s.line.clone())
    }

    /// The line a caller's call goes down: the person's machine called `machine`, or with no
    /// name the person's most recently active connected line. A named machine is returned even
    /// when its line is down, so the call answers "offline" itself. Never another person's line.
    pub fn pick(&self, person_id: i64, machine: Option<&str>) -> Option<Arc<Line>> {
        match machine {
            None => self.best_up(person_id),
            Some(name) => self
                .lock()
                .values()
                .find(|s| s.person_id == person_id && s.machine.eq_ignore_ascii_case(name))
                .map(|s| s.line.clone()),
        }
    }

    /// Whether the machine `client_id` may act for `person_id` on this hub: as its own person,
    /// by an allowance an admin gave, or by a people announcement it last made.
    pub fn may_act_as(&self, client_id: i64, person_id: i64) -> bool {
        self.registry
            .lock()
            .is_ok_and(|r| r.may_act_for(client_id, person_id))
    }

    /// Remember that `client_id` placed `person_id`'s last message on `channel`, so the next
    /// one goes to the same machine while it stays a candidate.
    fn note_sticky(&self, person_id: i64, channel: Channel, client_id: i64) {
        // A PC that only stood in is not where the conversation stays.
        if channel == Channel::Telegram
            && self
                .get(client_id)
                .is_some_and(|l| l.stands_in_for(person_id))
        {
            return;
        }
        self.sticky
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert((person_id, channel), client_id);
    }

    /// Make `client_id` the machine that receives `person_id`'s `channel`, until they clear it.
    pub fn pin(&self, person_id: i64, channel: Channel, client_id: i64) -> bool {
        match self.registry.lock() {
            Ok(mut r) => r.pin_route(person_id, channel.label(), client_id).is_ok(),
            Err(_) => false,
        }
    }

    /// Drop the person's pin for `channel`, returning to automatic routing.
    pub fn clear_pin(&self, person_id: i64, channel: Channel) -> bool {
        match self.registry.lock() {
            Ok(mut r) => r.clear_route(person_id, channel.label()).is_ok(),
            Err(_) => false,
        }
    }

    /// The PCs that act for `person_id`, as a `route_pin_result` lists them for `channel`: every
    /// machine that may hold a line, on or not, with the client id of each.
    fn route_view(&self, person_id: i64, channel: Channel) -> Vec<(i64, String, Value)> {
        let takers: Vec<i64> = self
            .candidate_views(person_id, channel)
            .into_iter()
            .map(|(id, ..)| id)
            .collect();
        let now = self.route_for(person_id, channel);
        let (machines, pinned) = {
            let Ok(reg) = self.registry.lock() else {
                return Vec::new();
            };
            let machines: Vec<(i64, String, String)> = reg
                .relay_machines()
                .unwrap_or_default()
                .into_iter()
                .filter(|c| c.person_id == person_id || reg.may_act_for(c.id, person_id))
                .map(|c| {
                    let shown = c.device_name.clone().unwrap_or_else(|| c.machine.clone());
                    (c.id, c.machine, shown)
                })
                .collect();
            let pinned = reg.pinned_client(person_id, channel.label()).ok().flatten();
            (machines, pinned)
        };
        machines
            .into_iter()
            .map(|(id, machine, shown)| {
                let line = self.get(id);
                let row = serde_json::json!({
                    "name": shown,
                    "on": line.as_ref().is_some_and(|l| l.is_up()),
                    "takes": takers.contains(&id),
                    "pinned": pinned == Some(id),
                    "now": match (&line, &now) {
                        (Some(l), Some(n)) => Arc::ptr_eq(l, n),
                        _ => false,
                    },
                });
                (id, machine, row)
            })
            .collect()
    }

    /// A `route_pin`: the sending PC asks to take a person's channel, that another of their PCs
    /// takes it, that automatic routing decides again, or only how it is routed now. Only a PC
    /// that acts for that person may ask, only one that does may be chosen, and the answer is a
    /// `route_pin_result` — silence would leave the PC guessing. A chosen PC that is on and says it
    /// does not take the channel is told to (`channel_take`).
    fn on_route_pin(
        &self,
        client_id: i64,
        id: &Value,
        person_id: &str,
        channel: &str,
        want: RouteWish,
    ) -> Value {
        let clear = want == RouteWish::Automatic;
        let framed = |outcome: Result<(), &str>| {
            let mut f = serde_json::json!({ "type": "route_pin_result", "ok": outcome.is_ok() });
            if !id.is_null() {
                f["id"] = id.clone();
            }
            match outcome {
                Ok(()) => f["cleared"] = serde_json::json!(clear),
                Err(why) => f["error"] = serde_json::json!(why),
            }
            f
        };
        let Some(channel) = Channel::parse(channel) else {
            eprintln!("relay: a route_pin named an unknown channel {channel:?}");
            return framed(Err("that channel is not known"));
        };
        let Ok(person) = person_id.trim().parse::<i64>() else {
            eprintln!("relay: a route_pin named a person id that is not a number: {person_id:?}");
            return framed(Err("that person is not a number"));
        };
        if !self.may_act_as(client_id, person) {
            eprintln!("relay: a route_pin was refused: this machine does not act for that person");
            return framed(Err("this PC does not act for that person"));
        }
        let chosen = match &want {
            RouteWish::Show | RouteWish::Automatic => None,
            RouteWish::ThisPc => Some(client_id),
            RouteWish::Machine(name) => {
                let name = name.trim();
                let found: Vec<i64> = self
                    .route_view(person, channel)
                    .into_iter()
                    .filter(|(_, machine, row)| {
                        machine.eq_ignore_ascii_case(name)
                            || row["name"]
                                .as_str()
                                .is_some_and(|n| n.eq_ignore_ascii_case(name))
                    })
                    .map(|(id, ..)| id)
                    .collect();
                match found[..] {
                    [one] => Some(one),
                    [] => return framed(Err("no PC of that name acts for that person")),
                    _ => return framed(Err("more than one PC has that name")),
                }
            }
        };
        let done = match chosen {
            Some(pc) => self.pin(person, channel, pc),
            None => !clear || self.clear_pin(person, channel),
        };
        if !done {
            return framed(Err("the hub could not record that"));
        }
        if clear {
            eprintln!("relay: a route_pin for person {person} was cleared");
        }
        if let Some(pc) = chosen {
            eprintln!("relay: a route_pin now sends person {person} to machine {pc}");
            let mut owed = self.owed_takes.lock().unwrap_or_else(|p| p.into_inner());
            owed.remove(&(person, channel));
            if pc != client_id {
                owed.insert((person, channel), pc);
            }
            drop(owed);
            if self.get(pc).is_some_and(|l| l.is_up()) {
                self.settle_takes(pc);
            }
        }
        let mut answer = framed(Ok(()));
        answer["machines"] = self
            .route_view(person, channel)
            .into_iter()
            .map(|(_, _, row)| row)
            .collect();
        answer
    }

    /// Tell a machine that is up to take the channels it was chosen for and does not take yet.
    /// Once only: switching one off there later stands.
    fn settle_takes(&self, client_id: i64) {
        let Some(line) = self.get(client_id).filter(|l| l.is_up()) else {
            return;
        };
        let due: Vec<(i64, Channel)> = {
            let mut owed = self.owed_takes.lock().unwrap_or_else(|p| p.into_inner());
            let due = owed
                .iter()
                .filter(|(_, pc)| **pc == client_id)
                .map(|(k, _)| *k)
                .collect();
            owed.retain(|_, pc| *pc != client_id);
            due
        };
        for (person, channel) in due {
            let chosen = self
                .registry
                .lock()
                .ok()
                .and_then(|r| r.pinned_client(person, channel.label()).ok().flatten());
            let takes = self
                .candidate_views(person, channel)
                .iter()
                .any(|(id, ..)| *id == client_id);
            if chosen == Some(client_id) && !takes {
                line.send(&serde_json::json!({
                    "type": "channel_take", "personId": person.to_string(),
                    "channel": channel.label(),
                }));
            }
        }
    }

    /// The line a person's `channel` messages go down, or `None` when nothing qualifies.
    ///
    /// Candidates are lines that are up, whose client acts for the person (its own person, an
    /// admin allowance or a people announcement), and — for `telegram`, `voice` and `speaker` — whose
    /// last `device` frame says it takes that channel for that person (a line that made no claim
    /// takes telegram and voice only for its own person, and speaker not at all). The pick, in order: the PC the person pinned, if it
    /// is a candidate; the PC that placed the person's last message there, if it is one; the
    /// person's own PCs, most recently active first; then any candidate, most recently active
    /// first.
    ///
    /// With no candidate at all, a person's Telegram goes to a household PC that offered to stand
    /// in for them, once theirs has been away a while ([`Lines::stand_in_due`]). It stops being one
    /// the moment their own PC is up, so their next message goes there.
    pub fn route_for(&self, person_id: i64, channel: Channel) -> Option<Arc<Line>> {
        let Ok(reg) = self.registry.lock() else {
            return None;
        };
        let pinned = reg.pinned_client(person_id, channel.label()).ok().flatten();
        drop(reg);
        let candidates = self.candidates_for(person_id, channel);
        let wanted = |id: i64| {
            candidates
                .iter()
                .find(|(client_id, _, _)| *client_id == id)
                .map(|(_, _, line)| line.clone())
        };
        if let Some(line) = pinned.and_then(wanted) {
            return Some(line);
        }
        let sticky = self
            .sticky
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(person_id, channel))
            .copied();
        if let Some(line) = sticky.and_then(wanted) {
            return Some(line);
        }
        if let Some((_, _, line)) = candidates
            .iter()
            .filter(|(_, home, _)| *home == person_id)
            .max_by_key(|(_, _, line)| line.activity())
        {
            return Some(line.clone());
        }
        candidates
            .iter()
            .max_by_key(|(_, _, line)| line.activity())
            .map(|(_, _, line)| line.clone())
    }

    /// Every line that is a candidate for `person_id` on `channel`: client id, the machine's
    /// own person (its home person), and the line. See [`Lines::route_for`] for the rules.
    pub fn candidates_for(&self, person_id: i64, channel: Channel) -> Vec<(i64, i64, Arc<Line>)> {
        self.takers(person_id, channel)
            .into_iter()
            .map(|(id, home, _, line)| (id, home, line))
            .collect()
    }

    /// The machine names of every candidate line for `person_id` on `channel`.
    pub fn candidate_names(&self, person_id: i64, channel: Channel) -> Vec<String> {
        self.takers(person_id, channel)
            .into_iter()
            .map(|(_, _, machine, _)| machine)
            .collect()
    }

    /// Every candidate line for `person_id` on `channel` as `(client id, machine name, line)`,
    /// for a person choosing one of them (the bot's `/pc`).
    pub fn candidate_lines(
        &self,
        person_id: i64,
        channel: Channel,
    ) -> Vec<(i64, String, Arc<Line>)> {
        self.takers(person_id, channel)
            .into_iter()
            .map(|(client_id, _, machine, line)| (client_id, machine, line))
            .collect()
    }

    /// The lines that take the person's `channel` now: the candidates, else the PCs standing in.
    fn takers(&self, person_id: i64, channel: Channel) -> Vec<(i64, i64, String, Arc<Line>)> {
        let own = self.candidate_views(person_id, channel);
        if !own.is_empty() {
            return own;
        }
        let spare = self.stand_in_views(person_id, channel);
        if spare.is_empty() || !self.stand_in_due(person_id, crate::telegram::now_ms()) {
            return Vec::new();
        }
        spare
    }

    /// Lines that are up and offered to take the person's Telegram while none of their own can.
    fn stand_in_views(
        &self,
        person_id: i64,
        channel: Channel,
    ) -> Vec<(i64, i64, String, Arc<Line>)> {
        if channel != Channel::Telegram {
            return Vec::new();
        }
        let offered: Vec<(i64, i64, String, Arc<Line>)> = self
            .lock()
            .iter()
            .filter(|(_, s)| s.line.is_up() && s.line.stands_in_for(person_id))
            .map(|(id, s)| (*id, s.person_id, s.machine.clone(), s.line.clone()))
            .collect();
        let Ok(reg) = self.registry.lock() else {
            return Vec::new();
        };
        offered
            .into_iter()
            .filter(|(id, _, _, _)| reg.may_act_for(*id, person_id))
            .collect()
    }

    /// Whether another PC should take the person's Telegram now: none of theirs is connected (one
    /// that is, with Telegram switched off there, is still on), they have been away for a while,
    /// and none of them is on and only needs Helm started (the hub asks for that first; a
    /// start that did not bring Helm up counts as away).
    fn stand_in_due(&self, person_id: i64, now: i64) -> bool {
        let away = {
            let slots = self.lock();
            let mut own = slots.values().filter(|s| s.person_id == person_id);
            if own.clone().any(|s| s.line.is_up()) {
                return false;
            }
            own.by_ref()
                .map(|s| s.line.down_since())
                .max()
                .unwrap_or(0)
                .max(self.started_at)
        };
        if now - away < self.stand_in_after.load(Ordering::SeqCst) {
            return false;
        }
        let own: Vec<(i64, String)> = {
            let Ok(reg) = self.registry.lock() else {
                return false;
            };
            reg.relay_machines()
                .unwrap_or_default()
                .into_iter()
                .filter(|c| c.person_id == person_id)
                .map(|c| (c.id, c.machine))
                .collect()
        };
        !own.iter().any(|(id, name)| {
            let m = self.launchers.machine(*id, name, false);
            match m.awaiting {
                Some(asked) => now - asked < launcher::LAUNCH_WINDOW_MS,
                None => m.launcher.is_some_and(|l| !l.helm_running),
            }
        })
    }

    fn candidate_views(
        &self,
        person_id: i64,
        channel: Channel,
    ) -> Vec<(i64, i64, String, Arc<Line>)> {
        let slots: Vec<(i64, i64, String, Arc<Line>)> = self
            .lock()
            .iter()
            .map(|(client_id, s)| (*client_id, s.person_id, s.machine.clone(), s.line.clone()))
            .collect();
        let Ok(reg) = self.registry.lock() else {
            return Vec::new();
        };
        slots
            .into_iter()
            .filter(|(client_id, home, _, line)| {
                // A line always acts for its own person (the slot knows it from the authenticated
                // attach); for anyone else it needs an allowance: an admin one in the registry,
                // or one the machine itself announced.
                line.is_up()
                    && (*home == person_id || reg.may_act_for(*client_id, person_id))
                    && match channel {
                        Channel::App => true,
                        gated => match line.claim_for(person_id) {
                            Some((telegram, voice, speaker)) => match gated {
                                Channel::Telegram => telegram,
                                Channel::Voice => voice,
                                Channel::Speaker => speaker,
                                Channel::App => true,
                            },
                            // A line that made no claim takes its own person's Telegram and
                            // voice, but never a speaker's turns: a Helm that cannot say it
                            // understands them (an older one) is not sent them.
                            None => *home == person_id && gated != Channel::Speaker,
                        },
                    }
            })
            .collect()
    }

    /// The candidate line for `person_id` on `channel` whose machine is named `machine`
    /// (case-insensitive), with its client id and name. Two people's machines can carry the same
    /// name, so the one whose own person is `person_id` wins; a machine that is down, or is not a
    /// candidate for this person and channel, is never chosen.
    pub fn find_by_name(
        &self,
        person_id: i64,
        channel: Channel,
        machine: &str,
    ) -> Option<(i64, String, Arc<Line>)> {
        let found: Vec<(i64, i64, String, Arc<Line>)> = self
            .candidate_views(person_id, channel)
            .into_iter()
            .filter(|(_, _, name, _)| name.eq_ignore_ascii_case(machine))
            .collect();
        found
            .iter()
            .find(|(_, home, _, _)| *home == person_id)
            .or_else(|| found.first())
            .cloned()
            .map(|(client_id, _, name, line)| (client_id, name, line))
    }

    /// The candidate line for `person_id` on `channel` whose machine is named `machine`; `None`
    /// when that machine is down or is not a candidate — never another machine's line. See
    /// [`Self::find_by_name`] for how two machines of the same name are told apart.
    pub fn named_candidate(
        &self,
        person_id: i64,
        machine: &str,
        channel: Channel,
    ) -> Option<Arc<Line>> {
        self.find_by_name(person_id, channel, machine)
            .map(|(_, _, line)| line)
    }
}

impl Lines {
    /// The machines a person's `channel` messages could be given to while Helm is offline, best
    /// first: the one they pinned, the one that took their last message, their own machines (the
    /// one seen most recently first), then machines that act for them. Only machines that may
    /// hold a relay line count, and not those whose line is up now: Helm is running there, so
    /// there is nothing to start or wake.
    pub fn pc_machines(&self, person_id: i64, channel: Channel) -> Vec<Machine> {
        let up: Vec<i64> = self
            .lock()
            .iter()
            .filter(|(_, s)| s.line.is_up())
            .map(|(id, _)| *id)
            .collect();
        let Ok(reg) = self.registry.lock() else {
            return Vec::new();
        };
        let pinned = reg.pinned_client(person_id, channel.label()).ok().flatten();
        let mut rows: Vec<(u8, String, i64, String, Option<crate::wake::WakeInfo>)> = reg
            .relay_machines()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| !up.contains(&c.id))
            .filter(|c| c.person_id == person_id || reg.may_act_for(c.id, person_id))
            .map(|c| {
                let rank = if c.person_id == person_id { 2 } else { 3 };
                let wake = reg.wake_of(c.id);
                (
                    rank,
                    c.last_seen_at.unwrap_or_default(),
                    c.id,
                    c.machine,
                    wake,
                )
            })
            .collect();
        drop(reg);
        let sticky = self
            .sticky
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(person_id, channel))
            .copied();
        for row in rows.iter_mut() {
            if Some(row.2) == pinned {
                row.0 = 0;
            } else if Some(row.2) == sticky {
                row.0 = 1;
            }
        }
        // Best rank first; within a rank the machine seen most recently, then the oldest client.
        rows.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        rows.into_iter()
            .map(|(_, _, id, name, wake)| {
                // Only a PC the hub has what it needs to wake counts as one it can wake.
                let ready = wake.is_some_and(|i| self.launchers.can_wake(&i));
                self.launchers.machine(id, &name, ready)
            })
            .collect()
    }

    /// What a message for `person` on `channel` gets while their Helm is offline.
    pub fn pc_plan(&self, person_id: i64, channel: Channel, now: i64) -> Plan {
        launcher::offline_plan(&self.pc_machines(person_id, channel), now)
    }

    /// The `pc` field for the phone while Helm is offline. With `queued` (a turn waits for Helm),
    /// a launcher that is up is asked to start Helm first, so the answer already says so.
    pub fn voice_pc(&self, person_id: i64, now: i64, queued: bool) -> serde_json::Value {
        let mut plan = self.pc_plan(person_id, Channel::Voice, now);
        if let (true, Plan::Launch { client_id, .. }) = (queued, &plan) {
            let sent = self
                .launchers
                .try_launch(*client_id, Reason::Voice, None, now, false);
            if sent == launcher::LaunchOutcome::Sent {
                plan = self.pc_plan(person_id, Channel::Voice, now);
            }
        }
        plan.pc_json()
    }
}

/// The channel an acknowledgement anchors a conversation to.
fn sticky_channel(up: &Upstream) -> Option<Channel> {
    match up {
        Upstream::TelegramAck(_) => Some(Channel::Telegram),
        Upstream::VoiceAck(_) => Some(Channel::Voice),
        Upstream::SpeakerAck(_) => Some(Channel::Speaker),
        _ => None,
    }
}

/// All of one person's machines as a single Telegram destination.
pub struct PersonRoute {
    lines: Arc<Lines>,
    person_id: i64,
}

impl PersonRoute {
    pub fn new(lines: Arc<Lines>, person_id: i64) -> Self {
        PersonRoute { lines, person_id }
    }

    /// This person's Telegram line, as [`Lines::route_for`] picks it.
    fn route(&self) -> Option<Arc<Line>> {
        self.lines.route_for(self.person_id, Channel::Telegram)
    }
}

impl Route for PersonRoute {
    fn is_up(&self) -> bool {
        self.route().is_some()
    }

    fn generation(&self) -> Option<u64> {
        self.route()?.generation()
    }

    fn send(&self, frame: &Value) -> bool {
        self.route().is_some_and(|l| l.send(frame))
    }

    // A message stays with the machine it went to while that machine's line is up, even when the
    // route for the person now points elsewhere — which is how a pinned or sticky non-home PC, or
    // one picked only because it is up, still gets its answers.
    fn holds(&self, generation: u64) -> bool {
        self.lines
            .up_on_candidate(self.person_id, Channel::Telegram, generation)
            .is_some()
    }

    fn send_on(&self, generation: u64, frame: &Value) -> bool {
        self.lines
            .up_on_candidate(self.person_id, Channel::Telegram, generation)
            .is_some_and(|l| l.send(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Scopes;
    use serde_json::json;

    fn client(id: i64, person_id: i64, machine: &str) -> Client {
        Client {
            id,
            name: machine.into(),
            person_id,
            person: format!("p{person_id}"),
            machine: machine.into(),
            scopes: Scopes::default(),
        }
    }

    /// A registry holding client rows that match the `client` ids below, so the hub's
    /// may-act-for checks see the same machines the lines do.
    fn registry() -> Arc<Mutex<Registry>> {
        let mut r = Registry::open_in_memory().unwrap();
        for (person, machine) in [("p10", "desk"), ("p10", "laptop"), ("p20", "pc")] {
            r.add_client(person, machine, &Scopes::default()).unwrap();
        }
        Arc::new(Mutex::new(r))
    }

    /// A Bot API that answers every call as fine: a test that only needs a bot bound, never a
    /// call made, uses this.
    struct SilentApi;

    impl crate::telegram::TelegramApi for SilentApi {
        fn call<'a>(&'a self, _method: &'a str, _body: Value) -> crate::telegram::ApiFuture<'a> {
            Box::pin(async { Ok(json!({ "message_id": 1 })) })
        }
    }

    /// A bot with one bridge, bound to `lines`, so a Telegram ask reaches the person check.
    fn bound_bot(lines: &Lines) -> Arc<crate::telegram::Telegram> {
        let bridge = Arc::new(crate::telegram::Bridge::new(
            Arc::new(SilentApi),
            Arc::new(Line::new().0),
            &crate::telegram::TelegramConfig {
                allowed: vec![1],
                ..Default::default()
            },
        ));
        let bot = Arc::new(crate::telegram::Telegram::single(bridge));
        lines.bind_telegram(&bot);
        bot
    }

    #[tokio::test]
    async fn lines_coexist_replace_per_client_and_route_by_person_and_activity() {
        let registry = registry();
        let (p10, p20) = {
            let r = registry.lock().unwrap();
            (
                r.find_person("p10").unwrap().id,
                r.find_person("p20").unwrap().id,
            )
        };
        let (lines, mut up) = Lines::new(registry);
        let lines = Arc::new(lines);
        let (a, b, c) = (
            client(1, p10, "desk"),
            client(2, p10, "laptop"),
            client(3, p20, "pc"),
        );
        let (la, lb, lc) = (lines.line_for(&a), lines.line_for(&b), lines.line_for(&c));
        assert!(Arc::ptr_eq(&la, &lines.line_for(&a)), "one line per client");

        let (tx_a, mut rx_a) = mpsc::unbounded_channel();
        let (tx_b, mut rx_b) = mpsc::unbounded_channel();
        let (tx_c, _rx_c) = mpsc::unbounded_channel();
        let (ga, gb, gc) = (la.attach(tx_a), lb.attach(tx_b), lc.attach(tx_c));
        assert!(ga != gb && gb != gc, "generations differ between clients");

        // Another person's machine carries the same name as this person's own. A named choice
        // takes the person's own, and never lands on the other person's of that name.
        let d = client(4, p20, "DESK");
        let ld = lines.line_for(&d);
        let (tx_d, _rx_d) = mpsc::unbounded_channel();
        ld.attach(tx_d);
        assert!(Arc::ptr_eq(
            &lines.named_candidate(p10, "desk", Channel::App).unwrap(),
            &la
        ));
        assert!(Arc::ptr_eq(
            &lines.named_candidate(p20, "desk", Channel::App).unwrap(),
            &ld
        ));
        assert!(lines
            .named_candidate(p10, "laptop", Channel::Voice)
            .is_some());
        assert!(lines.named_candidate(p10, "desk", Channel::App).is_some());

        // A second machine does not knock the first off; the person's latest wins Telegram.
        assert!(la.is_up() && lb.is_up());
        let route = PersonRoute::new(lines.clone(), p10);
        assert_eq!(route.generation(), Some(gb));
        assert!(route.send(&json!({"type": "telegram_stop"})));
        assert!(rx_a.try_recv().unwrap().contains("welcome"));
        assert!(rx_a.try_recv().is_err(), "the other machine got nothing");
        assert!(rx_b.try_recv().unwrap().contains("welcome"));
        assert!(rx_b.try_recv().unwrap().contains("telegram_stop"));
        // A frame may also go to one machine's connection, while that one is up; never to
        // another person's.
        assert!(route.holds(ga) && route.holds(gb) && !route.holds(gc));
        assert!(route.send_on(ga, &json!({"type": "telegram_stop"})));
        assert!(rx_a.try_recv().unwrap().contains("telegram_stop"));
        assert!(rx_b.try_recv().is_err());
        assert!(!route.send_on(gc, &json!({"type": "telegram_stop"})));

        // Activity on the first moves the route to it; frames are tagged with the person.
        assert!(la.receive(ga, r#"{"type":"telegram_final","text":"hi"}"#));
        assert_eq!(route.generation(), Some(ga));
        assert_eq!(
            up.recv().await.unwrap(),
            (p10, 1, Upstream::TelegramFinal("hi".into()))
        );

        // A named machine is returned even when down; another person's is never reachable.
        lb.detach(gb);
        assert!(lines.pick(p10, Some("LAPTOP")).is_some());
        assert!(lines.pick(p10, Some("pc")).is_none());
        assert_eq!(lines.candidate_names(p10, Channel::App).len(), 1);
        assert!(lines.pick(30, None).is_none());
        assert!(!PersonRoute::new(lines.clone(), 30).is_up());

        // Voice frames skip the Telegram receiver and arrive tagged with their person.
        let ack = r#"{"type":"voice_ack","id":"turn-0001"}"#;
        let mut voice = lines.voice_receiver();
        assert!(la.receive(ga, ack));
        assert_eq!(
            voice.recv().await.unwrap(),
            (p10, 1, Upstream::VoiceAck("turn-0001".into()))
        );
        assert!(up.try_recv().is_err(), "Telegram never saw a voice frame");
    }

    /// The hub half of the whole feature, on the wire: announced people (with replace
    /// semantics that spare admin rows), device calls acting for a verified person, upstream
    /// frames tagged only when allowed, `route_for` picking pinned > sticky > home > any, and
    /// `person_ensure` making a person once.
    #[tokio::test]
    async fn a_pc_acts_for_its_profiles_and_each_persons_channels_route_to_one_pc() {
        let registry = Arc::new(Mutex::new(Registry::open_in_memory().unwrap()));
        let (bea, kim, ivy) = {
            let mut r = registry.lock().unwrap();
            (
                r.ensure_person("Bea").unwrap().id,
                r.ensure_person("Kim").unwrap().id,
                r.ensure_person("Ivy").unwrap().id,
            )
        };
        let scopes = Scopes::parse_list("relay,peer").unwrap();
        let (desk, laptop) = {
            let mut r = registry.lock().unwrap();
            let d = r.add_client("Bea", "desk", &scopes).unwrap().client.id;
            let l = r.add_client("Kim", "laptop", &scopes).unwrap().client.id;
            (d, l)
        };
        let cl = |id: i64, person_id: i64, person: &str, machine: &str| Client {
            id,
            name: machine.into(),
            person_id,
            person: person.into(),
            machine: machine.into(),
            scopes: scopes.clone(),
        };
        let (lines, mut up) = Lines::new(registry.clone());
        let lines = Arc::new(lines);
        // A bot is bound so the message ask at the end reaches the person check, not the
        // no-bot answer; its bridge speaks for person 0, which is fine: the ask below is
        // refused before any bridge is looked for.
        let _bot = bound_bot(&lines);
        let dline = lines.line_for(&cl(desk, bea, "Bea", "desk"));
        let lline = lines.line_for(&cl(laptop, kim, "Kim", "laptop"));
        let (tx_d, mut rx_d) = mpsc::unbounded_channel();
        let (tx_l, mut rx_l) = mpsc::unbounded_channel();
        let gd = dline.attach(tx_d);
        let gl = lline.attach(tx_l);

        async fn wait_frames(rx: &mut mpsc::UnboundedReceiver<String>, what: &str) -> Vec<Value> {
            loop {
                let mut got = Vec::new();
                while let Ok(f) = rx.try_recv() {
                    let v: Value = serde_json::from_str(&f).unwrap();
                    if v["type"] == what {
                        got.push(v);
                    }
                }
                if !got.is_empty() {
                    return got;
                }
                tokio::task::yield_now().await;
            }
        }
        async fn wait_until(cond: impl Fn() -> bool) {
            while !cond() {
                tokio::task::yield_now().await;
            }
        }

        // Laptop announces it acts for Bea (Telegram yes, voice no); Desk announces nobody.
        assert!(lline.receive(
            gl,
            &json!({"type": "device", "uid": "uid-laptop", "name": "Laptop", "run": true,
                    "people": [{"personId": bea.to_string(), "telegram": true, "voice": false}]})
            .to_string()
        ));
        assert!(dline.receive(
            gd,
            r#"{"type":"device","uid":"uid-desk","name":"Desk","run":true}"#
        ));
        wait_until(|| lline.claim_for(bea) == Some((true, false, false))).await;
        wait_until(|| registry.lock().is_ok_and(|r| r.may_act_for(laptop, bea))).await;
        assert_eq!(dline.claim_for(bea), None, "Desk announced no people");
        // A PC that takes only the Telegram channel is not a candidate for voice at all.
        assert!(lines
            .candidate_names(bea, Channel::Telegram)
            .iter()
            .any(|name| name == "laptop"));
        assert!(!lines
            .candidate_names(bea, Channel::Voice)
            .iter()
            .any(|name| name == "laptop"));
        // The broadcast list shows each device's people, home person first.
        let laptop_row = 'find: loop {
            for list in wait_frames(&mut rx_l, "devices").await {
                let row = list["list"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e["uid"] == "uid-laptop")
                    .cloned();
                if let Some(row) = row {
                    if row["people"].as_array().unwrap().len() == 2 {
                        break 'find row;
                    }
                }
            }
        };
        assert_eq!(
            laptop_row["people"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["person"].as_str().unwrap_or("?"))
                .collect::<Vec<_>>(),
            ["Kim", "Bea"],
            "the home person first, then the announced one"
        );

        // An admin allowance survives the next announcement; device rows are replaced whole.
        registry
            .lock()
            .unwrap()
            .set_acts_for(laptop, "Ivy", true)
            .unwrap();
        assert!(lline.receive(
            gl,
            &json!({"type": "device", "uid": "uid-laptop", "name": "Laptop", "run": true,
                    "people": [{"personId": bea.to_string(), "telegram": true, "voice": true}]})
            .to_string()
        ));
        wait_until(|| lline.claim_for(bea) == Some((true, true, false))).await;
        {
            let r = registry.lock().unwrap();
            assert!(r.may_act_for(laptop, bea) && r.may_act_for(laptop, ivy));
            let mut listed = r.acts_for(laptop).unwrap();
            listed.sort();
            assert_eq!(
                listed,
                vec![
                    ("Bea".into(), "device".into()),
                    ("Ivy".into(), "admin".into())
                ]
            );
        }

        // A device call acting for Bea arrives on Desk stamped with the verified people; the
        // call runs until Desk answers, so it is driven from a task while the test answers.
        let lines_c = lines.clone();
        let call_task = tokio::spawn(async move {
            devices::route(
                &lines_c,
                laptop,
                json!("c1"),
                "uid-desk",
                "hello",
                json!({}),
                2,
                &[bea.to_string()],
            )
            .await
        });
        let call = wait_frames(&mut rx_d, "dev_call").await.remove(0);
        assert_eq!(
            (
                call["from"]["personId"].as_str(),
                call["from"]["person"].as_str(),
                call["from"]["machinePersonId"].as_str(),
                call["from"]["people"].as_array().unwrap().len(),
            ),
            (
                Some(bea.to_string().as_str()),
                Some("Bea"),
                Some(kim.to_string().as_str()),
                1
            )
        );
        assert!(dline.receive(
            gd,
            &json!({"type": "dev_result", "id": call["id"], "ok": true, "result": {"seen": true}})
                .to_string()
        ));
        let out = call_task.await.unwrap();
        assert_eq!(out["ok"], json!(true), "reply was {out}");
        // A person the sender does not act for refuses the whole call, nothing forwarded.
        let out = devices::route(
            &lines,
            laptop,
            json!("c2"),
            "uid-desk",
            "hello",
            json!({}),
            2,
            &["404".into()],
        )
        .await;
        assert_eq!(
            (out["ok"].as_bool(), out["error"]["code"].as_str()),
            (Some(false), Some("not_allowed"))
        );
        assert!(
            rx_d.try_recv().is_err(),
            "nothing was forwarded for the refused call"
        );
        // With no `as` the sender acts as its own person, as before.
        let lines_c = lines.clone();
        let call_task = tokio::spawn(async move {
            devices::route(
                &lines_c,
                laptop,
                json!("c3"),
                "uid-desk",
                "hello",
                json!({}),
                2,
                &[],
            )
            .await
        });
        let call = wait_frames(&mut rx_d, "dev_call").await.remove(0);
        assert_eq!(
            call["from"]["personId"].as_str(),
            Some(kim.to_string().as_str())
        );
        assert!(dline.receive(
            gd,
            &json!({"type": "dev_result", "id": call["id"], "ok": true}).to_string()
        ));
        let out = call_task.await.unwrap();
        assert_eq!(out["ok"], json!(true), "reply was {out}");

        // Upstream Telegram frames are tagged with a named person only when allowed.
        assert!(lline.receive(
            gl,
            &json!({"type": "telegram_final", "text": "as Bea", "personId": bea.to_string()})
                .to_string()
        ));
        assert_eq!(
            up.recv().await.unwrap(),
            (bea, laptop, Upstream::TelegramFinal("as Bea".into()))
        );
        assert!(lline.receive(
            gl,
            r#"{"type":"telegram_final","text":"as nobody","personId":"404"}"#
        ));
        assert!(
            up.try_recv().is_err(),
            "a frame naming a stranger was dropped"
        );
        assert!(lline.receive(gl, r#"{"type":"telegram_final","text":"plain"}"#));
        assert_eq!(
            up.recv().await.unwrap(),
            (kim, laptop, Upstream::TelegramFinal("plain".into()))
        );

        // Routing: home first when nothing else applies � Desk is Bea's own PC even though
        // Laptop attached later and acts for her too.
        let (tx_d2, _rx_d2) = mpsc::unbounded_channel();
        dline.attach(tx_d2);
        let pick = |person: i64, channel: Channel, want: &str| {
            let line = lines.route_for(person, channel);
            let got = match (&line, want) {
                (Some(l), "desk") => Arc::ptr_eq(l, &dline),
                (Some(l), "laptop") => Arc::ptr_eq(l, &lline),
                (None, "none") => true,
                _ => false,
            };
            assert!(got, "route_for({person}, {})", channel.label());
        };
        pick(bea, Channel::Telegram, "desk");
        pick(bea, Channel::Voice, "desk");
        pick(kim, Channel::Telegram, "laptop");
        pick(kim, Channel::App, "laptop");
        pick(404, Channel::Telegram, "none");

        // Sticky beats home: an acknowledgement on Laptop keeps the conversation there.
        assert!(lline.receive(
            gl,
            &json!({"type": "telegram_ack", "id": "m1", "personId": bea.to_string()}).to_string()
        ));
        assert_eq!(
            up.recv().await.unwrap(),
            (bea, laptop, Upstream::TelegramAck("m1".into()))
        );
        pick(bea, Channel::Telegram, "laptop");
        // A pin beats sticky; clearing it falls back to sticky.
        assert!(lines.pin(bea, Channel::Telegram, desk));
        pick(bea, Channel::Telegram, "desk");
        assert!(lines.clear_pin(bea, Channel::Telegram));
        pick(bea, Channel::Telegram, "laptop");
        // A dropped line falls through, and its channel claims died with it.
        lline.detach(gl);
        pick(bea, Channel::Telegram, "desk");
        pick(kim, Channel::Telegram, "none");

        // A profile with no person makes one, once; the same name in any case finds it again.
        let (tx_l2, mut rx_l2) = mpsc::unbounded_channel();
        let gl = lline.attach(tx_l2);
        assert!(lline.receive(
            gl,
            &json!({"type": "person_ensure", "id": "e1", "name": "wren"}).to_string()
        ));
        let made = wait_frames(&mut rx_l2, "person_result").await.remove(0);
        assert_eq!(
            (
                made["ok"].as_bool(),
                made["created"].as_bool(),
                made["person"].as_str()
            ),
            (Some(true), Some(true), Some("wren"))
        );
        assert!(lline.receive(
            gl,
            &json!({"type": "person_ensure", "id": "e2", "name": "WREN"}).to_string()
        ));
        let again = wait_frames(&mut rx_l2, "person_result").await.remove(0);
        assert_eq!(
            (
                again["ok"].as_bool(),
                again["created"].as_bool(),
                again["personId"].as_str()
            ),
            (Some(true), Some(false), made["personId"].as_str())
        );

        // A `route_pin` from a PC that acts for the person pins that PC; the re-announced
        // claims bring it back as a candidate and the pin decides.
        assert!(lline.receive(
            gl,
            &json!({"type": "route_pin", "id": "rp1", "personId": bea.to_string(),
                    "channel": "telegram"})
            .to_string()
        ));
        assert!(lline.receive(
            gl,
            &json!({"type": "device", "uid": "uid-laptop", "name": "Laptop", "run": true,
                    "people": [{"personId": bea.to_string(), "telegram": true, "voice": true}]})
            .to_string()
        ));
        wait_until(|| lline.claim_for(bea) == Some((true, true, false))).await;
        wait_until(|| {
            registry.lock().is_ok_and(|r| {
                r.pinned_client(bea, "telegram")
                    .is_ok_and(|p| p == Some(laptop))
            })
        })
        .await;
        let pinned = wait_frames(&mut rx_l2, "route_pin_result").await.remove(0);
        assert_eq!(
            (
                pinned["id"].as_str(),
                pinned["ok"].as_bool(),
                pinned["cleared"].as_bool()
            ),
            (Some("rp1"), Some(true), Some(false)),
            "the pin was answered with {pinned}"
        );
        pick(bea, Channel::Telegram, "laptop");
        // A route to another person's PC delivers there: the frames really go down that line, and
        // a message stays with the line it went down even after the route moves again.
        let route = PersonRoute::new(lines.clone(), bea);
        assert!(route.send(&json!({"type": "telegram", "id": "m9", "text": "hi"})));
        assert_eq!(wait_frames(&mut rx_l2, "telegram").await[0]["id"], "m9");
        assert!(route.holds(gl));
        assert!(route.send_on(gl, &json!({"type": "telegram_answer", "id": "a1"})));
        assert_eq!(
            wait_frames(&mut rx_l2, "telegram_answer").await[0]["id"],
            "a1",
            "the answer went back to the laptop that carries Bea's Telegram"
        );
        lines.pin(bea, Channel::Telegram, desk);
        pick(bea, Channel::Telegram, "desk");
        assert!(
            route.holds(gl),
            "a line that still carries her Telegram holds"
        );
        assert!(route.send_on(gl, &json!({"type": "telegram", "id": "m10"})));
        assert_eq!(wait_frames(&mut rx_l2, "telegram").await[0]["id"], "m10");
        // The same frame with `clear` unpins again: it is answered on the line that asked, and
        // automatic routing decides once more.
        assert!(lline.receive(
            gl,
            &json!({"type": "route_pin", "id": "rp2", "personId": bea.to_string(),
                    "channel": "telegram", "clear": true})
            .to_string()
        ));
        let cleared = wait_frames(&mut rx_l2, "route_pin_result").await.remove(0);
        assert_eq!(
            (
                cleared["id"].as_str(),
                cleared["ok"].as_bool(),
                cleared["cleared"].as_bool()
            ),
            (Some("rp2"), Some(true), Some(true)),
            "the unpin was answered with {cleared}"
        );
        wait_until(|| {
            registry
                .lock()
                .is_ok_and(|r| r.pinned_client(bea, "telegram").is_ok_and(|p| p.is_none()))
        })
        .await;
        // With the pin gone, automatic routing decides again: her frames last went up from the
        // laptop, so sticky keeps them there.
        pick(bea, Channel::Telegram, "laptop");
        // Any of her PCs may be chosen by name from another one, and `show` only tells. One that
        // is on and does not take the channel is told to.
        let ask = |id: &str, more: Value| {
            let mut f = json!({"type": "route_pin", "id": id, "personId": bea.to_string(),
                               "channel": "telegram"});
            f.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            assert!(lline.receive(gl, &f.to_string()));
        };
        ask("rp4", json!({"machine": "desk"}));
        let named = wait_frames(&mut rx_l2, "route_pin_result").await.remove(0);
        assert_eq!(named["ok"], json!(true), "{named}");
        pick(bea, Channel::Telegram, "desk");
        ask("rp5", json!({"show": true}));
        let shown = wait_frames(&mut rx_l2, "route_pin_result").await.remove(0);
        let pcs = shown["machines"].as_array().unwrap();
        let desk_row = pcs
            .iter()
            .find(|m| m["name"].as_str().unwrap().eq_ignore_ascii_case("desk"))
            .unwrap();
        assert_eq!(
            (
                &desk_row["on"],
                &desk_row["pinned"],
                &desk_row["now"],
                pcs.len()
            ),
            (&json!(true), &json!(true), &json!(true), 2),
            "{shown}"
        );
        ask("rp6", json!({"machine": "attic"}));
        let unknown = wait_frames(&mut rx_l2, "route_pin_result").await.remove(0);
        assert_eq!(unknown["ok"], json!(false), "{unknown}");
        pick(bea, Channel::Telegram, "desk");
        assert!(lines.clear_pin(bea, Channel::Telegram));
        // A pin refused for another person still gets its answer, not silence.
        assert!(lline.receive(
            gl,
            &json!({"type": "route_pin", "id": "rp3", "personId": "404", "channel": "telegram"})
                .to_string()
        ));
        let refused = wait_frames(&mut rx_l2, "route_pin_result").await.remove(0);
        assert_eq!(
            (refused["id"].as_str(), refused["ok"].as_bool()),
            (Some("rp3"), Some(false)),
            "the refusal was answered with {refused}"
        );
        // A message ask naming a person this PC may not act for is answered at once, not
        // left to time out, and nothing is sent.
        assert!(lline.receive(
            gl,
            &json!({"type": "tg_message", "id": "tm1", "personId": "404", "op": "send",
                    "text": "hi", "silent": false})
            .to_string()
        ));
        let msg_refused = wait_frames(&mut rx_l2, "tg_message_result").await.remove(0);
        assert_eq!(
            (msg_refused["id"].as_str(), msg_refused["ok"].as_bool()),
            (Some("tm1"), Some(false)),
            "the message refusal was answered with {msg_refused}"
        );
        assert!(
            msg_refused["error"]
                .as_str()
                .unwrap()
                .contains("may not send or change messages"),
            "{msg_refused}"
        );
        // A PC that only offered to stand in takes her Telegram once her own has been away a
        // while, keeps what it was given when hers is back, and never becomes where she talks.
        lines.sticky.lock().unwrap().clear();
        assert!(lline.receive(
            gl,
            &json!({"type": "device", "uid": "uid-laptop", "name": "Laptop", "run": true,
                    "people": [{"personId": bea.to_string(), "standIn": true}]})
            .to_string()
        ));
        wait_until(|| lline.stands_in_for(bea)).await;
        pick(bea, Channel::Telegram, "desk");
        dline.detach(dline.generation().unwrap());
        pick(bea, Channel::Telegram, "none");
        lines.stand_in_after.store(0, Ordering::SeqCst);
        pick(bea, Channel::Telegram, "laptop");
        pick(bea, Channel::Voice, "none");
        assert!(route.send(&json!({"type": "telegram", "id": "m11", "text": "hi"})));
        assert_eq!(wait_frames(&mut rx_l2, "telegram").await[0]["id"], "m11");
        while up.try_recv().is_ok() {}
        assert!(lline.receive(
            gl,
            &json!({"type": "telegram_ack", "id": "m11", "personId": bea.to_string()}).to_string()
        ));
        assert_eq!(
            up.recv().await.unwrap(),
            (bea, laptop, Upstream::TelegramAck("m11".into()))
        );
        let (tx_d3, _rx_d3) = mpsc::unbounded_channel();
        dline.attach(tx_d3);
        pick(bea, Channel::Telegram, "desk");
        assert!(route.holds(gl), "the laptop still finishes its answer");
        // Hers is on but takes no Telegram: she switched it off there, so nobody steps in.
        assert!(dline.receive(
            dline.generation().unwrap(),
            &json!({"type": "device", "uid": "uid-desk", "name": "Desk", "run": true,
                    "people": [{"personId": bea.to_string(), "telegram": false}]})
            .to_string()
        ));
        wait_until(|| {
            dline
                .claim_for(bea)
                .is_some_and(|(telegram, _, _)| !telegram)
        })
        .await;
        pick(bea, Channel::Telegram, "none");
        // Chosen while it is off: it is told to take the channel when it is back, and only once.
        dline.detach(dline.generation().unwrap());
        assert!(lline.receive(
            gl,
            &json!({"type": "route_pin", "id": "rp7", "personId": bea.to_string(),
                    "channel": "telegram", "machine": "desk"})
            .to_string()
        ));
        let away = wait_frames(&mut rx_l2, "route_pin_result").await.remove(0);
        assert_eq!(away["ok"], json!(true), "{away}");
        let (tx_d4, mut rx_d4) = mpsc::unbounded_channel();
        dline.attach(tx_d4);
        let says = json!({"type": "device", "uid": "uid-desk", "name": "Desk", "run": true,
                          "people": [{"personId": bea.to_string(), "telegram": false}]})
        .to_string();
        assert!(dline.receive(dline.generation().unwrap(), &says));
        let take = wait_frames(&mut rx_d4, "channel_take").await.remove(0);
        assert_eq!(
            (&take["personId"], &take["channel"]),
            (&json!(bea.to_string()), &json!("telegram"))
        );
        assert!(dline.receive(dline.generation().unwrap(), &says));
        assert!(dline.receive(
            dline.generation().unwrap(),
            &json!({"type": "route_pin", "id": "rp8", "personId": bea.to_string(),
                    "channel": "telegram", "show": true})
            .to_string()
        ));
        let later = wait_frames(&mut rx_d4, "route_pin_result").await;
        assert_eq!(later.len(), 1, "{later:?}");
        while let Ok(f) = rx_d4.try_recv() {
            assert!(!f.contains("channel_take"), "told once: {f}");
        }
        // No PC acts for a stranger, however it is named.
        assert!(lines.route_for(404, Channel::Telegram).is_none());
    }
}
