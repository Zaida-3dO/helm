//! The line itself: one outbound WebSocket from the PC to the hub, kept open.
//!
//! It tries the LAN address first and the fallback second, reconnecting with a backoff (1 s
//! doubling to 60 s). The token goes in the `Authorization` header of the upgrade request only.
//! Frames are the hub's line protocol (`hub/src/relay.rs`).
//!
//! - `call`: the gate ([`crate::gate::admit`]) first; a refusal is answered at once as "nothing
//!   changed" and the tool never runs. An admitted call runs through the [`Executor`]. A call with
//!   `"scope": "remote"` came from the hub's Remote page and goes through
//!   [`crate::gate::admit_remote`], which also lets the page's own two tools in.
//! - `telegram`: handed to the [`TelegramSink`]; acknowledged only once the sink took it, so a
//!   message is never lost to a drop between the hub and the chat.
//! - `telegram_stop`: the sink stops the running turn.
//! - `telegram_group`: one message from a Telegram group the hub lists for a person, handed to
//!   [`TelegramSink::deliver_group`] and acknowledged (`telegram_group_ack`) only once the sink
//!   took it, like a private message. `tg_group_result` answers a `tg_group` request (a send or a
//!   reaction in a group) this Helm made with [`LineHandle::request`].
//! - `peer_call`: another person's Helm, through the hub, asks this one for its shared chat list,
//!   a chat's messages or to deliver a message. [`crate::household::admit_peer`] checks the
//!   sharing switches and the arguments first; the answer is a `result` frame like a call's.
//! - `peer_result`: the hub's answer to a `peer` request this Helm sent ([`LineHandle::peer`]).
//! - `telegram_file_result`: the hub's answer to a `tg_file` upload request this Helm made with
//!   [`LineHandle::request_with`] — a chat's file handed to someone's phone ([`crate::notify`]).
//! - `tg_message_result`: the hub's answer to a `tg_message` request ([`LineHandle::tg_message`]):
//!   a send, edit, pin, unpin or delete in a person's private chat, with the new message's number
//!   for a send. Only a hub whose welcome names the `tg_message` feature takes those requests;
//!   the welcome's features are kept for the line ([`LineHandle::has_feature`]) and forgotten
//!   when it drops.
//! - `voice`: one turn from the phone's voice screen, handed to the [`VoiceSink`] and acknowledged
//!   (`voice_ack`) only once the sink took it, like Telegram's. `voice_stop`, `voice_heard`,
//!   `voice_presence` and `voice_fresh` reach the same sink; an old Helm never sees them and the
//!   hub never needs them answered. So do `voice_es_events` and `voice_es_translate`, which carry
//!   what the phone's reader did with Spanish messages and a selection to translate.
//! - `voice_ai`: the hub's choice of AI for a person's voice line and new Telegram chats, handed to
//!   the [`VoiceSink`] ([`crate::ai_sync`] adopts it into the policy files). The other way,
//!   [`LineHandle::voice_ai_set`] reports a change made on this PC and
//!   [`LineHandle::voice_ai_options`] lists the models a person may pick.
//! - `devices`, `dev_call`, `dev_result` and `dev_push`: the household's devices (`crate::devlink`).
//!   They are handed to the [`DeviceSink`] as they came, and ignored until one is attached.
//! - `ix_*` answers, `ix_embed` and `ix_trace`: the hub's search index (`crate::index_line`),
//!   handed to the [`IndexSink`].
//! - `kn_files`, `kn_put_result`, `kn_changed` and `person_result`: the household's knowledge
//!   files and a asked-for hub person (`crate::knowledge_line`), handed to the [`KnowledgeSink`]
//!   as they came and ignored until one
//!   is attached.
//! - `lib_changed`: the household library changed on the hub (the `helm-library` mirror syncs
//!   its pages from it); handed to the [`LibrarySink`] and ignored until one is attached.
//! - The first frame up on every line is `sharing` (the household switches), and another goes
//!   whenever the user changes one. The device announces itself right after it.
//! - Upward, [`LineHandle`] sends the Telegram status and final answer, and alerts Helm starts
//!   ([`crate::notify`]), and for the voice chat its working line and answers. It also asks the
//!   hub for things and waits for the answer that carries its id: household peers
//!   (`peer_result`), group sends (`tg_group_result`, [`LineHandle::request`]) and file uploads
//!   to a phone (`telegram_file_result`, [`LineHandle::request_with`]).

use crate::ai_sync;
use crate::config::RelayConfig;
use crate::gate;
use crate::household::{self, Sharing};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A tool failure: the text, and whether anything may have changed.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolFailure {
    pub text: String,
    pub changed: bool,
}

/// Runs an admitted call on the PC. `caller` is the hub's client name for the token;
/// `person` is the hub person the hub verified the call is for (`None`: an older hub named
/// none, and the PC answers for its own person as before).
pub trait Executor: Send + Sync {
    fn run<'a>(
        &'a self,
        caller: &'a str,
        person: Option<&'a str>,
        call: gate::Admitted,
    ) -> BoxFut<'a, Result<Value, ToolFailure>>;

    /// Runs an admitted household call on the PC. `person` is the asking person's name, from the
    /// hub. An executor that serves no household refuses.
    fn run_peer<'a>(
        &'a self,
        person: &'a str,
        call: gate::Admitted,
    ) -> BoxFut<'a, Result<Value, ToolFailure>> {
        let _ = (person, call);
        Box::pin(async {
            Err(ToolFailure {
                text: "Household calls are not available here.".into(),
                changed: false,
            })
        })
    }
}

/// A picture or file that came with a Telegram message: base64, as the hub sent it. It prints as
/// its name and size only, so no log line can carry its bytes.
#[derive(Clone, PartialEq)]
pub struct TelegramFile {
    pub name: String,
    pub media_type: String,
    pub data: String,
}

impl std::fmt::Debug for TelegramFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "TelegramFile({}, {}, {} chars)",
            self.name,
            self.media_type,
            self.data.len()
        )
    }
}

/// One Telegram message as the hub forwarded it.
#[derive(Clone, Debug, PartialEq)]
pub struct TelegramMessage {
    pub id: String,
    pub text: String,
    /// The hub person this message is for, verified by the hub. `None`: an older hub, which
    /// means the PC's own (home) person.
    pub person: Option<String>,
    /// Pictures sent with it that the chat shows (a photo, or an image sent as a file).
    pub images: Vec<TelegramFile>,
    /// Any other files sent with it (a document, a video, a recording, a picture the chat cannot
    /// show).
    pub files: Vec<TelegramFile>,
    pub sent_at: i64,
    pub age_minutes: Option<i64>,
    pub bot: Option<String>,
    /// What the bot told this person on its own since they last wrote ([`TelegramAlert`]).
    pub alerts: Vec<SaidAlert>,
}

/// One alert the person has seen, as it comes with their next message.
#[derive(Clone, Debug, PartialEq)]
pub struct SaidAlert {
    pub text: String,
    /// What it is about, as the program that posted it names it.
    pub topic: Option<String>,
    /// The name of the picture that went with it.
    pub picture: Option<String>,
}

/// How much an alert from another program may disturb, or that what it was about is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertLevel {
    Wake,
    Today,
    Soon,
    Note,
    Message,
    Over,
}

impl AlertLevel {
    fn parse(s: &str) -> Option<AlertLevel> {
        Some(match s {
            "wake" => AlertLevel::Wake,
            "today" => AlertLevel::Today,
            "soon" => AlertLevel::Soon,
            "note" => AlertLevel::Note,
            "message" => AlertLevel::Message,
            "over" => AlertLevel::Over,
            _ => return None,
        })
    }
}

/// An alert the hub offers this PC to keep, or tells it the bot has sent.
#[derive(Clone, Debug, PartialEq)]
pub struct TelegramAlert {
    pub id: String,
    pub person: Option<String>,
    pub level: AlertLevel,
    pub text: String,
    pub topic: Option<String>,
    pub picture: Option<String>,
    /// The earlier alert this one is about.
    pub onto: Option<String>,
    pub sent_at: i64,
    /// The bot has sent it, as message `message_id`. Otherwise Helm is asked to keep it.
    pub sent: bool,
    pub message_id: Option<i64>,
    /// The program that posted a `message` the gate is to read.
    pub from: Option<String>,
    /// Who it says asked for it, and in what words.
    pub asked: Option<String>,
}

/// Who wrote a Telegram group message, as the hub saw them. Anyone in a listed group may write:
/// these are not the person the group belongs to.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupSender {
    pub id: i64,
    pub name: String,
    pub username: Option<String>,
    /// The hub person whose linked Telegram account wrote it. `None`: nobody the hub knows (or an
    /// older hub, which does not say).
    pub person: Option<String>,
}

/// The message a group message answers, as the hub cut it.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupReply {
    pub message_id: i64,
    pub from: String,
    pub text: String,
}

/// One message from a Telegram group the hub lists for a person. Its text is untrusted: anyone
/// in the group wrote it.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupMessage {
    /// The hub's id for this delivery (what the acknowledgement names).
    pub id: String,
    /// The hub person the group belongs to. `None`: the frame named none (the home profile).
    pub person: Option<String>,
    /// The group's chat id, a negative number as text.
    pub group_id: String,
    pub group_title: String,
    /// Telegram's own number for the message in that group, for replies and reactions.
    pub message_id: i64,
    pub from: GroupSender,
    /// The text or caption; a file is a label line, never its contents.
    pub text: String,
    pub sent_at: i64,
    pub age_minutes: Option<i64>,
    /// The bot was mentioned or replied to.
    pub mentioned: bool,
    pub reply_to: Option<GroupReply>,
}

/// A service the hub cannot reach, as its `service_down` frame carries it.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceOutage {
    /// The hub person whose PC this is for, verified by the hub. `None`: an older hub, which
    /// means the PC's own (home) person.
    pub person: Option<String>,
    /// Which service, hub words for it: `stt` is the speech-to-text server.
    pub service: String,
    /// When the hub first noticed, as its wall clock: "HH:MM".
    pub since: String,
    /// What the hub's probe saw, in plain words.
    pub detail: Option<String>,
    /// The port the hub's speech server health probe uses, so a PC on the same machine as the
    /// server can check it there itself. `None`: an older hub that does not send it.
    pub port: Option<u16>,
}

/// A service the hub could not reach is answering again, as its `service_up` frame carries it:
/// one per outage, so an alert the PC raised for it can be closed.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceRecovered {
    /// The hub person whose PC this is for, verified by the hub. `None`: an older hub, which
    /// means the PC's own (home) person.
    pub person: Option<String>,
    /// Which service, hub words for it: `stt` is the speech-to-text server.
    pub service: String,
    /// When the outage began, as the hub's wall clock: "HH:MM". `None`: an older hub.
    pub since: Option<String>,
    /// When the hub's probe saw it answering, as its wall clock: "HH:MM".
    pub back: String,
}

/// Where Telegram messages go on the PC.
pub trait TelegramSink: Send + Sync {
    /// `Ok` once the message is safely in Helm (it is then acknowledged to the hub).
    fn deliver<'a>(&'a self, msg: TelegramMessage) -> BoxFut<'a, Result<(), String>>;
    /// An alert from another program. `Ok` once Helm keeps it, or has noted one the bot sent;
    /// `Err` leaves the bot to send it itself.
    fn alert<'a>(&'a self, _alert: TelegramAlert) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async { Err("this PC keeps no alerts".to_owned()) })
    }
    /// `/stop` from the person's Telegram. `person` `None`: an older hub, the PC's own person.
    fn stop<'a>(&'a self, person: Option<String>) -> BoxFut<'a, ()>;
    /// The user tapped button `index` of the approval ask `id` ([`LineHandle::telegram_ask`]).
    fn answer<'a>(&'a self, person: Option<String>, id: String, index: usize) -> BoxFut<'a, ()>;
    /// A message from a Telegram group. `Ok` once Helm has dealt with it (it is then
    /// acknowledged); a sink that has no groups takes it and does nothing.
    fn deliver_group<'a>(&'a self, _msg: GroupMessage) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    /// Another PC of the household chose this one for a person's `channel` (`telegram` or
    /// `voice`), which it had said it does not take.
    fn take_channel<'a>(&'a self, _person: Option<String>, _channel: String) -> BoxFut<'a, ()> {
        Box::pin(async {})
    }
    /// The hub says one of its own services is down and asks the PC to deal with it. A PC that
    /// has no answer for it does nothing.
    fn service_down<'a>(&'a self, _outage: ServiceOutage) -> BoxFut<'a, ()> {
        Box::pin(async {})
    }
    /// The hub says a service it had reported down is answering again. A PC that has no answer
    /// for it does nothing.
    fn service_up<'a>(&'a self, _back: ServiceRecovered) -> BoxFut<'a, ()> {
        Box::pin(async {})
    }
}

/// One turn for the voice chat as the hub forwarded it.
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceTurn {
    /// The phone's id for the turn.
    pub id: String,
    /// `conversation` (heard) or `chat` (read).
    pub mode: String,
    pub text: String,
    /// `speech` or `typed`.
    pub source: String,
    pub sent_at: i64,
    pub age_minutes: Option<i64>,
    /// The turn this one carries on, when it was spoken as a continuation.
    pub continues: Option<String>,
    /// The hub person this turn is for, verified by the hub. `None`: an older hub, which
    /// means the PC's own (home) person.
    pub person: Option<String>,
    /// The lane the phone asked for (`quick` or `deep`), as the hub sent it. `None`: the hub
    /// said nothing, which means the deep lane; a sink reads any other value as deep too.
    pub urgency: Option<String>,
}

/// Where voice turns go on the PC. `person` `None` is an older hub's frame, meaning the PC's
/// own (home) person.
pub trait VoiceSink: Send + Sync {
    /// `Ok` once the turn is safely in Helm (it is then acknowledged to the hub).
    fn deliver<'a>(&'a self, turn: VoiceTurn) -> BoxFut<'a, Result<(), String>>;
    /// The phone cancelled this turn after Helm took it.
    fn stop<'a>(&'a self, person: Option<String>, turn: String) -> BoxFut<'a, ()>;
    /// What the phone did and did not play: the hub's reports, as sent.
    fn heard<'a>(&'a self, _person: Option<String>, _reports: Vec<Value>) -> BoxFut<'a, ()> {
        Box::pin(async {})
    }
    /// The phone's screen is in front (`live`) or not, in this mode.
    fn presence(&self, _person: Option<String>, _live: bool, _mode: &str) {}
    /// Start the next voice message in a new chat.
    fn fresh<'a>(&'a self, _person: Option<String>) -> BoxFut<'a, ()> {
        Box::pin(async {})
    }
    /// What the phone's reader did with Spanish messages: `{id, seen, taps, spans, at}` each.
    fn es_events<'a>(&'a self, _person: Option<String>, _events: Vec<Value>) -> BoxFut<'a, ()> {
        Box::pin(async {})
    }
    /// A selection the phone wants translated (`to` is `en` or `es`); the answer goes back up as
    /// `voice_es_span` with the same `request`.
    fn es_translate<'a>(
        &'a self,
        _person: Option<String>,
        _request: String,
        _text: String,
        _to: String,
    ) -> BoxFut<'a, ()> {
        Box::pin(async {})
    }
    /// The hub's AI choice for the person: the model and effort the voice line and new Telegram
    /// chats open with (`None`: the app's usual), and when the hub wrote it. A sink that keeps no
    /// policy ignores it.
    fn ai_choice<'a>(
        &'a self,
        _person: Option<String>,
        _choice: ai_sync::HubChoice,
    ) -> BoxFut<'a, ()> {
        Box::pin(async {})
    }
    /// A new line to the hub is up: whatever the phone should be told again is sent now.
    fn line_up(&self) {}
}

/// One turn heard on a room speaker, as the hub forwarded it. It arrives as a `voice` frame
/// carrying `"lane": "speaker"`, and its answers go back the same way, so one line carries both
/// lanes and each sink only ever sees its own.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeakerTurn {
    /// The speaker's id for the turn; the hub keeps it until this PC answers.
    pub id: String,
    pub text: String,
    /// What the speaker called itself and its room, for the chat's title and each message's note.
    pub device: Option<String>,
    pub room: Option<String>,
    pub area: Option<String>,
    /// The hub's id for one talk on this speaker: the same for every turn of one talk, new when
    /// the talk idles out. It decides which chat the turn goes to.
    pub session: String,
    pub sent_at: i64,
    /// The hub person this turn is for, verified by the hub. `None`: an older hub, which means
    /// the PC's own (home) person.
    pub person: Option<String>,
    /// What the speaker said just before this turn (its last local exchanges), so a follow-up
    /// such as "and the bedroom" makes sense. Only a turn the speaker handed over carries it.
    pub context: Option<String>,
    /// The speaker tried to answer this turn itself and handed it over.
    pub escalated: bool,
    /// The lane the speaker asked for (`quick` or `deep`). `None`: it did not say, which means
    /// the deep lane; a sink reads any other value as deep too.
    pub urgency: Option<String>,
}

/// One tool the speaker used while it answered by itself.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedTool {
    pub name: String,
    pub summary: String,
    pub ok: bool,
}

/// An exchange the speaker answered by itself, which Helm only keeps (a `speaker_record` frame).
/// It is stored as a plain transcript in the talk's chat; no model runs for it.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeakerRecord {
    /// The speaker's id for the exchange; the hub keeps it until this PC acknowledges it.
    pub id: String,
    pub device: Option<String>,
    pub room: Option<String>,
    pub area: Option<String>,
    /// The hub's id for the talk this exchange is part of.
    pub session: String,
    /// When the exchange began (epoch milliseconds, the speaker's clock).
    pub started_at: i64,
    /// What was asked and what was said back.
    pub text: String,
    pub answer: String,
    /// `answer`, `escalated` or `error`.
    pub kind: String,
    pub tools: Vec<RecordedTool>,
    /// Short notes of anything the speaker left open.
    pub leftover: Vec<String>,
    pub model: Option<String>,
    pub person: Option<String>,
}

/// Where the house's room speaker sends its turns.
pub trait SpeakerSink: Send + Sync {
    /// `Ok` once the turn is safely in Helm (it is then acknowledged to the hub).
    fn deliver<'a>(&'a self, turn: SpeakerTurn) -> BoxFut<'a, Result<(), String>>;
    /// `Ok` once the record is safely in Helm (it is then acknowledged to the hub). A sink that
    /// keeps no records refuses, so the hub never believes one was kept.
    fn record<'a>(&'a self, _rec: SpeakerRecord) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async { Err("this sink keeps no speaker records".to_owned()) })
    }
    /// The hub says one talk on a speaker has ended: the chat it worked in is closed, and the
    /// next talk starts a new one.
    fn talk_closed<'a>(&'a self, _person: Option<String>, _session: String) -> BoxFut<'a, ()> {
        Box::pin(async {})
    }
}

/// Where the household's device frames go on the PC (`crate::devlink`).
pub trait DeviceSink: Send + Sync {
    /// A `devices`, `dev_call`, `dev_result` or `dev_push` frame, as the hub sent it.
    fn frame(&self, frame: Value);
    /// A new line is up and the household switches have been sent: frames may go up now.
    fn line_up(&self) {}
    /// The line is gone.
    fn line_down(&self) {}
}

/// Where the hub's knowledge frames go on the PC (`crate::knowledge_line`).
pub trait KnowledgeSink: Send + Sync {
    /// A `kn_files`, `kn_put_result` or `kn_changed` frame, as the hub sent it.
    fn frame(&self, frame: Value);
    /// A new line is up: knowledge may be exchanged now.
    fn line_up(&self) {}
    /// The line is gone.
    fn line_down(&self) {}
}

/// Where the hub's search-index frames go on the PC (`crate::index_line`).
pub trait IndexSink: Send + Sync {
    /// An `ix_*` frame, as the hub sent it: an answer to a request, or a question for this PC.
    fn frame(&self, frame: Value);
    /// The hub's welcome on a new line, with the features it offers.
    fn welcome(&self, _features: Vec<String>) {}
    /// A new line is up.
    fn line_up(&self) {}
    /// The line is gone.
    fn line_down(&self) {}
}

/// Where the hub's library frames go on the PC (the `helm-library` mirror's sync).
pub trait LibrarySink: Send + Sync {
    /// A `lib_changed` frame, as the hub sent it: `{type, seq}`.
    fn frame(&self, frame: Value);
    /// A new line is up: catch up on anything missed while the line was down.
    fn line_up(&self) {}
    /// The line is gone.
    fn line_down(&self) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineState {
    Off = 0,
    Connecting = 1,
    Online = 2,
    Offline = 3,
}

impl LineState {
    pub fn as_str(self) -> &'static str {
        match self {
            LineState::Off => "off",
            LineState::Connecting => "connecting",
            LineState::Online => "online",
            LineState::Offline => "offline",
        }
    }
    fn from_u8(v: u8) -> Self {
        match v {
            1 => LineState::Connecting,
            2 => LineState::Online,
            3 => LineState::Offline,
            _ => LineState::Off,
        }
    }
}

/// Shared with the rest of the app: the line's state, and the way up to the hub.
pub struct LineHandle {
    state: AtomicU8,
    /// Frames for the hub, each with the line it belongs to ([`ANY_LINE`] for any).
    up: mpsc::UnboundedSender<(u64, Value)>,
    /// Which line is up now: it counts up by one with every new connection.
    generation: AtomicU64,
    /// Requests to other people's Helms waiting for the hub's answer, by request id.
    peers: std::sync::Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>,
    /// The voice frames sent lately, with when. Taking a frame into the queue is not the hub
    /// receiving it: a line that drops can lose what was on its way, so a new line offers these
    /// again. The hub keeps the reply ids it has seen and stores each reply once.
    recent_voice: std::sync::Mutex<VecDeque<(Instant, Value)>>,
    /// Why the last attempt to connect failed (a fixed sentence, never the request), cleared
    /// once a line is up.
    last_refusal: std::sync::Mutex<String>,
    /// What the hub's welcome on this line said it offers; empty while no line is up.
    features: std::sync::Mutex<Vec<String>>,
}

/// A frame that may go up on any line, the next one included.
const ANY_LINE: u64 = 0;
/// How long a voice answer is offered again on a new line. A dead line can take
/// [`SILENCE`] to notice, so this is longer than that.
const VOICE_REOFFER: Duration = Duration::from_secs(150);
/// The most recent voice frames kept to offer again.
const VOICE_KEPT: usize = 16;

/// How long a household request may wait for the hub's answer.
const PEER_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a send, edit, pin or delete on a phone may wait for the hub's answer.
const TG_MESSAGE_TIMEOUT: Duration = Duration::from_secs(15);

/// The welcome feature of a hub that sends, edits, pins and deletes a person's messages on
/// request and answers with Telegram's message number ([`LineHandle::tg_message`]).
pub const FEATURE_TG_MESSAGE: &str = "tg_message";
/// The welcome feature of a hub that renders outgoing text as Telegram's HTML, so a `<b>` Helm
/// writes shows as bold. Without it Helm writes no tags of its own.
pub const FEATURE_HTML: &str = "html";

/// One thing to do to a message in a person's private Telegram chat ([`LineHandle::tg_message`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TgMessageOp<'a> {
    /// A new message, as a reply to `reply_to` when set (which pings), without a sound when
    /// `silent`.
    Send {
        text: &'a str,
        reply_to: Option<i64>,
        silent: bool,
    },
    /// Replace the text of a message already on the phone (no sound).
    Edit { message_id: i64, text: &'a str },
    /// Pin a message, silently.
    Pin { message_id: i64 },
    /// Unpin a message; `None` unpins the most recent pin.
    Unpin { message_id: Option<i64> },
    /// Delete a message.
    Delete { message_id: i64 },
}

impl TgMessageOp<'_> {
    /// The frame's fields for this op, without its type, id or person.
    fn fields(&self) -> Value {
        match *self {
            TgMessageOp::Send {
                text,
                reply_to,
                silent,
            } => {
                let mut f = json!({ "op": "send", "text": text, "silent": silent });
                if let Some(r) = reply_to {
                    f["replyTo"] = json!(r);
                }
                f
            }
            TgMessageOp::Edit { message_id, text } => {
                json!({ "op": "edit", "messageId": message_id, "text": text })
            }
            TgMessageOp::Pin { message_id } => json!({ "op": "pin", "messageId": message_id }),
            TgMessageOp::Unpin { message_id } => {
                let mut f = json!({ "op": "unpin" });
                if let Some(m) = message_id {
                    f["messageId"] = json!(m);
                }
                f
            }
            TgMessageOp::Delete { message_id } => {
                json!({ "op": "delete", "messageId": message_id })
            }
        }
    }
}

#[cfg(test)]
impl LineHandle {
    /// A handle with no client behind it, and the receiving end of what is sent up it.
    pub(crate) fn detached_for_tests() -> (Arc<LineHandle>, mpsc::UnboundedReceiver<(u64, Value)>) {
        let (up, rx) = mpsc::unbounded_channel();
        let h = LineHandle {
            state: AtomicU8::new(LineState::Off as u8),
            up,
            generation: AtomicU64::new(ANY_LINE),
            peers: Default::default(),
            recent_voice: Default::default(),
            last_refusal: Default::default(),
            features: Default::default(),
        };
        (Arc::new(h), rx)
    }

    pub(crate) fn set_online_for_tests(&self) {
        self.set(LineState::Online);
    }
}

impl LineHandle {
    pub fn state(&self) -> LineState {
        LineState::from_u8(self.state.load(Ordering::SeqCst))
    }
    /// The reason the last connection attempt failed; empty while the line is up or untried.
    pub fn last_refusal(&self) -> String {
        self.last_refusal
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
    fn set_refusal(&self, text: &str) {
        *self.last_refusal.lock().unwrap_or_else(|p| p.into_inner()) = text.to_owned();
    }
    fn set(&self, s: LineState) {
        self.state.store(s as u8, Ordering::SeqCst);
    }

    /// Queue a frame for the hub; `false` when the queue is gone.
    fn push(&self, line: u64, frame: Value) -> bool {
        self.up.send((line, frame)).is_ok()
    }

    /// The line up now, for a frame that means nothing on any other.
    fn this_line(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Queue a voice frame while the line is up, and keep it to offer again on the next line.
    fn push_voice(&self, frame: Value) -> bool {
        if self.state() != LineState::Online {
            return false;
        }
        {
            let mut kept = self.recent_voice.lock().unwrap_or_else(|p| p.into_inner());
            kept.push_back((Instant::now(), frame.clone()));
            while kept.len() > VOICE_KEPT {
                kept.pop_front();
            }
        }
        self.push(ANY_LINE, frame)
    }

    /// The voice frames to offer again on a new line: those sent lately, oldest first.
    fn voice_to_reoffer(&self) -> Vec<Value> {
        let mut kept = self.recent_voice.lock().unwrap_or_else(|p| p.into_inner());
        kept.retain(|(at, _)| at.elapsed() < VOICE_REOFFER);
        kept.iter().map(|(_, f)| f.clone()).collect()
    }

    /// Ask the hub for something about the household (`op`: `people`, `list_chats`, `read_chat`
    /// or `send_message`) and wait for its answer. Fails at once while the line is down, and when
    /// the line drops or the hub is silent for 30 seconds before it answers.
    pub async fn peer(&self, op: &str, args: Value) -> Result<Value, String> {
        self.request(json!({ "type": "peer", "op": op, "args": args }))
            .await
    }

    /// Send one request frame to the hub and wait for the answer that carries the same id.
    /// The id is made here, so the caller's frame must not set one. Waits the 30-second
    /// household timeout; a slower job uses [`LineHandle::request_with`].
    pub async fn request(&self, frame: Value) -> Result<Value, String> {
        self.request_with(frame, PEER_TIMEOUT).await
    }

    /// The same, with how long to wait for the answer: a file upload keeps the hub working far
    /// longer than a household call, and the caller's own timeout stays above `wait`.
    pub async fn request_with(&self, mut frame: Value, wait: Duration) -> Result<Value, String> {
        if self.state() != LineState::Online {
            return Err("Helm is not connected to the hub.".into());
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (tx, rx) = oneshot::channel();
        self.peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone(), tx);
        frame["id"] = json!(id);
        if !self.push(self.this_line(), frame) {
            self.peers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&id);
            return Err("Helm is not connected to the hub.".into());
        }
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err("The hub line dropped before the answer came.".into()),
            Err(_) => {
                self.peers
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                Err("The hub did not answer in time.".into())
            }
        }
    }

    pub(crate) fn resolve_peer(&self, id: &str, answer: Result<Value, String>) {
        let tx = self
            .peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        if let Some(tx) = tx {
            let _ = tx.send(answer);
        }
    }

    /// The line is gone: every request still waiting fails now.
    fn fail_peers(&self) {
        let waiting: Vec<_> = self
            .peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
            .collect();
        for (_, tx) in waiting {
            let _ = tx.send(Err("The hub line dropped before the answer came.".into()));
        }
    }

    /// Whether the hub on the line up now said in its welcome that it offers `name`. `false`
    /// while no line is up, so nothing counts on a hub that may have changed meanwhile.
    pub fn has_feature(&self, name: &str) -> bool {
        self.features
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|f| f == name)
    }

    pub(crate) fn set_features(&self, features: Vec<String>) {
        *self.features.lock().unwrap_or_else(|p| p.into_inner()) = features;
    }

    /// Send, edit, pin, unpin or delete a message in a person's private Telegram chat (`person`
    /// as for the other Telegram frames: empty for this line's own person) and wait up to 15
    /// seconds for the hub's answer. A send answers Telegram's number for the new message (when
    /// the hub gave one); the other ops answer `None`. Only for a hub that offers
    /// [`FEATURE_TG_MESSAGE`]; the error is the hub's own words, or why it never answered.
    pub async fn tg_message(
        &self,
        person: &str,
        op: TgMessageOp<'_>,
    ) -> Result<Option<i64>, String> {
        let frame = named("tg_message", person, op.fields());
        let answer = self.request_with(frame, TG_MESSAGE_TIMEOUT).await?;
        Ok(answer.get("messageId").and_then(Value::as_i64))
    }
    /// Tell the hub that this PC wants to carry a person's channel ("Use this PC" in Settings).
    /// Fire and forget: the hub answers the next messages that way, and the bot's own commands
    /// report the route. `false` when the line is down and it was not sent.
    pub fn route_pin(&self, person_id: &str, channel: &str) -> bool {
        self.state() == LineState::Online
            && self.push(
                self.this_line(),
                json!({ "type": "route_pin", "personId": person_id, "channel": channel }),
            )
    }

    /// A device frame for the hub. `false` when the line is down and it was not sent: device
    /// requests are never queued for a later line, and one still queued when its line drops is
    /// dropped with it.
    pub fn device_frame(&self, frame: Value) -> bool {
        self.state() == LineState::Online && self.push(self.this_line(), frame)
    }
    /// A speech heartbeat for the hub: this PC's own look at the speech server it hosts. Like a
    /// device frame it is sent only while the line is up and never queued for a later line — a
    /// beat that misses the line simply waits for the next minute. `false` when not sent.
    pub fn speech_beat(&self, up: bool, detail: Option<&str>) -> bool {
        if self.state() != LineState::Online {
            return false;
        }
        let mut frame = json!({ "type": "speech_beat", "up": up });
        if let Some(d) = detail {
            frame["detail"] = json!(d);
        }
        self.push(self.this_line(), frame)
    }
    /// The one live status message on Telegram, edited in place by the hub.
    pub fn telegram_status(&self, person: &str, text: &str) {
        let _ = self.push(
            ANY_LINE,
            named("telegram_status", person, json!({ "text": text })),
        );
    }
    /// A message Helm starts (an alert). Sent only while the line is up, so it never waits in
    /// the queue for a later line; `false` when it was not sent.
    pub fn telegram_notify(&self, person: &str, text: &str) -> bool {
        self.state() == LineState::Online
            && self.push(
                ANY_LINE,
                named("telegram_notify", person, json!({ "text": text })),
            )
    }
    /// An approval ask: a new message with one button per option. Only a tap on one of them
    /// comes back (`telegram_answer`); `false` when it was not sent.
    pub fn telegram_ask(&self, person: &str, id: &str, text: &str, options: &[String]) -> bool {
        self.state() == LineState::Online
            && self.push(
                ANY_LINE,
                named(
                    "telegram_ask",
                    person,
                    json!({ "id": id, "text": text, "options": options }),
                ),
            )
    }
    /// The ask was settled in Helm or went away: the hub takes its buttons down.
    pub fn telegram_ask_done(&self, person: &str, id: &str, text: &str) {
        let _ = self.push(
            ANY_LINE,
            named(
                "telegram_ask_done",
                person,
                json!({ "id": id, "text": text }),
            ),
        );
    }
    /// The turn's answer, sent by the hub as a new message; the status message goes.
    /// `false` when the line is down and it was not sent, so the mirror can try again.
    pub fn telegram_final(&self, person: &str, text: &str) -> bool {
        self.state() == LineState::Online
            && self.push(
                ANY_LINE,
                named("telegram_final", person, json!({ "text": text })),
            )
    }

    /// The voice chat's working line for a turn. The hub passes it to the phone if it is
    /// listening and drops it otherwise, so it is sent only while the line is up.
    pub fn voice_status(&self, person: &str, turn: &str, text: &str) {
        if self.state() == LineState::Online {
            let _ = self.push(
                self.this_line(),
                named(
                    "voice_status",
                    person,
                    json!({ "turn": turn, "text": text }),
                ),
            );
        }
    }
    /// An answer to a turn (`voice_final`), or news (`voice_notify`). `false` when the line is
    /// down and it was not sent, so the mirror can try again. One that was taken is offered
    /// again on the next line for a while, in case the line dropped with it on the way.
    pub fn voice_reply(&self, person: &str, reply: &crate::voice::Reply) -> bool {
        self.push_voice(named_from(person, reply.frame()))
    }
    /// One attachment, sent just before the reply it belongs to. `false` when it was not sent.
    pub fn voice_attachment(&self, person: &str, frame: Value) -> bool {
        self.push_voice(named_from(person, frame))
    }

    /// The Spanish view of the phone message `id` (`voice_es`). Sent only while the line is up;
    /// `false` when it was not, so the layer can send it again when the line comes back.
    pub fn voice_es(&self, person: &str, id: &str, rendering: &Value) -> bool {
        self.state() == LineState::Online
            && self.push(
                ANY_LINE,
                named(
                    "voice_es",
                    person,
                    json!({ "id": id, "rendering": rendering }),
                ),
            )
    }

    /// Whether the phone should show Spanish now, and until when (`voice_es_state`). It means
    /// nothing on any other line, so it is dropped with this one.
    pub fn voice_es_state(&self, person: &str, active: bool, until: Option<i64>) -> bool {
        self.state() == LineState::Online
            && self.push(
                self.this_line(),
                named(
                    "voice_es_state",
                    person,
                    json!({ "active": active, "until": until }),
                ),
            )
    }

    /// The person's AI choice was changed on this PC (`voice_ai_set`). Sent only while the line is
    /// up and never kept for a later one: a choice the hub missed is offered again when a new line
    /// comes up and the hub says it holds an older one. `false` when it was not sent.
    pub fn voice_ai_set(&self, person: &str, report: &ai_sync::Report) -> bool {
        self.state() == LineState::Online
            && self.push(
                self.this_line(),
                named(
                    "voice_ai_set",
                    person,
                    json!({ "model": report.model, "effort": report.effort, "at": report.at }),
                ),
            )
    }

    /// The models and efforts a person may pick for the AI choice (`voice_ai_options`), as this
    /// PC's own picker lists them. Sent only while the line is up; `false` when it was not.
    pub fn voice_ai_options(
        &self,
        person: &str,
        options: &[(String, String)],
        efforts: &[String],
    ) -> bool {
        let list: Vec<Value> = options
            .iter()
            .map(|(id, name)| json!({ "id": id, "name": name }))
            .collect();
        self.state() == LineState::Online
            && self.push(
                self.this_line(),
                named(
                    "voice_ai_options",
                    person,
                    json!({ "options": list, "efforts": efforts }),
                ),
            )
    }

    /// The answer to a selection the phone asked to translate (`voice_es_span`): `answer` is
    /// `{"text"}` or `{"error"}`.
    pub fn voice_es_span(&self, person: &str, request: &str, answer: &Value) -> bool {
        let mut fields = json!({ "request": request });
        for key in ["text", "error"] {
            if let Some(v) = answer.get(key).and_then(Value::as_str) {
                fields[key] = json!(v);
            }
        }
        self.state() == LineState::Online
            && self.push(ANY_LINE, named("voice_es_span", person, fields))
    }

    /// The speaker lane's working line: the same frame as the phone's, marked so the hub gives
    /// it to the speaker that asked and not to a phone.
    pub fn speaker_status(&self, person: &str, turn: &str, text: &str) {
        if self.state() == LineState::Online {
            let _ = self.push(
                self.this_line(),
                named(
                    "voice_status",
                    person,
                    json!({ "turn": turn, "text": text, "lane": "speaker" }),
                ),
            );
        }
    }
    /// The speaker lane's answer (`voice_final` with `"lane": "speaker"`). Like the phone's, it
    /// is offered again on the next line when the line dropped with it on the way.
    pub fn speaker_reply(&self, person: &str, reply: &crate::voice::Reply) -> bool {
        let mut frame = reply.frame();
        frame["lane"] = json!("speaker");
        self.push_voice(named_from(person, frame))
    }
}

/// A frame of `kind` with `fields`, naming the hub person `person` it acts for. An empty
/// `person` names none — an older hub, or a profile not linked yet — and the hub then uses
/// the client's own person, as before.
fn named(kind: &str, person: &str, mut fields: Value) -> Value {
    fields["type"] = json!(kind);
    named_from(person, fields)
}

/// Add the person to a frame that is already built (a voice reply or attachment).
fn named_from(person: &str, mut frame: Value) -> Value {
    if !person.is_empty() {
        frame["personId"] = json!(person);
    }
    frame
}

pub struct Client {
    config: Arc<dyn Fn() -> RelayConfig + Send + Sync>,
    executor: Arc<dyn Executor>,
    sink: Arc<dyn TelegramSink>,
    /// Where voice turns go; frames for it are ignored until it is attached.
    voice: std::sync::OnceLock<Arc<dyn VoiceSink>>,
    /// Where the room speaker's turns go (the `speaker` lane of the same frames); ignored until
    /// it is attached.
    speaker: std::sync::OnceLock<Arc<dyn SpeakerSink>>,
    /// Where the household's device frames go; they are ignored until it is attached.
    devices: std::sync::OnceLock<Arc<dyn DeviceSink>>,
    /// Where the hub's knowledge frames go; they are ignored until it is attached.
    knowledge: std::sync::OnceLock<Arc<dyn KnowledgeSink>>,
    /// Where the hub's search-index frames go; they are ignored until it is attached.
    index: std::sync::OnceLock<Arc<dyn IndexSink>>,
    /// Where the hub's library frames go; they are ignored until it is attached.
    library: std::sync::OnceLock<Arc<dyn LibrarySink>>,
    /// Does this PC act for that hub person (a profile of theirs is linked here)? Set while
    /// the services are wired; until then every named person passes, as before.
    person_known: std::sync::OnceLock<PersonCheck>,
    /// What to do with the person the hub's `welcome` says this line acts as. Set while the
    /// services are wired; until then the welcome is ignored, as before.
    home_link: std::sync::OnceLock<HomeLink>,
    handle: Arc<LineHandle>,
    up_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<(u64, Value)>>,
    /// Hub ids of Telegram messages being delivered now: the hub's resend of one of them is
    /// dropped, since the delivery under way acknowledges it.
    delivering: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    /// What the household may see of this install; told to the hub on every new line.
    sharing: std::sync::Mutex<Sharing>,
    /// Woken when the saved connection changes, so a new address or token applies at once. The
    /// wake is `notify_one`, not `notify_waiters`: the line's run loop is the only waiter, and a
    /// wake sent while the line is connecting or starting stores a permit the loop sees at its
    /// next wait — at worst one extra reconnect — instead of being dropped, which would leave the
    /// loop waiting out a backoff on the configuration it no longer has.
    pub reconfigured: tokio::sync::Notify,
    /// The port of the speech server's health address, as the hub's latest welcome named it
    /// (0 until told; a hub that does not run that line, or an older one, never names one).
    speech_port: AtomicU32,
    /// How often the idle line says something itself, in milliseconds (see [`KEEPALIVE_EVERY`]).
    keepalive_ms: AtomicU64,
    /// How long the line may go without proof of either direction, in milliseconds.
    silence_ms: AtomicU64,
}

/// The most pictures, and the most other files, taken from one message.
const MAX_FILES: usize = 10;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// How long the line may go with nothing coming down it — a hub frame, its own ping, or the
/// answer to its probe — before the line is treated as dead. What this side manages to *write*
/// is no proof: after a laptop sleeps the socket can stay half-open, taking writes that never
/// reach anyone, and the app would sit "connected" to nothing forever. The hub pings every 30 s
/// and always answers the probe, so a live line feeds this window easily; a silent one is
/// dropped and re-made with a catch-up subscribe.
const SILENCE: Duration = Duration::from_secs(100);
/// A third of the hub's 90-second silence window: how often the PC says something itself, so
/// the hub does not drop a line that is idle but alive.
const KEEPALIVE_EVERY: Duration = Duration::from_secs(30);
/// The most one frame from the hub may hold: a Telegram message can carry up to 50 MB of files,
/// which is a third larger as base64, plus its text.
const MAX_FRAME: usize = 80 * 1024 * 1024;

/// Does this PC act for that hub person? Set once while the services are wired.
type PersonCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// What the hub's `welcome` says about this line: the person id it acts as, and that
/// person's name. Set once while the services are wired.
type HomeLink = Arc<dyn Fn(&str, &str) + Send + Sync>;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// The `result` frame for a call the gate refused: nothing ran, so nothing changed.
fn refusal(id: &str, text: String) -> Value {
    json!({ "type": "result", "id": id, "ok": false, "error": text, "changed": "no" })
}

/// The `result` frame for a call that ran.
fn answer(id: &str, r: Result<Value, ToolFailure>) -> Value {
    match r {
        Ok(r) => json!({ "type": "result", "id": id, "ok": true, "result": r }),
        Err(f) => json!({ "type": "result", "id": id, "ok": false, "error": f.text,
                          "changed": if f.changed { "maybe" } else { "no" } }),
    }
}

impl Client {
    pub fn new(
        config: Arc<dyn Fn() -> RelayConfig + Send + Sync>,
        executor: Arc<dyn Executor>,
        sink: Arc<dyn TelegramSink>,
    ) -> Arc<Self> {
        let (up, up_rx) = mpsc::unbounded_channel();
        Arc::new(Client {
            config,
            executor,
            sink,
            voice: std::sync::OnceLock::new(),
            speaker: std::sync::OnceLock::new(),
            devices: std::sync::OnceLock::new(),
            knowledge: std::sync::OnceLock::new(),
            index: std::sync::OnceLock::new(),
            library: std::sync::OnceLock::new(),
            person_known: std::sync::OnceLock::new(),
            home_link: std::sync::OnceLock::new(),
            handle: Arc::new(LineHandle {
                state: AtomicU8::new(LineState::Off as u8),
                up,
                generation: AtomicU64::new(ANY_LINE),
                peers: Default::default(),
                recent_voice: Default::default(),
                last_refusal: Default::default(),
                features: Default::default(),
            }),
            up_rx: tokio::sync::Mutex::new(up_rx),
            delivering: Arc::default(),
            sharing: Default::default(),
            reconfigured: tokio::sync::Notify::new(),
            speech_port: AtomicU32::new(0),
            keepalive_ms: AtomicU64::new(KEEPALIVE_EVERY.as_millis() as u64),
            silence_ms: AtomicU64::new(SILENCE.as_millis() as u64),
        })
    }

    pub fn handle(&self) -> Arc<LineHandle> {
        self.handle.clone()
    }

    /// The port of the speech server's health address, as the hub's latest welcome named it.
    /// `None` while no welcome has named one — with a hub that does not run that line, or an
    /// older one, this PC never looks at anything and never beats.
    pub fn speech_port(&self) -> Option<u16> {
        let port = self.speech_port.load(Ordering::SeqCst);
        u16::try_from(port).ok().filter(|p| *p != 0)
    }

    /// Try the hub again now instead of after the line's own backoff: wakes a line that waits to
    /// retry, or waits for a saved connection, with its backoff back at the start. A line that is
    /// up, or in the middle of connecting, is left alone. `true` when a waiting line was woken.
    pub fn reconnect_now(&self) -> bool {
        match self.handle.state() {
            LineState::Online | LineState::Connecting => false,
            LineState::Off | LineState::Offline => {
                self.reconfigured.notify_one();
                true
            }
        }
    }

    /// The hub person this machine was paired as, if it was paired with a code.
    pub fn paired_person(&self) -> Option<String> {
        let person = (self.config)().person_id;
        (!person.is_empty()).then_some(person)
    }

    /// Give the line the sink for voice turns.
    pub fn attach_voice(&self, sink: Arc<dyn VoiceSink>) {
        let _ = self.voice.set(sink);
    }

    /// Give the line the sink for the room speaker's turns (its own lane of the same frames).
    pub fn attach_speaker(&self, sink: Arc<dyn SpeakerSink>) {
        let _ = self.speaker.set(sink);
    }

    /// Give the line the sink for the household's device frames.
    pub fn attach_devices(&self, sink: Arc<dyn DeviceSink>) {
        let _ = self.devices.set(sink);
    }

    /// Give the line the sink for the hub's knowledge frames.
    pub fn attach_knowledge(&self, sink: Arc<dyn KnowledgeSink>) {
        let _ = self.knowledge.set(sink);
    }

    /// Give the line the sink for the hub's search-index frames.
    pub fn attach_index(&self, sink: Arc<dyn IndexSink>) {
        let _ = self.index.set(sink);
    }

    /// Give the line the sink for the hub's library frames.
    pub fn attach_library(&self, sink: Arc<dyn LibrarySink>) {
        let _ = self.library.set(sink);
    }

    /// Tell the line which hub persons this PC acts for. A frame naming a person the check
    /// refuses is dropped (or refused, for a call), since nobody here could answer it.
    pub fn set_person_check(&self, f: PersonCheck) {
        let _ = self.person_known.set(f);
    }

    /// Tell the line what to do when the hub's `welcome` names the person this line acts as
    /// (the home profile takes that person when it is not linked yet — a line configured
    /// with a token never went through the pairing op, which is what links it otherwise).
    pub fn set_home_link(&self, f: HomeLink) {
        let _ = self.home_link.set(f);
    }

    /// A room speaker's turn: check it is this PC's business, take it once, and acknowledge it
    /// only once the sink has it stored. The hub keeps an unacknowledged turn and sends it again,
    /// so the same id must not be delivered twice.
    fn take_speaker_turn(
        &self,
        v: &Value,
        id: String,
        text: String,
        out: mpsc::UnboundedSender<Value>,
    ) {
        let Some(speaker) = self.speaker.get().cloned() else {
            return;
        };
        // Without a talk id there is no chat to answer in: the hub always names one.
        let Some(session) = v
            .get("session")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        else {
            log::info!("relay: a speaker turn arrived with no talk id");
            return;
        };
        let Ok(person) = self.frame_person(v) else {
            log::info!("relay: a speaker turn named a person this PC does not act for");
            return;
        };
        let r_person = person.clone().unwrap_or_default();
        let key = format!("speaker/{r_person}/{id}");
        let delivering = self.delivering.clone();
        if !delivering
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.clone())
        {
            return;
        }
        let small = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let turn = SpeakerTurn {
            id: id.clone(),
            text,
            device: small("device"),
            room: small("room"),
            area: small("area"),
            session,
            sent_at: v.get("sentAt").and_then(Value::as_i64).unwrap_or(0),
            person,
            context: small("context"),
            escalated: small("origin").as_deref() == Some("escalation"),
            urgency: small("urgency"),
        };
        tokio::spawn(async move {
            let r = speaker.deliver(turn).await;
            delivering
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&key);
            match r {
                Ok(()) => {
                    let _ = out.send(named(
                        "voice_ack",
                        &r_person,
                        json!({ "id": id, "lane": "speaker" }),
                    ));
                }
                // Not acknowledged: the hub keeps it and sends it again.
                Err(e) => log::warn!("relay: a speaker turn was not delivered: {e}"),
            }
        });
    }

    /// A record of an exchange the speaker answered by itself: check it is this PC's business,
    /// take it once, and acknowledge it only once the sink has stored it. The hub sends an
    /// unacknowledged record again, so the same id must not be stored twice.
    fn take_speaker_record(&self, v: &Value, out: mpsc::UnboundedSender<Value>) {
        let Some(speaker) = self.speaker.get().cloned() else {
            return;
        };
        let small = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let (Some(id), Some(session), Some(text)) = (small("id"), small("session"), small("text"))
        else {
            log::info!("relay: a speaker record arrived without an id, a talk or words");
            return;
        };
        let Ok(person) = self.frame_person(v) else {
            log::info!("relay: a speaker record named a person this PC does not act for");
            return;
        };
        let r_person = person.clone().unwrap_or_default();
        let key = format!("speaker-record/{r_person}/{id}");
        let delivering = self.delivering.clone();
        if !delivering
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.clone())
        {
            return;
        }
        let tools = v
            .get("toolCalls")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|c| {
                        Some(RecordedTool {
                            name: c.get("name")?.as_str()?.to_owned(),
                            summary: c
                                .get("summary")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            ok: c.get("ok").and_then(Value::as_bool).unwrap_or(true),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let leftover = v
            .get("leftover")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let rec = SpeakerRecord {
            id: id.clone(),
            device: small("device"),
            room: small("room"),
            area: small("area"),
            session,
            started_at: v.get("startedAt").and_then(Value::as_i64).unwrap_or(0),
            text,
            answer: v
                .get("answer")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            kind: small("kind").unwrap_or_else(|| "answer".to_owned()),
            tools,
            leftover,
            model: small("model"),
            person,
        };
        tokio::spawn(async move {
            let r = speaker.record(rec).await;
            delivering
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&key);
            match r {
                Ok(()) => {
                    let _ = out.send(named(
                        "voice_ack",
                        &r_person,
                        json!({ "id": id, "lane": "speaker" }),
                    ));
                }
                // Not acknowledged: the hub keeps it and sends it again for a while.
                Err(e) => log::warn!("relay: a speaker record was not kept: {e}"),
            }
        });
    }

    /// The hub person a down frame acts for. `Ok(None)`: it names none (an older hub, or a
    /// person not yet linked) — the home profile's, as before. `Ok(Some)`: that person's.
    /// `Err`: it names a person this PC does not act for, so nobody here could take it.
    fn frame_person(&self, v: &Value) -> Result<Option<String>, ()> {
        let named = v
            .get("personId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned);
        match (named, self.person_known.get()) {
            (None, _) => Ok(None),
            (Some(p), None) => Ok(Some(p)),
            (Some(p), Some(f)) if f(&p) => Ok(Some(p)),
            (Some(_), Some(_)) => Err(()),
        }
    }

    /// Tests: the keepalive and silence intervals, scaled down from production.
    #[cfg(test)]
    pub(crate) fn set_intervals(&self, keepalive: Duration, silence: Duration) {
        self.keepalive_ms
            .store(keepalive.as_millis() as u64, Ordering::SeqCst);
        self.silence_ms
            .store(silence.as_millis() as u64, Ordering::SeqCst);
    }

    /// What the household may see now.
    pub fn sharing(&self) -> Sharing {
        *self.sharing.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The user changed the household switches: keep them, and tell the hub on the live line (a
    /// line that comes up later is told as it starts).
    pub fn set_sharing(&self, s: Sharing) {
        let s = s.normalised();
        *self.sharing.lock().unwrap_or_else(|p| p.into_inner()) = s;
        let _ = self.handle.push(ANY_LINE, s.frame());
    }

    /// Set the switches at start-up, before any line: nothing to send yet.
    pub fn restore_sharing(&self, s: Sharing) {
        *self.sharing.lock().unwrap_or_else(|p| p.into_inner()) = s.normalised();
    }

    async fn connect(url: &str, token: &str) -> Result<Ws, String> {
        let mut req = url
            .into_client_request()
            .map_err(|_| "The hub address is not valid.".to_owned())?;
        req.headers_mut().insert(
            "authorization",
            format!("Bearer {token}")
                .parse()
                .map_err(|_| "The relay token is not valid.".to_owned())?,
        );
        let mut cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
        cfg.max_message_size = Some(MAX_FRAME);
        cfg.max_frame_size = Some(MAX_FRAME);
        match tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(req, Some(cfg), false),
        )
        .await
        {
            Ok(Ok((ws, _))) => Ok(ws),
            // Never the error's text: it can carry the request.
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(r))) => Err(format!(
                "the hub refused the line (HTTP {})",
                r.status().as_u16()
            )),
            Ok(Err(_)) => Err("the hub could not be reached".into()),
            Err(_) => Err("the hub did not answer in time".into()),
        }
    }

    /// `run`, watched: if the loop ever ends — a panic or a fall-through that should not
    /// happen — it is started again after a backoff, with the reason logged, so a line can
    /// never stay down for good because its task died.
    pub async fn run_supervised(self: Arc<Self>) {
        let mut backoff = Duration::from_secs(1);
        loop {
            let c = self.clone();
            let joined = tokio::task::spawn(std::panic::AssertUnwindSafe(c.run())).await;
            match joined {
                Ok(()) => log::error!("relay: the line task ended unexpectedly; restarting it"),
                Err(e) if e.is_panic() => {
                    log::error!("relay: the line task panicked; restarting it: {e}")
                }
                // The task was cancelled with the app: nothing to restart.
                Err(_) => return,
            }
            // Until the loop proves otherwise the line is down, and nothing may wait on it.
            self.handle.fail_peers();
            self.handle.set_features(Vec::new());
            self.handle.set(LineState::Offline);
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    /// Keep the line up until the task is dropped.
    pub async fn run(self: Arc<Self>) {
        let mut backoff = Duration::from_secs(1);
        loop {
            let cfg = (self.config)();
            if !cfg.usable() {
                self.handle.set(LineState::Off);
                tokio::select! {
                    _ = self.reconfigured.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                }
                continue;
            }
            self.handle.set(LineState::Connecting);
            let mut connected = None;
            let mut refusal = String::new();
            for url in cfg.urls() {
                match Self::connect(&url, &cfg.token).await {
                    Ok(ws) => {
                        connected = Some(ws);
                        break;
                    }
                    Err(e) => {
                        log::info!("relay: {e}");
                        refusal = e;
                    }
                }
            }
            self.handle.set_refusal(&refusal);
            match connected {
                Some(ws) => {
                    backoff = Duration::from_secs(1);
                    // A new line: frames queued for an older one are stale from here on. It is
                    // counted before the line shows as up, so a frame sent for it is never taken
                    // for an old one.
                    self.handle.generation.fetch_add(1, Ordering::SeqCst);
                    self.handle.set(LineState::Online);
                    log::info!("relay: line up");
                    self.serve(ws).await;
                    self.handle.fail_peers();
                    self.handle.set_features(Vec::new());
                    log::info!("relay: line down");
                    self.handle.set(LineState::Offline);
                }
                None => self.handle.set(LineState::Offline),
            }
            tokio::select! {
                _ = self.reconfigured.notified() => backoff = Duration::from_secs(1),
                _ = tokio::time::sleep(backoff) => backoff = (backoff * 2).min(MAX_BACKOFF),
            }
        }
    }

    /// Serve one connection until it ends (or the configuration changes). Frames queued for an
    /// earlier line that only meant something on it (device frames, a working line) are dropped.
    pub async fn serve(&self, ws: Ws) {
        let (mut sink_ws, mut stream) = ws.split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let mut up_rx = self.up_rx.lock().await;
        let line = self.handle.this_line();
        // The hub enforces the household switches too, so it hears them before anything else.
        if sink_ws
            .send(Message::Text(self.sharing().frame().to_string().into()))
            .await
            .is_err()
        {
            return;
        }
        // The device announces itself after the switches, so the hub knows what is shared first.
        if let Some(d) = self.devices.get() {
            d.line_up();
        }
        if let Some(k) = self.knowledge.get() {
            k.line_up();
        }
        if let Some(i) = self.index.get() {
            i.line_up();
        }
        if let Some(l) = self.library.get() {
            l.line_up();
        }
        if let Some(v) = self.voice.get() {
            v.line_up();
        }
        // Answers sent lately may have been lost with the old line; the hub stores each once.
        for v in self.handle.voice_to_reoffer() {
            let _ = out_tx.send(v);
        }
        let silence_every = Duration::from_millis(self.silence_ms.load(Ordering::SeqCst));
        let silence = tokio::time::sleep(silence_every);
        tokio::pin!(silence);
        let mut keepalive = tokio::time::interval(Duration::from_millis(
            self.keepalive_ms.load(Ordering::SeqCst),
        ));
        keepalive.tick().await; // the interval's immediate first tick
        loop {
            tokio::select! {
                frame = stream.next() => {
                    silence.as_mut().reset(tokio::time::Instant::now() + silence_every);
                    match frame {
                        Some(Ok(Message::Text(t))) => self.on_frame(t.as_str(), &out_tx),
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                        Some(Ok(_)) => {} // pings are answered by the library
                    }
                }
                Some(v) = out_rx.recv() => {
                    if sink_ws.send(Message::Text(v.to_string().into())).await.is_err() { break; }
                }
                Some((for_line, v)) = up_rx.recv() => {
                    if for_line != ANY_LINE && for_line != line { continue; }
                    if sink_ws.send(Message::Text(v.to_string().into())).await.is_err() { break; }
                }
                // An idle line still has to reach the hub inside its silence window. A
                // WebSocket ping is not enough: a proxy in between may answer it itself and
                // never pass it on. The household switches are a frame the hub already
                // takes, and re-sending what it already has is harmless. Along with them goes
                // a question the hub always answers about the household: what matters for
                // liveness is not that a write left this side (a socket left half-open by a
                // sleep swallows writes that never reach anyone, and the app sits
                // "connected" to nothing) but that something came back down the line — this
                // probe's answer, or the hub's own ping. Only an arriving frame resets the
                // silence timer.
                _ = keepalive.tick() => {
                    let frame = self.sharing().frame();
                    if sink_ws.send(Message::Text(frame.to_string().into())).await.is_err() { break; }
                    let probe = json!({
                        "type": "peer",
                        "id": uuid::Uuid::new_v4().simple().to_string(),
                        "op": "people",
                        "args": {},
                    });
                    if sink_ws.send(Message::Text(probe.to_string().into())).await.is_err() { break; }
                }
                _ = &mut silence => break,
                _ = self.reconfigured.notified() => break,
            }
        }
        let _ = sink_ws.close().await;
        if let Some(d) = self.devices.get() {
            d.line_down();
        }
        if let Some(k) = self.knowledge.get() {
            k.line_down();
        }
        if let Some(i) = self.index.get() {
            i.line_down();
        }
        if let Some(l) = self.library.get() {
            l.line_down();
        }
    }

    fn on_frame(&self, text: &str, out: &mpsc::UnboundedSender<Value>) {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        match v.get("type").and_then(Value::as_str) {
            Some("welcome") => {
                // The hub names the speech server's health port when it runs that line; an
                // older hub sends nothing and clears the value, so this PC stops looking.
                let port = v
                    .get("speechPort")
                    .and_then(Value::as_u64)
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|p| *p != 0);
                self.speech_port
                    .store(port.map_or(0, u32::from), Ordering::SeqCst);
                // What the hub offers is kept for the whole app, not only for the search index:
                // an older hub names nothing, and the features it lacks stay off.
                let features: Vec<String> = v
                    .get("features")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|f| f.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                self.handle.set_features(features.clone());
                if let Some(i) = self.index.get() {
                    i.welcome(features);
                }
                // The hub says who this line acts as. A line set up with a token never went
                // through the pairing op, so this is where the home profile learns its person.
                let person = v.get("personId").and_then(|x| {
                    x.as_str()
                        .map(str::to_owned)
                        .or_else(|| x.as_i64().map(|i| i.to_string()))
                });
                if let (Some(p), Some(name), Some(f)) = (person, s("person"), self.home_link.get())
                {
                    if !p.trim().is_empty() {
                        f(&p, &name);
                    }
                }
            }
            Some("call") => {
                let (Some(id), Some(tool)) = (s("id"), s("tool")) else {
                    return;
                };
                let caller = s("client").unwrap_or_default();
                let args = v.get("args").cloned().unwrap_or(Value::Null);
                // The hub stamps a call that came from its Remote page; only then do the page's
                // own tools get through the gate.
                let remote = s("scope").as_deref() == Some("remote");
                let Ok(person) = self.frame_person(&v) else {
                    let _ = out.send(refusal(
                        &id,
                        "This PC has no profile linked for that person.".to_owned(),
                    ));
                    return;
                };
                let executor = self.executor.clone();
                let out = out.clone();
                tokio::spawn(async move {
                    let admitted = gate::check_caller(&tool, &caller).and_then(|()| {
                        if remote {
                            gate::admit_remote(&tool, &args)
                        } else {
                            gate::admit(&tool, &args)
                        }
                    });
                    let reply = match admitted {
                        Err(text) => refusal(&id, text),
                        Ok(admitted) => {
                            let tool = admitted.tool.clone();
                            answer(
                                &id,
                                executor
                                    .run(&caller, person.as_deref(), admitted)
                                    .await
                                    .map(|r| gate::for_outside(&tool, r)),
                            )
                        }
                    };
                    let _ = out.send(reply);
                });
            }
            Some("peer_call") => {
                let (Some(id), Some(op)) = (s("id"), s("op")) else {
                    return;
                };
                let person = s("person").unwrap_or_default();
                let args = v.get("args").cloned().unwrap_or(Value::Null);
                // Checked against the switches as they are now, not as the hub last heard them.
                let admitted = household::admit_peer(&op, &args, self.sharing());
                let executor = self.executor.clone();
                let out = out.clone();
                tokio::spawn(async move {
                    let reply = match admitted {
                        Err(text) => refusal(&id, text),
                        Ok(admitted) => answer(&id, executor.run_peer(&person, admitted).await),
                    };
                    let _ = out.send(reply);
                });
            }
            Some("peer_result") => {
                let Some(id) = s("id") else {
                    return;
                };
                let answer = if v.get("ok").and_then(Value::as_bool) == Some(true) {
                    Ok(v.get("result").cloned().unwrap_or(Value::Null))
                } else {
                    Err(s("error").unwrap_or_else(|| "The hub could not answer.".into()))
                };
                self.handle.resolve_peer(&id, answer);
            }
            // The hub's answers to the Telegram link requests, to a send or reaction in a group,
            // to a send, edit, pin or delete in a private chat, to uploading a file to someone's
            // phone and to choosing the PC for a channel; each carries back the id we sent.
            Some(
                "tg_link_result"
                | "tg_status_result"
                | "tg_unlink_result"
                | "tg_group_result"
                | "tg_message_result"
                | "telegram_file_result"
                | "route_pin_result",
            ) => {
                let Some(id) = s("id") else {
                    return;
                };
                let answer = if v.get("ok").and_then(Value::as_bool) == Some(true) {
                    Ok(v)
                } else {
                    Err(s("error").unwrap_or_else(|| "The hub could not answer.".into()))
                };
                self.handle.resolve_peer(&id, answer);
            }
            Some("telegram") => {
                let (Some(id), Some(text)) = (s("id"), s("text")) else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    log::info!("relay: a Telegram frame named a person this PC does not act for");
                    return;
                };
                let delivering = self.delivering.clone();
                let key = match &person {
                    Some(p) => format!("{p}/{id}"),
                    None => id.clone(),
                };
                if !delivering
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(key.clone())
                {
                    return;
                }
                let list = |key: &str| -> Vec<TelegramFile> {
                    v.get(key)
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|i| {
                                    let f = |k: &str| i.get(k).and_then(Value::as_str);
                                    Some(TelegramFile {
                                        name: f("name")?.to_owned(),
                                        media_type: f("mediaType")?.to_owned(),
                                        data: f("data")?.to_owned(),
                                    })
                                })
                                .take(MAX_FILES)
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let r_person = person.clone().unwrap_or_default();
                let msg = TelegramMessage {
                    id: id.clone(),
                    person,
                    text,
                    images: list("images"),
                    files: list("files"),
                    sent_at: v.get("sentAt").and_then(Value::as_i64).unwrap_or(0),
                    age_minutes: v.get("ageMinutes").and_then(Value::as_i64),
                    bot: s("bot"),
                    alerts: v
                        .get("alerts")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|i| {
                                    let f = |k: &str| i.get(k).and_then(Value::as_str);
                                    Some(SaidAlert {
                                        text: f("text")?.to_owned(),
                                        topic: f("topic").map(str::to_owned),
                                        picture: f("picture").map(str::to_owned),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                };
                let sink = self.sink.clone();
                let out = out.clone();
                tokio::spawn(async move {
                    let r = sink.deliver(msg).await;
                    delivering
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&key);
                    match r {
                        Ok(()) => {
                            let _ = out.send(named("telegram_ack", &r_person, json!({ "id": id })));
                        }
                        // Not acknowledged: the hub keeps it and sends it again on the next line.
                        Err(e) => log::warn!("relay: a Telegram message was not delivered: {e}"),
                    }
                });
            }
            Some("telegram_alert") => {
                let (Some(id), Some(level)) =
                    (s("id"), s("level").and_then(|l| AlertLevel::parse(&l)))
                else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    log::info!("relay: an alert named a person this PC does not act for");
                    return;
                };
                let r_person = person.clone().unwrap_or_default();
                let alert = TelegramAlert {
                    id: id.clone(),
                    person,
                    level,
                    text: s("text").unwrap_or_default(),
                    topic: s("topic"),
                    picture: s("picture"),
                    onto: s("onto"),
                    sent_at: v.get("sentAt").and_then(Value::as_i64).unwrap_or(0),
                    sent: v.get("sent").and_then(Value::as_bool) == Some(true),
                    message_id: v.get("messageId").and_then(Value::as_i64),
                    from: s("from"),
                    asked: s("asked"),
                };
                let sent = alert.sent;
                let sink = self.sink.clone();
                let out = out.clone();
                tokio::spawn(async move {
                    match sink.alert(alert).await {
                        Ok(()) if !sent => {
                            let _ = out.send(named(
                                "telegram_alert_ack",
                                &r_person,
                                json!({ "id": id }),
                            ));
                        }
                        Ok(()) => {}
                        // Not acknowledged: the bot sends it itself.
                        Err(e) => log::info!("relay: an alert was not kept: {e}"),
                    }
                });
            }
            Some("telegram_group") => {
                let (Some(id), Some(group_id), Some(message_id)) = (
                    s("id"),
                    s("groupId"),
                    v.get("messageId").and_then(Value::as_i64),
                ) else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    log::info!(
                        "relay: a Telegram group frame named a person this PC does not act for"
                    );
                    return;
                };
                let delivering = self.delivering.clone();
                let key = format!("group/{}/{id}", person.as_deref().unwrap_or(""));
                if !delivering
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(key.clone())
                {
                    return;
                }
                let str_of = |o: Option<&Value>, k: &str| {
                    o.and_then(|o| o.get(k))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                };
                let from = v.get("from");
                let reply = v.get("replyTo").filter(|r| r.is_object());
                let msg = GroupMessage {
                    id: id.clone(),
                    person: person.clone(),
                    group_id,
                    group_title: s("groupTitle").unwrap_or_default(),
                    message_id,
                    from: GroupSender {
                        id: from
                            .and_then(|f| f.get("id"))
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                        name: str_of(from, "name").unwrap_or_default(),
                        username: str_of(from, "username").filter(|u| !u.is_empty()),
                        person: str_of(from, "personId").filter(|p| !p.trim().is_empty()),
                    },
                    text: s("text").unwrap_or_default(),
                    sent_at: v.get("sentAt").and_then(Value::as_i64).unwrap_or(0),
                    age_minutes: v.get("ageMinutes").and_then(Value::as_i64),
                    mentioned: v.get("mentioned").and_then(Value::as_bool) == Some(true),
                    reply_to: reply.map(|r| GroupReply {
                        message_id: r.get("messageId").and_then(Value::as_i64).unwrap_or(0),
                        from: str_of(Some(r), "from").unwrap_or_default(),
                        text: str_of(Some(r), "text").unwrap_or_default(),
                    }),
                };
                let r_person = person.unwrap_or_default();
                let sink = self.sink.clone();
                let out = out.clone();
                tokio::spawn(async move {
                    let r = sink.deliver_group(msg).await;
                    delivering
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&key);
                    match r {
                        Ok(()) => {
                            let _ = out.send(named(
                                "telegram_group_ack",
                                &r_person,
                                json!({ "id": id }),
                            ));
                        }
                        // Not acknowledged: the hub sends it again a little later.
                        Err(e) => {
                            log::warn!("relay: a Telegram group message was not delivered: {e}")
                        }
                    }
                });
            }
            Some("service_down") => {
                let Some(service) = s("service") else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    log::info!(
                        "relay: a service_down frame named a person this PC does not act for"
                    );
                    return;
                };
                let outage = ServiceOutage {
                    person,
                    service: service.to_owned(),
                    since: s("since").unwrap_or_else(|| "a while".to_owned()),
                    detail: s("detail"),
                    // The port the hub's probe used, if it sends one (an older hub does not).
                    // A number that is not a usable port counts as none.
                    port: v
                        .get("port")
                        .and_then(Value::as_u64)
                        .and_then(|p| u16::try_from(p).ok())
                        .filter(|p| *p != 0),
                };
                let sink = self.sink.clone();
                tokio::spawn(async move {
                    sink.service_down(outage).await;
                });
            }
            Some("channel_take") => {
                let (Ok(person), Some(channel)) = (self.frame_person(&v), s("channel")) else {
                    return;
                };
                let sink = self.sink.clone();
                tokio::spawn(async move { sink.take_channel(person, channel).await });
            }
            Some("service_up") => {
                let Some(service) = s("service") else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    log::info!("relay: a service_up frame named a person this PC does not act for");
                    return;
                };
                let back = ServiceRecovered {
                    person,
                    service: service.to_owned(),
                    since: s("since"),
                    back: s("back").unwrap_or_else(|| "now".to_owned()),
                };
                let sink = self.sink.clone();
                tokio::spawn(async move {
                    sink.service_up(back).await;
                });
            }
            Some("voice") => {
                let (Some(id), Some(text)) = (s("id"), s("text")) else {
                    return;
                };
                // One line carries both voice lanes: the phone's screen, and the house's room
                // speakers. A turn marked for the speaker goes to its own sink and is answered
                // with the mark back, so a phone is never read an answer meant for a room.
                if s("lane").as_deref() == Some("speaker") {
                    self.take_speaker_turn(&v, id, text, out.clone());
                    return;
                }
                let Some(voice) = self.voice.get().cloned() else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    log::info!("relay: a voice frame named a person this PC does not act for");
                    return;
                };
                // The same dedupe as Telegram's, kept apart from it by a prefix.
                let r_person = person.clone().unwrap_or_default();
                let key = format!("voice/{r_person}/{id}");
                let delivering = self.delivering.clone();
                if !delivering
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(key.clone())
                {
                    return;
                }
                let turn = VoiceTurn {
                    id: id.clone(),
                    person,
                    mode: s("mode").unwrap_or_default(),
                    text,
                    source: s("source").unwrap_or_default(),
                    sent_at: v.get("sentAt").and_then(Value::as_i64).unwrap_or(0),
                    age_minutes: v.get("ageMinutes").and_then(Value::as_i64),
                    continues: s("continues"),
                    urgency: s("urgency"),
                };
                let out = out.clone();
                tokio::spawn(async move {
                    let r = voice.deliver(turn).await;
                    delivering
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&key);
                    match r {
                        Ok(()) => {
                            let _ = out.send(named("voice_ack", &r_person, json!({ "id": id })));
                        }
                        // Not acknowledged: the hub keeps it and sends it again.
                        Err(e) => log::warn!("relay: a voice turn was not delivered: {e}"),
                    }
                });
            }
            Some("speaker_record") => self.take_speaker_record(&v, out.clone()),
            Some("speaker_session_closed") => {
                let (Some(session), Some(speaker)) = (s("sessionId"), self.speaker.get().cloned())
                else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    log::info!(
                        "relay: a speaker_session_closed frame named a person this PC does not act for"
                    );
                    return;
                };
                tokio::spawn(async move { speaker.talk_closed(person, session).await });
            }
            Some("voice_stop") => {
                let (Some(turn), Some(voice)) = (s("turn"), self.voice.get().cloned()) else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    return;
                };
                tokio::spawn(async move { voice.stop(person, turn).await });
            }
            Some("voice_heard") => {
                let (Some(reports), Some(voice)) = (
                    v.get("reports").and_then(Value::as_array).cloned(),
                    self.voice.get().cloned(),
                ) else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    return;
                };
                tokio::spawn(async move { voice.heard(person, reports).await });
            }
            Some("voice_presence") => {
                if let Some(voice) = self.voice.get() {
                    let Ok(person) = self.frame_person(&v) else {
                        return;
                    };
                    voice.presence(
                        person,
                        v.get("live").and_then(Value::as_bool).unwrap_or(false),
                        s("mode").as_deref().unwrap_or("conversation"),
                    );
                }
            }
            Some("voice_fresh") => {
                let Some(voice) = self.voice.get().cloned() else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    return;
                };
                tokio::spawn(async move { voice.fresh(person).await });
            }
            Some("voice_ai") => {
                let Some(voice) = self.voice.get().cloned() else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    return;
                };
                let choice = ai_sync::HubChoice {
                    model: s("model"),
                    effort: s("effort"),
                    updated_at: v.get("updatedAt").and_then(Value::as_i64).unwrap_or(0),
                };
                tokio::spawn(async move { voice.ai_choice(person, choice).await });
            }
            Some("voice_es_events") => {
                let (Some(events), Some(voice)) = (
                    v.get("events").and_then(Value::as_array).cloned(),
                    self.voice.get().cloned(),
                ) else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    return;
                };
                tokio::spawn(async move { voice.es_events(person, events).await });
            }
            Some("voice_es_translate") => {
                let (Some(request), Some(text), Some(to), Some(voice)) =
                    (s("request"), s("text"), s("to"), self.voice.get().cloned())
                else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    return;
                };
                tokio::spawn(async move { voice.es_translate(person, request, text, to).await });
            }
            Some("devices" | "dev_call" | "dev_result" | "dev_push") => {
                if let Some(d) = self.devices.get() {
                    d.frame(v.clone());
                }
            }
            Some("kn_files" | "kn_put_result" | "kn_changed" | "person_result") => {
                if let Some(k) = self.knowledge.get() {
                    k.frame(v.clone());
                }
            }
            Some(
                "ix_state" | "ix_manifest_page" | "ix_put_result" | "ix_delete_result"
                | "ix_pending_list" | "ix_vectors_result" | "ix_embed" | "ix_trace",
            ) => {
                if let Some(i) = self.index.get() {
                    i.frame(v.clone());
                }
            }
            Some("lib_changed") => {
                if let Some(l) = self.library.get() {
                    l.frame(v.clone());
                }
            }
            Some("telegram_stop") => {
                let sink = self.sink.clone();
                let Ok(person) = self.frame_person(&v) else {
                    return;
                };
                tokio::spawn(async move { sink.stop(person).await });
            }
            Some("telegram_answer") => {
                let (Some(id), Some(index)) = (s("id"), v.get("index").and_then(Value::as_u64))
                else {
                    return;
                };
                let Ok(person) = self.frame_person(&v) else {
                    return;
                };
                let sink = self.sink.clone();
                tokio::spawn(async move { sink.answer(person, id, index as usize).await });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    const TOKEN: &str = "relay-test-token-0123456789abcdef";

    #[derive(Default)]
    struct Exec {
        ran: Mutex<Vec<(String, Option<String>, gate::Admitted)>>,
        peer: Mutex<Vec<(String, gate::Admitted)>>,
    }
    impl Executor for Exec {
        fn run_peer<'a>(
            &'a self,
            person: &'a str,
            call: gate::Admitted,
        ) -> BoxFut<'a, Result<Value, ToolFailure>> {
            self.peer.lock().unwrap().push((person.to_owned(), call));
            Box::pin(async { Ok(json!({ "chats": [] })) })
        }

        fn run<'a>(
            &'a self,
            caller: &'a str,
            person: Option<&'a str>,
            call: gate::Admitted,
        ) -> BoxFut<'a, Result<Value, ToolFailure>> {
            self.ran
                .lock()
                .unwrap()
                .push((caller.to_owned(), person.map(str::to_owned), call));
            Box::pin(async { Ok(json!({ "chats": [] })) })
        }
    }

    #[derive(Default)]
    struct Sink {
        got: Mutex<Vec<TelegramMessage>>,
        stops: Mutex<usize>,
        down: Mutex<Vec<ServiceOutage>>,
        up: Mutex<Vec<ServiceRecovered>>,
        refuse: bool,
        groups: Mutex<Vec<GroupMessage>>,
        refuse_groups: std::sync::atomic::AtomicBool,
    }
    impl TelegramSink for Sink {
        fn deliver_group<'a>(&'a self, msg: GroupMessage) -> BoxFut<'a, Result<(), String>> {
            self.groups.lock().unwrap().push(msg);
            let refuse = self.refuse_groups.load(Ordering::SeqCst);
            Box::pin(async move {
                if refuse {
                    Err("not yet".to_owned())
                } else {
                    Ok(())
                }
            })
        }
        fn deliver<'a>(&'a self, msg: TelegramMessage) -> BoxFut<'a, Result<(), String>> {
            self.got.lock().unwrap().push(msg);
            let r = if self.refuse {
                Err("no".to_owned())
            } else {
                Ok(())
            };
            Box::pin(async move { r })
        }
        fn stop<'a>(&'a self, _person: Option<String>) -> BoxFut<'a, ()> {
            *self.stops.lock().unwrap() += 1;
            Box::pin(async {})
        }
        fn answer<'a>(
            &'a self,
            _person: Option<String>,
            _id: String,
            _index: usize,
        ) -> BoxFut<'a, ()> {
            Box::pin(async {})
        }
        fn service_down<'a>(&'a self, outage: ServiceOutage) -> BoxFut<'a, ()> {
            self.down.lock().unwrap().push(outage);
            Box::pin(async {})
        }
        fn service_up<'a>(&'a self, back: ServiceRecovered) -> BoxFut<'a, ()> {
            self.up.lock().unwrap().push(back);
            Box::pin(async {})
        }
    }

    #[derive(Default)]
    struct Speaker {
        turns: Mutex<Vec<SpeakerTurn>>,
        records: Mutex<Vec<SpeakerRecord>>,
        refuse: std::sync::atomic::AtomicBool,
    }
    impl SpeakerSink for Speaker {
        fn deliver<'a>(&'a self, turn: SpeakerTurn) -> BoxFut<'a, Result<(), String>> {
            self.turns.lock().unwrap().push(turn);
            Box::pin(async { Ok(()) })
        }
        fn record<'a>(&'a self, rec: SpeakerRecord) -> BoxFut<'a, Result<(), String>> {
            self.records.lock().unwrap().push(rec);
            let refuse = self.refuse.load(Ordering::SeqCst);
            Box::pin(async move {
                if refuse {
                    Err("no".to_owned())
                } else {
                    Ok(())
                }
            })
        }
    }

    /// A selection to translate as the sink saw it: person, request, text, direction.
    type Ask = (Option<String>, String, String, String);

    #[derive(Default)]
    struct Voice {
        got: Mutex<Vec<VoiceTurn>>,
        stops: Mutex<Vec<(Option<String>, String)>>,
        heard: Mutex<Vec<Value>>,
        presence: Mutex<Vec<(Option<String>, bool, String)>>,
        fresh: Mutex<usize>,
        es_events: Mutex<Vec<(Option<String>, Vec<Value>)>>,
        es_asks: Mutex<Vec<Ask>>,
        ai: Mutex<Vec<(Option<String>, ai_sync::HubChoice)>>,
        line_ups: Mutex<usize>,
        refuse: std::sync::atomic::AtomicBool,
        hold: std::sync::atomic::AtomicBool,
        release: tokio::sync::Notify,
    }
    impl VoiceSink for Voice {
        fn deliver<'a>(&'a self, turn: VoiceTurn) -> BoxFut<'a, Result<(), String>> {
            self.got.lock().unwrap().push(turn);
            let hold = self.hold.load(Ordering::SeqCst);
            let refuse = self.refuse.load(Ordering::SeqCst);
            Box::pin(async move {
                if hold {
                    self.release.notified().await;
                }
                if refuse {
                    Err("no".to_owned())
                } else {
                    Ok(())
                }
            })
        }
        fn stop<'a>(&'a self, person: Option<String>, turn: String) -> BoxFut<'a, ()> {
            self.stops.lock().unwrap().push((person, turn));
            Box::pin(async {})
        }
        fn heard<'a>(&'a self, _person: Option<String>, reports: Vec<Value>) -> BoxFut<'a, ()> {
            self.heard.lock().unwrap().extend(reports);
            Box::pin(async {})
        }
        fn presence(&self, person: Option<String>, live: bool, mode: &str) {
            self.presence
                .lock()
                .unwrap()
                .push((person, live, mode.to_owned()));
        }
        fn fresh<'a>(&'a self, _person: Option<String>) -> BoxFut<'a, ()> {
            *self.fresh.lock().unwrap() += 1;
            Box::pin(async {})
        }
        fn es_events<'a>(&'a self, person: Option<String>, events: Vec<Value>) -> BoxFut<'a, ()> {
            self.es_events.lock().unwrap().push((person, events));
            Box::pin(async {})
        }
        fn es_translate<'a>(
            &'a self,
            person: Option<String>,
            request: String,
            text: String,
            to: String,
        ) -> BoxFut<'a, ()> {
            self.es_asks
                .lock()
                .unwrap()
                .push((person, request, text, to));
            Box::pin(async {})
        }
        fn ai_choice<'a>(
            &'a self,
            person: Option<String>,
            choice: ai_sync::HubChoice,
        ) -> BoxFut<'a, ()> {
            self.ai.lock().unwrap().push((person, choice));
            Box::pin(async {})
        }
        fn line_up(&self) {
            *self.line_ups.lock().unwrap() += 1;
        }
    }

    #[allow(clippy::result_large_err)] // the handshake callback's error type is the library's
    /// A one-connection fake hub. Returns its URL, the Authorization header it saw, and the
    /// accepted socket.
    async fn fake_hub() -> (
        String,
        tokio::task::JoinHandle<(
            Option<String>,
            tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        )>,
    ) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/relay", l.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let seen = Arc::new(Mutex::new(None));
            let seen2 = seen.clone();
            let ws =
                tokio_tungstenite::accept_hdr_async(s, move |req: &Request, resp: Response| {
                    *seen2.lock().unwrap() = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    Ok(resp)
                })
                .await
                .unwrap();
            let auth = seen.lock().unwrap().clone();
            (auth, ws)
        });
        (url, task)
    }

    async fn next(ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) -> Value {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(5), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let Message::Text(t) = m {
                return serde_json::from_str(t.as_str()).unwrap();
            }
        }
    }

    fn client(urls: (&str, &str), exec: Arc<Exec>, sink: Arc<Sink>) -> Arc<Client> {
        let cfg = RelayConfig {
            lan_url: urls.0.to_owned(),
            fallback_url: urls.1.to_owned(),
            token: TOKEN.to_owned(),
            ..Default::default()
        };
        Client::new(Arc::new(move || cfg.clone()), exec, sink)
    }

    #[tokio::test]
    async fn the_line_authenticates_gates_calls_and_acknowledges_telegram() {
        let (url, hub) = fake_hub().await;
        // The LAN address is dead: the fallback is used.
        let dead = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let a = l.local_addr().unwrap();
            drop(l);
            format!("ws://{a}/relay")
        };
        let exec = Arc::new(Exec::default());
        let sink = Arc::new(Sink::default());
        let c = client((&dead, &url), exec.clone(), sink.clone());
        let task = tokio::spawn(c.clone().run());
        let (auth, mut ws) = hub.await.unwrap();
        assert_eq!(auth.as_deref(), Some(format!("Bearer {TOKEN}").as_str()));
        // The household switches come first, all off by default.
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "sharing", "chats": false, "transcripts": false, "messages": false})
        );

        // A denied tool is refused by the PC's gate and never runs.
        ws.send(Message::Text(
            json!({"type": "call", "id": "1", "client": "remote",
            "tool": "app_update_settings", "args": {}})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let r = next(&mut ws).await;
        assert_eq!(
            (r["id"].as_str(), r["ok"].as_bool(), r["changed"].as_str()),
            (Some("1"), Some(false), Some("no"))
        );
        assert!(r["error"]
            .as_str()
            .unwrap()
            .contains("not available to callers outside Helm"));
        // A refused argument too.
        ws.send(Message::Text(
            json!({"type": "call", "id": "2", "client": "remote",
            "tool": "app_read_chat", "args": {"chatId": "c", "includeTools": true}})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        assert_eq!(next(&mut ws).await["changed"], "no");
        assert!(exec.ran.lock().unwrap().is_empty(), "nothing ran");
        // An allowed one runs, attributed to the hub's client name.
        ws.send(Message::Text(
            json!({"type": "call", "id": "3", "client": "remote",
            "tool": "app_list_chats", "args": {"query": "x"}})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let r = next(&mut ws).await;
        assert_eq!(r["ok"], true);
        assert_eq!(exec.ran.lock().unwrap()[0].0, "remote");

        // The Remote page's own tools: refused without the hub's scope stamp (or with another),
        // let through with it. (id, scope stamp, the call runs)
        for (id, scope, runs) in [
            ("4", None, false),
            ("5", Some("telegram"), false),
            ("6", Some("remote"), true),
        ] {
            let mut call = json!({"type": "call", "id": id, "client": "phone",
                "tool": "app_list_waiting", "args": {}});
            if let Some(scope) = scope {
                call["scope"] = json!(scope);
            }
            ws.send(Message::Text(call.to_string().into()))
                .await
                .unwrap();
            let r = next(&mut ws).await;
            assert_eq!(r["ok"].as_bool(), Some(runs), "{id}: {r}");
            if !runs {
                assert!(r["error"]
                    .as_str()
                    .unwrap()
                    .contains("only available from the hub's Remote page"));
            }
        }
        {
            let ran = exec.ran.lock().unwrap();
            assert_eq!(ran.len(), 2, "only the stamped call ran");
            assert!(ran[1].2.remote && ran[1].2.tool == "app_list_waiting");
        }

        // Telegram: delivered, then acknowledged.
        ws.send(Message::Text(
            json!({"type": "telegram", "id": "m1", "text": "hi",
            "sentAt": 5, "ageMinutes": 3, "bot": "b"})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let ack = next(&mut ws).await;
        assert_eq!(ack, json!({"type": "telegram_ack", "id": "m1"}));
        assert_eq!(sink.got.lock().unwrap()[0].age_minutes, Some(3));
        // A message with files far larger than any other frame still arrives, files and all (50 MB
        // of them as base64, the most the hub sends).
        let big = "A".repeat(1_000_000);
        let pdf = "B".repeat(50 * 1024 * 1024 / 3 * 4);
        ws.send(Message::Text(
            json!({"type": "telegram", "id": "m2", "text": "look",
            "images": [{"name": "photo.jpg", "mediaType": "image/jpeg", "data": big}],
            "files": [{"name": "report.pdf", "mediaType": "application/pdf", "data": pdf}]})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "telegram_ack", "id": "m2"})
        );
        let got = sink.got.lock().unwrap()[1].images.clone();
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].media_type.as_str(), got[0].data.len()),
            ("image/jpeg", 1_000_000)
        );
        let files = sink.got.lock().unwrap()[1].files.clone();
        assert_eq!(
            files
                .iter()
                .map(|f| (f.name.as_str(), f.data.len()))
                .collect::<Vec<_>>(),
            [("report.pdf", pdf.len())]
        );
        assert!(
            !format!("{got:?}").contains("AAAA"),
            "a picture never prints"
        );
        // The hub's own outage reports reach the sink, and the line gets no answer back. An older
        // hub names no port; a newer one names the port its probe used — and a value that cannot
        // be a real port arrives as no port at all, so the PC knows to skip its own local check.
        for frame in [
            json!({"type": "service_down", "service": "stt", "since": "09:12",
                   "detail": "its health address does not answer"}),
            json!({"type": "service_down", "service": "stt", "since": "09:14", "port": 1079}),
            json!({"type": "service_down", "service": "stt", "since": "09:15", "port": 70000}),
        ] {
            ws.send(Message::Text(frame.to_string().into()))
                .await
                .unwrap();
        }
        for _ in 0..100 {
            if sink.down.lock().unwrap().len() >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The frames arrive as separate spawned deliveries; their order is the hub's, asserted
        // after sorting out any scheduling jitter.
        let mut got = sink.down.lock().unwrap().clone();
        got.sort_by(|a, b| a.since.cmp(&b.since));
        assert_eq!(
            &got,
            &[
                ServiceOutage {
                    person: None,
                    service: "stt".into(),
                    since: "09:12".into(),
                    detail: Some("its health address does not answer".into()),
                    port: None,
                },
                ServiceOutage {
                    person: None,
                    service: "stt".into(),
                    since: "09:14".into(),
                    detail: None,
                    port: Some(1079),
                },
                ServiceOutage {
                    person: None,
                    service: "stt".into(),
                    since: "09:15".into(),
                    detail: None,
                    port: None,
                },
            ]
        );
        // And its recovery report, so the PC can close the alert.
        ws.send(Message::Text(
            json!({"type": "service_up", "service": "stt", "since": "09:12", "back": "10:05"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        for _ in 0..100 {
            if !sink.up.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            &*sink.up.lock().unwrap(),
            &[ServiceRecovered {
                person: None,
                service: "stt".into(),
                since: Some("09:12".into()),
                back: "10:05".into(),
            }]
        );
        ws.send(Message::Text(
            json!({"type": "telegram_stop"}).to_string().into(),
        ))
        .await
        .unwrap();
        // Status goes up the line.
        c.handle().telegram_status("", "Running tests");
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "telegram_status", "text": "Running tests"})
        );
        for _ in 0..100 {
            if *sink.stops.lock().unwrap() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(*sink.stops.lock().unwrap(), 1);

        // The PC acts for its linked people: a frame naming one is answered for them, a frame
        // naming anyone else never reaches Helm, and a call for them is refused.
        c.set_person_check(std::sync::Arc::new(|p: &str| p == "7"));
        ws.send(Message::Text(
            json!({"type": "telegram", "id": "m9", "text": "for Sam", "personId": "7",
                   "sentAt": 5})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "telegram_ack", "id": "m9", "personId": "7"})
        );
        assert_eq!(
            sink.got.lock().unwrap().last().unwrap().person.as_deref(),
            Some("7")
        );
        ws.send(Message::Text(
            json!({"type": "telegram", "id": "m10", "text": "for nobody", "personId": "9",
                   "sentAt": 5})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        ws.send(Message::Text(
            json!({"type": "call", "id": "c9", "client": "x", "tool": "app_list_chats",
                   "args": {}, "personId": "9"})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let refusal = next(&mut ws).await;
        assert_eq!(refusal["id"], "c9");
        assert!(
            refusal["error"]
                .as_str()
                .unwrap_or_default()
                .contains("no profile linked"),
            "{refusal}"
        );
        // Nothing from either unknown-person frame reached Helm.
        assert_eq!(
            sink.got
                .lock()
                .unwrap()
                .iter()
                .filter(|m| m.id == "m10")
                .count(),
            0
        );
        {
            let ran = exec.ran.lock().unwrap();
            assert!(!ran
                .iter()
                .any(|(_, _, c)| c.tool == "app_list_chats" && c.args.get("x").is_some()));
        }
        // The welcome names the person this line acts as; the home link hears it, number
        // form included.
        let home = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let hl = home.clone();
        c.set_home_link(std::sync::Arc::new(move |p: &str, n: &str| {
            hl.lock().unwrap().push((p.to_owned(), n.to_owned()));
        }));
        ws.send(Message::Text(
            json!({
                "type": "welcome",
                "version": 2,
                "personId": 3,
                "person": "Pat",
                "speechPort": 18950
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        for _ in 0..100 {
            if !home.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            *home.lock().unwrap(),
            vec![("3".to_owned(), "Pat".to_owned())]
        );
        assert_eq!(c.handle().state(), LineState::Online);
        // The welcome also names the speech server's health port for this PC to check.
        assert_eq!(c.speech_port(), Some(18950));
        task.abort();
    }

    #[tokio::test]
    async fn the_household_is_told_the_switches_asks_through_the_hub_and_answers_within_them() {
        let (url, hub) = fake_hub().await;
        let exec = Arc::new(Exec::default());
        let c = client((&url, ""), exec.clone(), Arc::new(Sink::default()));
        c.restore_sharing(Sharing {
            chats: true,
            transcripts: true,
            messages: false,
        });
        let task = tokio::spawn(c.clone().run());
        let (_, mut ws) = hub.await.unwrap();
        let send = |v: Value| Message::Text(v.to_string().into());

        // The switches are the first thing the hub hears.
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "sharing", "chats": true, "transcripts": true, "messages": false})
        );

        // A household call inside the switches runs as the asking person; one outside is refused
        // here, whatever the hub thinks, and runs nothing.
        ws.send(send(
            json!({"type": "peer_call", "id": "p1", "person": "Pat", "op": "list_chats",
                            "args": {"limit": 3}}),
        ))
        .await
        .unwrap();
        let r = next(&mut ws).await;
        assert_eq!(
            (r["id"].as_str(), r["ok"].as_bool()),
            (Some("p1"), Some(true))
        );
        ws.send(send(
            json!({"type": "peer_call", "id": "p2", "person": "Pat", "op": "send_message",
                            "args": {"chatId": "c", "message": "hi"}}),
        ))
        .await
        .unwrap();
        let r = next(&mut ws).await;
        assert_eq!(
            (r["ok"].as_bool(), r["changed"].as_str()),
            (Some(false), Some("no"))
        );
        assert!(r["error"].as_str().unwrap().contains("message their chats"));
        assert_eq!(exec.peer.lock().unwrap().len(), 1);
        assert_eq!(exec.peer.lock().unwrap()[0].0, "Pat");
        assert_eq!(exec.peer.lock().unwrap()[0].1.tool, "app_list_chats");
        assert!(exec.ran.lock().unwrap().is_empty(), "not an outside call");

        // Turning a switch on tells the hub at once and lets the call through.
        c.set_sharing(Sharing {
            chats: true,
            transcripts: true,
            messages: true,
        });
        assert_eq!(next(&mut ws).await["messages"], true);
        ws.send(send(
            json!({"type": "peer_call", "id": "p3", "person": "Pat", "op": "send_message",
                            "args": {"chatId": "c", "message": "hi"}}),
        ))
        .await
        .unwrap();
        assert_eq!(next(&mut ws).await["ok"], true);
        assert_eq!(exec.peer.lock().unwrap()[1].1.args["mode"], "steer");

        // Asking the hub: the answer, or the hub's refusal, comes back to the asker.
        let h = c.handle();
        let ask = tokio::spawn(async move { h.peer("people", json!({})).await });
        let req = next(&mut ws).await;
        assert_eq!(
            (req["type"].as_str(), req["op"].as_str()),
            (Some("peer"), Some("people"))
        );
        ws.send(send(
            json!({"type": "peer_result", "id": req["id"], "ok": true,
                            "result": {"people": []}}),
        ))
        .await
        .unwrap();
        assert_eq!(ask.await.unwrap(), Ok(json!({"people": []})));
        let h = c.handle();
        let ask = tokio::spawn(async move { h.peer("list_chats", json!({"personId": "x"})).await });
        let req = next(&mut ws).await;
        ws.send(send(
            json!({"type": "peer_result", "id": req["id"], "ok": false,
                            "error": "They are offline."}),
        ))
        .await
        .unwrap();
        assert_eq!(ask.await.unwrap(), Err("They are offline.".to_owned()));

        // A request still waiting when the line drops fails at once.
        let h = c.handle();
        let ask = tokio::spawn(async move { h.peer("people", json!({})).await });
        next(&mut ws).await;
        drop(ws);
        assert!(ask.await.unwrap().is_err());
        // And with no line there is nothing to ask.
        for _ in 0..200 {
            if c.handle().state() != LineState::Online {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(c.handle().peer("people", json!({})).await.is_err());
        task.abort();
    }

    #[tokio::test]
    async fn the_hub_answers_the_telegram_link_requests_and_a_route_pin_goes_up_at_once() {
        let (url, hub) = fake_hub().await;
        let c = client(
            (&url, ""),
            Arc::new(Exec::default()),
            Arc::new(Sink::default()),
        );
        let task = tokio::spawn(c.clone().run());
        let (_, mut ws) = hub.await.unwrap();
        let send = |v: Value| Message::Text(v.to_string().into());
        next(&mut ws).await; // the switches are the first thing the hub hears

        // Asking about the account: the frame goes up with an id, and the answer that carries
        // that id comes back to the asker as the hub sent it.
        let h = c.handle();
        let ask = tokio::spawn(async move {
            h.request(json!({ "type": "tg_status", "personId": "person-p" }))
                .await
        });
        let req = next(&mut ws).await;
        assert_eq!(
            (req["type"].as_str(), req["personId"].as_str()),
            (Some("tg_status"), Some("person-p"))
        );
        ws.send(send(
            json!({"type": "tg_status_result", "id": req["id"], "ok": true, "linked": true, "handle": "@demo_bot"}),
        ))
        .await
        .unwrap();
        let a = ask.await.unwrap().unwrap();
        assert_eq!(
            (a["linked"].as_bool(), a["handle"].as_str()),
            (Some(true), Some("@demo_bot"))
        );

        // The hub's own refusal comes back as its words, not as a timeout.
        let h = c.handle();
        let ask = tokio::spawn(async move {
            h.request(json!({ "type": "tg_link", "personId": "person-p" }))
                .await
        });
        let req = next(&mut ws).await;
        assert_eq!(req["type"].as_str(), Some("tg_link"));
        ws.send(send(
            json!({"type": "tg_link_result", "id": req["id"], "ok": false, "error": "That account already has a link."}),
        ))
        .await
        .unwrap();
        assert_eq!(
            ask.await.unwrap(),
            Err("That account already has a link.".to_owned())
        );

        // An upload to a phone: `request_with` waits its caller's wait, and the answer carrying
        // the id resolves it — with the hub's own words when it refused.
        let h = c.handle();
        let ask = tokio::spawn(async move {
            h.request_with(
                json!({"type": "tg_file", "personId": "person-p", "kind": "document",
                       "name": "a.bin", "mediaType": "", "data": "aGk=", "caption": ""}),
                Duration::from_secs(5),
            )
            .await
        });
        let req = next(&mut ws).await;
        assert_eq!(req["type"], "tg_file");
        ws.send(send(
            json!({"type": "telegram_file_result", "id": req["id"], "ok": false,
                   "error": "Telegram refused the upload."}),
        ))
        .await
        .unwrap();
        assert_eq!(
            ask.await.unwrap(),
            Err("Telegram refused the upload.".to_owned())
        );

        // A hub that stays quiet ends the wait with its own sentence.
        let h = c.handle();
        let ask = tokio::spawn(async move {
            h.request_with(
                json!({"type": "tg_file", "kind": "photo", "name": "p.png"}),
                Duration::from_millis(300),
            )
            .await
        });
        next(&mut ws).await;
        assert_eq!(
            ask.await.unwrap(),
            Err("The hub did not answer in time.".to_owned())
        );

        // A hub whose welcome names `tg_message` sends and edits on a phone: a send goes up as
        // one frame and its answer carries Telegram's number for the new message; a refused
        // edit comes back in the hub's words.
        assert!(!c.handle().has_feature(FEATURE_TG_MESSAGE));
        ws.send(send(
            json!({"type": "welcome", "features": ["ix", FEATURE_TG_MESSAGE, FEATURE_HTML]}),
        ))
        .await
        .unwrap();
        let h = c.handle();
        let ask = tokio::spawn(async move {
            h.tg_message(
                "person-p",
                TgMessageOp::Send {
                    text: "The plants are watered.",
                    reply_to: Some(812),
                    silent: false,
                },
            )
            .await
        });
        let req = next(&mut ws).await;
        assert_eq!(
            req,
            json!({"type": "tg_message", "id": req["id"], "personId": "person-p", "op": "send",
                   "text": "The plants are watered.", "replyTo": 812, "silent": false})
        );
        ws.send(send(
            json!({"type": "tg_message_result", "id": req["id"], "ok": true, "messageId": 815}),
        ))
        .await
        .unwrap();
        assert_eq!(ask.await.unwrap(), Ok(Some(815)));
        assert!(c.handle().has_feature(FEATURE_TG_MESSAGE) && c.handle().has_feature(FEATURE_HTML));
        let h = c.handle();
        let ask = tokio::spawn(async move {
            h.tg_message(
                "",
                TgMessageOp::Edit {
                    message_id: 815,
                    text: "All the plants are watered.",
                },
            )
            .await
        });
        let req = next(&mut ws).await;
        assert_eq!(
            req,
            json!({"type": "tg_message", "id": req["id"], "op": "edit", "messageId": 815,
                   "text": "All the plants are watered."})
        );
        ws.send(send(
            json!({"type": "tg_message_result", "id": req["id"], "ok": false,
                   "error": "message to edit not found"}),
        ))
        .await
        .unwrap();
        assert_eq!(
            ask.await.unwrap(),
            Err("message to edit not found".to_owned())
        );

        // "Use this PC": the pin is fire and forget, and it names the person and the channel.
        assert!(c.handle().route_pin("person-p", "telegram"));
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "route_pin", "personId": "person-p", "channel": "telegram"})
        );

        // The features belong to that line: once it drops, nothing counts on them.
        drop(ws);
        let forgotten = async {
            while c.handle().has_feature(FEATURE_TG_MESSAGE) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), forgotten)
            .await
            .expect("the features are forgotten when the line drops");
        task.abort();
    }

    /// A group message reaches the sink whole and is acknowledged on its person's behalf only
    /// once the sink took it; the hub's answer to a send in a group resolves the request that
    /// asked, with its words when it refused.
    #[tokio::test]
    async fn a_group_message_is_acknowledged_once_delivered_and_a_group_send_is_answered() {
        let (url, hub) = fake_hub().await;
        let sink = Arc::new(Sink::default());
        sink.refuse_groups.store(true, Ordering::SeqCst);
        let c = client((&url, ""), Arc::new(Exec::default()), sink.clone());
        let task = tokio::spawn(c.clone().run());
        let (_, mut ws) = hub.await.unwrap();
        let send = |v: Value| Message::Text(v.to_string().into());
        assert_eq!(next(&mut ws).await["type"], "sharing");
        let frame = json!({"type": "telegram_group", "id": "g1", "personId": "person-p",
            "groupId": "-1001", "groupTitle": "Team", "messageId": 77,
            "from": {"id": 42, "name": "Sam Lee", "username": null, "personId": "person-s"},
            "text": "@demo_bot hello", "sentAt": 5, "ageMinutes": null, "mentioned": true,
            "replyTo": {"messageId": 70, "from": "Ana", "text": "earlier"}});
        // Refused by the sink: nothing goes up, so the hub keeps it.
        ws.send(send(frame.clone())).await.unwrap();
        for _ in 0..100 {
            if !sink.groups.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        c.handle().telegram_final("", "marker");
        assert_eq!(next(&mut ws).await["type"], "telegram_final");
        // Taken: acknowledged once, naming the person.
        sink.refuse_groups.store(false, Ordering::SeqCst);
        ws.send(send(frame)).await.unwrap();
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "telegram_group_ack", "id": "g1", "personId": "person-p"})
        );
        let got = sink.groups.lock().unwrap().last().cloned().unwrap();
        assert_eq!(
            (got.group_id.as_str(), got.message_id, got.mentioned),
            ("-1001", 77, true)
        );
        assert_eq!(
            (
                got.from.name.as_str(),
                got.from.username.as_deref(),
                got.from.person.as_deref()
            ),
            ("Sam Lee", None, Some("person-s"))
        );
        assert_eq!(
            got.reply_to,
            Some(GroupReply {
                message_id: 70,
                from: "Ana".into(),
                text: "earlier".into()
            })
        );
        // A send in the group: the answer carrying the request's id resolves it.
        for (ok, want) in [
            (true, Ok(Some(901))),
            (
                false,
                Err("This group is not listed on the hub.".to_owned()),
            ),
        ] {
            let h = c.handle();
            let ask = tokio::spawn(async move {
                h.request(
                    json!({"type": "tg_group", "op": "send", "personId": "person-p",
                    "groupId": "-1001", "text": "hi"}),
                )
                .await
            });
            let req = next(&mut ws).await;
            assert_eq!(req["type"], "tg_group");
            let answer = if ok {
                json!({"type": "tg_group_result", "id": req["id"], "ok": true, "messageId": 901})
            } else {
                json!({"type": "tg_group_result", "id": req["id"], "ok": false,
                       "error": "This group is not listed on the hub."})
            };
            ws.send(send(answer)).await.unwrap();
            let got = ask.await.unwrap().map(|v| v["messageId"].as_i64());
            assert_eq!(got, want);
        }
        task.abort();
    }

    #[tokio::test]
    async fn an_undelivered_telegram_message_is_not_acknowledged() {
        let (url, hub) = fake_hub().await;
        let sink = Arc::new(Sink {
            refuse: true,
            ..Default::default()
        });
        let c = client((&url, ""), Arc::new(Exec::default()), sink.clone());
        let task = tokio::spawn(c.clone().run());
        let (_, mut ws) = hub.await.unwrap();
        assert_eq!(next(&mut ws).await["type"], "sharing");
        ws.send(Message::Text(
            json!({"type": "telegram", "id": "m1", "text": "hi"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        // Let the delivery attempt finish before the marker goes up.
        for _ in 0..100 {
            if !sink.got.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        c.handle().telegram_final("", "marker");
        // The next frame up is the marker, not an ack.
        assert_eq!(next(&mut ws).await["type"], "telegram_final");
        assert_eq!(sink.got.lock().unwrap().len(), 1);
        task.abort();
    }

    /// A speaker turn carries what was said before it, whether it was handed over and which lane
    /// it asked for; a speaker record reaches the sink whole and is acknowledged once stored (on
    /// the speaker lane), never when the sink refuses it, and never twice at once.
    #[tokio::test]
    async fn speaker_turns_and_records_reach_their_sink_and_are_acknowledged_once_stored() {
        let (url, hub) = fake_hub().await;
        let speaker = Arc::new(Speaker::default());
        let c = client(
            (&url, ""),
            Arc::new(Exec::default()),
            Arc::new(Sink::default()),
        );
        c.attach_speaker(speaker.clone());
        let task = tokio::spawn(c.clone().run());
        let (_, mut ws) = hub.await.unwrap();
        assert_eq!(next(&mut ws).await["type"], "sharing");
        let send = |v: Value| Message::Text(v.to_string().into());

        ws.send(send(json!({
            "type": "voice", "lane": "speaker", "id": "t1", "text": "and the bedroom",
            "session": "s-1", "room": "kitchen", "context": "Lamp on. Done.",
            "origin": "escalation", "urgency": "deep", "sentAt": 5
        })))
        .await
        .unwrap();
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_ack", "id": "t1", "lane": "speaker"})
        );
        // A plain turn has neither.
        ws.send(send(json!({
            "type": "voice", "lane": "speaker", "id": "t2", "text": "hello", "session": "s-1"
        })))
        .await
        .unwrap();
        assert_eq!(next(&mut ws).await["id"], "t2");
        {
            let turns = speaker.turns.lock().unwrap();
            assert_eq!(
                (
                    turns[0].context.as_deref(),
                    turns[0].escalated,
                    turns[0].urgency.as_deref()
                ),
                (Some("Lamp on. Done."), true, Some("deep"))
            );
            // The second turn carried none of the three.
            assert_eq!(
                (
                    turns[1].context.as_deref(),
                    turns[1].escalated,
                    turns[1].urgency.as_deref()
                ),
                (None, false, None)
            );
        }

        let record = json!({
            "type": "speaker_record", "lane": "speaker", "id": "r1", "session": "s-1",
            "device": "desk", "room": "kitchen", "startedAt": 7, "text": "Lamp on.",
            "answer": "Done.", "kind": "escalated",
            "toolCalls": [{"name": "light_on", "summary": "lamp", "ok": false}, {"summary": "no name"}],
            "leftover": ["buy a bulb", "  "], "model": "small"
        });
        // Refused: nothing is acknowledged, so the hub keeps it; taken on the next try.
        speaker.refuse.store(true, Ordering::SeqCst);
        ws.send(send(record.clone())).await.unwrap();
        for _ in 0..200 {
            if !speaker.records.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        speaker.refuse.store(false, Ordering::SeqCst);
        ws.send(send(record)).await.unwrap();
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_ack", "id": "r1", "lane": "speaker"})
        );
        let got = speaker.records.lock().unwrap()[1].clone();
        assert_eq!(
            got,
            SpeakerRecord {
                id: "r1".into(),
                device: Some("desk".into()),
                room: Some("kitchen".into()),
                area: None,
                session: "s-1".into(),
                started_at: 7,
                text: "Lamp on.".into(),
                answer: "Done.".into(),
                kind: "escalated".into(),
                tools: vec![RecordedTool {
                    name: "light_on".into(),
                    summary: "lamp".into(),
                    ok: false
                }],
                leftover: vec!["buy a bulb".into()],
                model: Some("small".into()),
                person: None,
            }
        );
        // A record with no talk or no words is not for a chat: dropped, never acknowledged.
        for bad in [
            json!({"type": "speaker_record", "lane": "speaker", "id": "r2", "text": "x"}),
            json!({"type": "speaker_record", "lane": "speaker", "id": "r3", "session": "s-1"}),
        ] {
            ws.send(send(bad)).await.unwrap();
        }
        c.handle().telegram_final("", "marker");
        assert_eq!(next(&mut ws).await["type"], "telegram_final");
        assert_eq!(speaker.records.lock().unwrap().len(), 2);
        task.abort();
    }

    #[tokio::test]
    async fn voice_turns_are_acknowledged_once_delivered_and_the_rest_reach_the_sink() {
        let (url, hub) = fake_hub().await;
        let voice = Arc::new(Voice::default());
        let c = client(
            (&url, ""),
            Arc::new(Exec::default()),
            Arc::new(Sink::default()),
        );
        c.attach_voice(voice.clone());
        let task = tokio::spawn(c.clone().run());
        let (_, mut ws) = hub.await.unwrap();
        assert_eq!(next(&mut ws).await["type"], "sharing");
        let send = |v: Value| Message::Text(v.to_string().into());
        let wait = |n: usize| {
            let voice = voice.clone();
            async move {
                for _ in 0..200 {
                    if voice.got.lock().unwrap().len() >= n {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                panic!("the sink never saw {n} turns");
            }
        };

        // Delivered, then acknowledged; every field arrives as sent.
        ws.send(send(
            json!({"type": "voice", "id": "t1", "mode": "chat", "text": "hello", "source": "typed",
                   "sentAt": 5, "ageMinutes": 3, "continues": "t0"}),
        ))
        .await
        .unwrap();
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_ack", "id": "t1"})
        );
        // The hub said no lane for this one: it reaches the sink as `None`, meaning deep.
        assert_eq!(
            voice.got.lock().unwrap()[0],
            VoiceTurn {
                id: "t1".into(),
                mode: "chat".into(),
                text: "hello".into(),
                person: None,
                source: "typed".into(),
                sent_at: 5,
                age_minutes: Some(3),
                continues: Some("t0".into()),
                urgency: None,
            }
        );

        // Not taken: no acknowledgement, and the hub's resend is tried again and then answered.
        // This frame asks for the quick lane, which reaches the sink unchanged.
        voice.refuse.store(true, Ordering::SeqCst);
        let again = json!({
            "type": "voice", "id": "t2", "mode": "conversation",
            "text": "x", "urgency": "quick"
        });
        ws.send(send(again.clone())).await.unwrap();
        wait(2).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        voice.refuse.store(false, Ordering::SeqCst);
        ws.send(send(again)).await.unwrap();
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_ack", "id": "t2"})
        );
        assert_eq!(voice.got.lock().unwrap().len(), 3);
        assert_eq!(
            voice.got.lock().unwrap()[1].urgency.as_deref(),
            Some("quick")
        );

        // A resend that arrives while the first is still being delivered is dropped.
        voice.hold.store(true, Ordering::SeqCst);
        let slow = json!({"type": "voice", "id": "t3", "mode": "conversation", "text": "y"});
        ws.send(send(slow.clone())).await.unwrap();
        wait(4).await;
        ws.send(send(slow)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(voice.got.lock().unwrap().len(), 4);
        voice.release.notify_one();
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_ack", "id": "t3"})
        );

        // The rest reach the sink and are never answered.
        for f in [
            json!({"type": "voice_stop", "turn": "t3"}),
            json!({"type": "voice_heard", "reports": [{"reply": "r1", "state": "all", "at": 1}]}),
            json!({"type": "voice_presence", "live": true, "mode": "chat"}),
            json!({"type": "voice_fresh"}),
            json!({"type": "voice_es_events", "personId": "7", "events": [{"id": "r1", "taps": ["casa"]}]}),
            json!({"type": "voice_es_translate", "personId": "7", "request": "q1", "text": "la casa", "to": "en"}),
            json!({"type": "voice_ai", "personId": "7", "model": "m1", "effort": null, "updatedAt": 42}),
            json!({"type": "voice_ai", "updatedAt": 0}),
            // Without their fields these are dropped.
            json!({"type": "voice_es_events", "personId": "7"}),
            json!({"type": "voice_es_translate", "request": "q2", "text": "casa"}),
        ] {
            ws.send(send(f)).await.unwrap();
        }
        for _ in 0..200 {
            if *voice.fresh.lock().unwrap() == 1
                && !voice.heard.lock().unwrap().is_empty()
                && !voice.es_asks.lock().unwrap().is_empty()
                && !voice.es_events.lock().unwrap().is_empty()
                && voice.ai.lock().unwrap().len() == 2
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(*voice.line_ups.lock().unwrap(), 1);
        assert_eq!(
            *voice.es_events.lock().unwrap(),
            [(
                Some("7".to_owned()),
                vec![json!({"id": "r1", "taps": ["casa"]})]
            )]
        );
        assert_eq!(
            *voice.es_asks.lock().unwrap(),
            [(
                Some("7".to_owned()),
                "q1".to_owned(),
                "la casa".to_owned(),
                "en".to_owned()
            )]
        );
        assert_eq!(
            *voice.ai.lock().unwrap(),
            [
                (
                    Some("7".to_owned()),
                    ai_sync::HubChoice {
                        model: Some("m1".to_owned()),
                        effort: None,
                        updated_at: 42
                    }
                ),
                (
                    None,
                    ai_sync::HubChoice {
                        model: None,
                        effort: None,
                        updated_at: 0
                    }
                )
            ]
        );
        assert_eq!(*voice.stops.lock().unwrap(), [(None, "t3".to_owned())]);
        assert_eq!(voice.heard.lock().unwrap()[0]["reply"], "r1");
        assert_eq!(
            *voice.presence.lock().unwrap(),
            [(None, true, "chat".to_owned())]
        );

        // Upward: the working line, then an answer and news in the shape the hub expects.
        let h = c.handle();
        h.voice_status("", "t1", "Thinking");
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_status", "turn": "t1", "text": "Thinking"})
        );
        let mut reply = crate::voice::Reply::from_text(
            "r1".into(),
            Some("t1".into()),
            crate::voice::Mode::Conversation,
            "Done. Want the details?",
            "c1".into(),
            9,
        );
        assert!(h.voice_reply("", &reply));
        let f = next(&mut ws).await;
        assert_eq!(
            (f["type"].as_str(), f["id"].as_str()),
            (Some("voice_final"), Some("r1"))
        );
        assert_eq!(
            f["sentences"][1],
            json!({"n": 2, "text": "Want the details?"})
        );
        reply.turn = None;
        assert!(h.voice_reply("", &reply));
        assert_eq!(next(&mut ws).await["type"], "voice_notify");

        // The Spanish view goes up in the shape the hub expects, naming the person when it can.
        let rendering = json!({"mode": "full", "spanish": "Hecho.", "words": [], "version": 2});
        assert!(h.voice_es("7", "r1", &rendering));
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_es", "id": "r1", "rendering": rendering, "personId": "7"})
        );
        assert!(h.voice_es_state("", true, Some(99)));
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_es_state", "active": true, "until": 99})
        );
        assert!(h.voice_es_state("", false, None));
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_es_state", "active": false, "until": null})
        );
        assert!(h.voice_es_span("7", "q1", &json!({"text": "the house"})));
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_es_span", "request": "q1", "text": "the house", "personId": "7"})
        );
        assert!(h.voice_es_span("", "q2", &json!({"error": "No local model."})));
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_es_span", "request": "q2", "error": "No local model."})
        );

        // A change made on this PC and the models a person may pick go up as the hub reads them.
        let report = ai_sync::Report {
            model: Some("m2".into()),
            effort: None,
            at: 7,
        };
        assert!(h.voice_ai_set("7", &report));
        assert_eq!(
            next(&mut ws).await,
            json!({"type": "voice_ai_set", "model": "m2", "effort": null, "at": 7, "personId": "7"})
        );
        assert!(h.voice_ai_options(
            "",
            &[("m1".to_owned(), "One".to_owned())],
            &["low".to_owned(), "high".to_owned()]
        ));
        assert_eq!(
            next(&mut ws).await,
            json!({
                "type": "voice_ai_options",
                "options": [{"id": "m1", "name": "One"}],
                "efforts": ["low", "high"]
            })
        );
        task.abort();
    }

    #[derive(Default)]
    struct Devices {
        frames: Mutex<Vec<Value>>,
        ups: Mutex<usize>,
        downs: Mutex<usize>,
    }
    impl DeviceSink for Devices {
        fn frame(&self, frame: Value) {
            self.frames.lock().unwrap().push(frame);
        }
        fn line_up(&self) {
            *self.ups.lock().unwrap() += 1;
        }
        fn line_down(&self) {
            *self.downs.lock().unwrap() += 1;
        }
    }

    #[tokio::test]
    async fn device_frames_go_up_after_the_switches_come_down_to_the_sink_and_stay_on_their_line() {
        // A hub that takes the line twice.
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/relay", l.local_addr().unwrap());
        let devices = Arc::new(Devices::default());
        let c = client(
            (&url, ""),
            Arc::new(Exec::default()),
            Arc::new(Sink::default()),
        );
        c.attach_devices(devices.clone());
        let task = tokio::spawn(c.clone().run());
        let accept = || async {
            let (s, _) = tokio::time::timeout(Duration::from_secs(10), l.accept())
                .await
                .unwrap()
                .unwrap();
            tokio_tungstenite::accept_async(s).await.unwrap()
        };
        let ups = |n: usize| {
            let devices = devices.clone();
            async move {
                for _ in 0..200 {
                    if *devices.ups.lock().unwrap() == n {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert_eq!(*devices.ups.lock().unwrap(), n);
            }
        };
        let mut ws = accept().await;
        // The switches come first; the device is told the line is up right after them.
        assert_eq!(next(&mut ws).await["type"], "sharing");
        ups(1).await;
        let hello = json!({"type": "device", "uid": "u1", "name": "Desk", "run": true});
        assert!(c.handle().device_frame(hello.clone()));
        assert_eq!(next(&mut ws).await, hello);
        // A voice answer goes up at once.
        let shown = json!({"type": "voice_attachment", "reply": "r1", "n": 1});
        assert!(c.handle().voice_attachment("", shown.clone()));
        assert_eq!(next(&mut ws).await, shown);

        // Device frames reach the sink as sent; other frames and unknown types do not.
        let send = |v: Value| Message::Text(v.to_string().into());
        for f in [
            json!({"type": "devices", "list": []}),
            json!({"type": "dev_call", "id": "h1", "op": "hello"}),
            json!({"type": "dev_result", "id": "r1", "ok": true}),
            json!({"type": "dev_push", "from": "u2", "sub": "chats", "seq": 1, "event": {}}),
            json!({"type": "dev_unheard_of"}),
        ] {
            ws.send(send(f)).await.unwrap();
        }
        for _ in 0..200 {
            if devices.frames.lock().unwrap().len() >= 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let kinds: Vec<_> = devices
            .frames
            .lock()
            .unwrap()
            .iter()
            .map(|f| f["type"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(kinds, ["devices", "dev_call", "dev_result", "dev_push"]);

        // When the line drops the sink is told, and nothing more goes up.
        drop(ws);
        for _ in 0..200 {
            if *devices.downs.lock().unwrap() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(*devices.downs.lock().unwrap(), 1);
        for _ in 0..200 {
            if c.handle().state() != LineState::Online {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!c.handle().device_frame(hello.clone()));

        // On the next line, a frame left over for the old one never goes up, and the voice answer
        // sent lately is offered again, since the old line may have lost it (the hub stores each
        // reply once).
        let old = c.handle().this_line();
        assert!(c
            .handle()
            .push(old, json!({"type": "dev_result", "id": "stale"})));
        let mut ws = accept().await;
        assert_eq!(next(&mut ws).await["type"], "sharing");
        assert_eq!(next(&mut ws).await, shown);
        ups(2).await;
        assert!(c.handle().device_frame(hello.clone()));
        assert_eq!(next(&mut ws).await, hello);
        task.abort();
    }

    #[tokio::test]
    async fn an_idle_line_says_enough_itself_to_survive_the_hubs_silence_window() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/relay", l.local_addr().unwrap());
        let c = client(
            (&url, ""),
            Arc::new(Exec::default()),
            Arc::new(Sink::default()),
        );
        // The production intervals, scaled: 30 s inside a 90 s hub window.
        c.set_intervals(Duration::from_millis(60), Duration::from_millis(600));
        let task = tokio::spawn(c.clone().run());
        let (s, _) = tokio::time::timeout(Duration::from_secs(10), l.accept())
            .await
            .unwrap()
            .unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        // A hub that reads nothing for 180 ms (three keepalives) drops the line, as the real
        // one does. It sends nothing down itself — no ping gets through, as behind a proxy
        // that answers them — so the line stays up only because the hub answers its probe.
        let window = Duration::from_millis(180);
        let started = Instant::now();
        let mut keepalives = 0;
        let mut answers = 0;
        while started.elapsed() < Duration::from_millis(1200) {
            match tokio::time::timeout(window, ws.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap();
                    match v["type"].as_str() {
                        // The keepalive is a frame the hub already takes.
                        Some("sharing") => keepalives += 1,
                        // And each keepalive asks something the hub always answers: the
                        // answer coming back is the line's proof of living both ways.
                        Some("peer") => {
                            assert_eq!(v["op"], "people");
                            ws.send(Message::Text(
                                json!({"type": "peer_result", "id": v["id"], "ok": true, "result": []})
                                    .to_string()
                                    .into(),
                            ))
                            .await
                            .unwrap();
                            answers += 1;
                        }
                        other => panic!("unexpected frame from the line: {other:?}"),
                    }
                }
                // The hub's window passed with nothing from the line: it would have said
                // "line silent, dropping it".
                r => panic!(
                    "the hub would have dropped the line after {keepalives} keepalives: {r:?}"
                ),
            }
        }
        assert!(keepalives >= 12, "a frame about every 60 ms: {keepalives}");
        assert!(answers >= 12, "a probe with each keepalive: {answers}");
        assert_eq!(
            c.handle().state(),
            LineState::Online,
            "the line is not dropped from the PC side either"
        );
        task.abort();
    }

    #[tokio::test]
    async fn a_line_that_stops_hearing_from_the_hub_is_remade_on_its_own() {
        // A PC that wakes onto a half-open link: the old socket still takes writes that never
        // reach anyone, so the app must notice that nothing comes back down and make a new
        // line by itself — no user input, no window focus.
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/relay", l.local_addr().unwrap());
        let devices = Arc::new(Devices::default());
        let c = client(
            (&url, ""),
            Arc::new(Exec::default()),
            Arc::new(Sink::default()),
        );
        c.attach_devices(devices.clone());
        // Silence after 600 ms of nothing arriving; keepalive (and probe) every 60 ms.
        c.set_intervals(Duration::from_millis(60), Duration::from_millis(600));
        let task = tokio::spawn(c.clone().run());
        let (s, _) = tokio::time::timeout(Duration::from_secs(10), l.accept())
            .await
            .unwrap()
            .unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        assert_eq!(next(&mut ws).await["type"], "sharing");
        assert_eq!(c.handle().state(), LineState::Online);
        // The far end goes dead without closing: it keeps taking frames (the socket buffers
        // them) and answers none. A write-only keepalive would sit Online forever; the
        // unanswered probe has to break the line inside the silence window.
        let first = Instant::now();
        for _ in 0..200 {
            if c.handle().state() != LineState::Online {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_ne!(
            c.handle().state(),
            LineState::Online,
            "the dead line is noticed"
        );
        assert!(
            first.elapsed() < Duration::from_millis(1500),
            "inside a scaled silence window plus slack"
        );
        assert_eq!(*devices.downs.lock().unwrap(), 1, "the device is told");
        drop(ws);
        // And the line is re-made by itself, on the line's own retry — where the catch-up
        // subscribe then replays whatever the copy missed.
        let (s, _) = tokio::time::timeout(Duration::from_secs(10), l.accept())
            .await
            .unwrap()
            .unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        assert_eq!(next(&mut ws).await["type"], "sharing");
        for _ in 0..200 {
            if c.handle().state() == LineState::Online {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            c.handle().state(),
            LineState::Online,
            "online again unasked"
        );
        assert_eq!(
            *devices.ups.lock().unwrap(),
            2,
            "the device sees the new line"
        );
        task.abort();
    }

    #[tokio::test]
    async fn without_a_configuration_the_line_stays_off_until_asked_to_try_again() {
        let cfg = Arc::new(std::sync::Mutex::new(RelayConfig::default()));
        let read = cfg.clone();
        let c = Client::new(
            Arc::new(move || read.lock().unwrap().clone()),
            Arc::new(Exec::default()),
            Arc::new(Sink::default()),
        );
        let task = tokio::spawn(c.clone().run());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(c.handle().state(), LineState::Off);
        // A hub becomes reachable while the line waits: trying again now connects at once,
        // without waiting out the line's own retry.
        let (url, hub) = fake_hub().await;
        *cfg.lock().unwrap() = RelayConfig {
            lan_url: url,
            token: TOKEN.to_owned(),
            ..Default::default()
        };
        assert!(c.reconnect_now(), "a waiting line is woken");
        let (_, _ws) = tokio::time::timeout(Duration::from_secs(5), hub)
            .await
            .expect("the line connected without waiting for its retry")
            .unwrap();
        for _ in 0..100 {
            if c.handle().state() == LineState::Online {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(c.handle().state(), LineState::Online);
        assert!(!c.reconnect_now(), "a line that is up is left alone");
        task.abort();
    }

    #[tokio::test]
    async fn a_wake_sent_before_the_line_waits_is_still_seen() {
        let c = client(
            ("", ""),
            Arc::new(Exec::default()),
            Arc::new(Sink::default()),
        );
        // The line's loop has not reached its wait yet — it is starting, or connecting. A wake
        // sent now must still be seen at the loop's next wait, not dropped: this is why the
        // wake is notify_one (a stored permit) and not notify_waiters (which stores nothing).
        assert!(c.reconnect_now(), "a line that has not started is woken");
        tokio::time::timeout(Duration::from_secs(5), c.reconfigured.notified())
            .await
            .expect("the wake sent before the wait was seen");
    }
}
