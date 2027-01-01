//! The relay line.
//!
//! Each machine running Helm opens one outbound WebSocket to `/relay`, authenticated with
//! its own client token (the `relay` scope), and keeps it open. Everything the hub needs Helm
//! for travels down that line: forwarded tool calls from MCP callers, household calls from other
//! people's Helms and messages from the Telegram bot. The PC needs no inbound port.
//!
//! A machine may also keep a second, separate socket to `/launcher`, held by the small program on the
//! PC that starts Helm when the hub asks (see `launcher.rs`): it never touches this line.
//!
//! The hub keeps one [`Line`] per client (see `lines.rs`): a newer connection from the *same*
//! client replaces the older one, and different clients' lines coexist.
//!
//! Line protocol: one JSON object per text frame, `type` names it.
//!
//! | direction | type | fields |
//! |---|---|---|
//! | hub → Helm | `welcome` | `version`, and who this line is: `personId`, `person`, `machineId`, `machine`; plus `speechPort` when the speech line is on: the port of the speech server's health address, so a machine that hosts the server itself can check `127.0.0.1` on it |
//! | hub → Helm | `call` | `id`, `client`, `tool`, `args`, `personId` (the hub person the call acts as, when the hub knows one). `client` names the caller: a client's name, or `peer:<person>` for a household member's call |
//! | hub → Helm | `telegram` | `id`, `text`, `sentAt` (ms), `ageMinutes` (null when fresh), `bot`, `personId` (whose Telegram this is, when the hub knows). `alerts` (left out when there are none): what the bot told this person since they last wrote, oldest first, each `{text, level, topic, sentAt}`, so a short answer can be understood. A voice note's `text` is `[Voice note] <transcript>`; a reply or quote puts `Replying to: "<quoted text>"` on the first line, and a bracketed line naming the writer below it when the person had forwarded that one; a message the person forwarded is a `[Forwarded from <name>. …]` line with every line of it behind `> `. With files: `images` (pictures Helm shows) and `files` (anything else), each a list of `name`, `mediaType` and base64 `data`; at most 10 files and 50 MB in all |
//! | hub → Helm | `telegram_alert` | `id`, `personId`, `level` (`wake`, `today`, `soon`, `note` or `message`), `text`, `topic` (or null), `onto` (the id of an earlier alert this one is about, or null), `sentAt` (ms), `sent` and `messageId`: with `sent` false a `soon`, `note` or `message` alert for Helm to keep (a `message` also carries `from`, the posting client's name, and `asked`, who asked for it and in what words, or null), answered with `telegram_alert_ack` within a minute or the bot sends it itself; with `sent` true word of a message the bot has sent, which needs no answer. Only a PC whose last `device` frame said `alerts` is sent either (see `alerts.rs`) |
//! | Helm → hub | `telegram_alert_ack` | `id`, `personId`: Helm keeps the alert `id` |
//! | hub → Helm | `telegram_stop` | `personId` (optional): stop the running turn of that person's Telegram chat |
//! | hub → Helm | `telegram_group` | `id`, `personId` (the person the group belongs to), `groupId` (the group's chat id, as text), `groupTitle`, `messageId`, `from` (`id`, `name`, `username` or null, `personId`: the hub person whose linked account wrote it, or null), `text` (the text or caption; a file is named by its label line and "(not passed on in groups)"; one its sender forwarded starts with a `[Forwarded from <name>, not written by the sender]` line), `sentAt` (ms), `ageMinutes` (null when fresh), `mentioned` (whether it is addressed to the bot), `replyTo` (`messageId`, `from`, `text` cut to 300 characters; or null): a message in a group the hub lists (see `tggroups.rs`). Sent again every 45 s until `telegram_group_ack`, dropped after the queue lifetime |
//! | hub → Helm | `telegram_answer` | `id`, `index`, `personId` (whose Telegram this is, when the hub knows): the user tapped button `index` (from 0) of the ask `id`. Sent once per ask |
//! | Helm → hub | `sharing` | `chats`, `transcripts`, `messages` (booleans, absent means false): what the household may do with this machine's chats. Sent on connect and whenever a switch changes; reset to all false when the line drops |
//! | Helm → hub | `peer` | `id`, `op` (`people`, `list_chats`, `read_chat` or `send_message`), `args` (`personId`, optional `machineId`, and the op's own): a question about the household, answered with `peer_result` (see `peer.rs`) |
//! | hub → Helm | `peer_result` | `id` (the `peer` frame's), `ok`, `result` or `error` (a plain sentence) |
//! | hub → Helm | `peer_call` | `id`, `person` (the asker's display name), `op` (`list_chats`, `read_chat` or `send_message`), `args` (`limit`, `offset` / `chatId`, `beforeMessageId`, `limit` / `chatId`, `message`): another person's Helm asking about this machine's chats. Answered with an ordinary `result` frame |
//! | Helm → hub | `result` | `id`, `ok`, `result` or `error`, `changed` (`no` or `maybe`) |
//! | Helm → hub | `telegram_ack` | `id`, `personId` (optional: the person whose Telegram this is for) |
//! | Helm → hub | `telegram_group_ack` | `id`, `personId`: Helm has the group message `id` |
//! | Helm → hub | `tg_group` | `id` (answered back on the result), `op` (`send` or `react`), `personId`, `groupId`, and for `send` `text` (1-4000 characters) and optional `replyTo` (a message number), for `react` `messageId` and `emoji` (one emoji, or empty to take the bot's reaction back): speak in a listed group. Only honoured for a PC that acts for the group's person; at most 20 calls a group a minute. Answered with `tg_group_result` |
//! | hub → Helm | `tg_group_result` | `id`, `ok`, and for a send `messageId`; or `ok` false with `error` (a plain sentence, or the Bot API's own words) |
//! | Helm → hub | `tg_file` | `id` (answered back on the result), `personId`, `kind` (`photo`, `video` or `document`), `name` (the file's name for Telegram's UI; the hub keeps only a basename of up to 200 characters), `mediaType` (MIME, or empty), `data` (the file itself in base64, at most 50 MiB once decoded), `caption` (may be empty; the hub cuts it to the Bot API's caption length): put one file on that person's phone. Answered with `telegram_file_result`. Only this frame type may pass [`MAX_FRAME`]; its ceiling is [`MAX_FILE_FRAME`] |
//! | hub → Helm | `telegram_file_result` | `id`, `ok`; or `ok` false with `error` (a plain sentence, never the bot token) |
//! | Helm → hub | `tg_message` | `id` (answered back on the result), `personId` (optional), `op`: `send` (`text` 1-4000 characters, optional `replyTo` message number, `silent`), `edit` (`messageId`, `text`), `pin` (`messageId`; pinned silently), `unpin` (optional `messageId`; none is the most recent pin), `delete` (`messageId`): send, edit, pin, unpin or delete one message in that person's private chat. Only honoured for a PC that acts for the person; announced as the `tg_message` welcome feature. Answered with `tg_message_result` |
//! | hub → Helm | `tg_message_result` | `id`, `ok`, and for a send `messageId`; or `ok` false with `error` (a plain sentence, or the Bot API's own words, never the token) |
//! | Helm → hub | `telegram_status` | `text`, `personId` (optional): the one live status message, edited in place |
//! | Helm → hub | `telegram_final` | `text`, `personId` (optional): the turn's answer, sent as a new message |
//! | Helm → hub | `telegram_notify` | `text`, `personId` (optional): a message Helm starts (an alert), sent as a new message; the live status is left alone |
//! | Helm → hub | `telegram_ask` | `id` (16-32 lowercase hex), `text`, `options` (1-4 strings), `personId` (optional): a new message with one button per option |
//! | Helm → hub | `telegram_ask_done` | `id`, `text`, `personId` (optional): the ask was settled in Helm; its message gains `text` and loses its buttons |
//! | hub → Helm | `voice` | `id` (the turn), `personId` (whose voice line this is, when the hub knows), `mode` (`conversation` or `chat`), `text` (at most 8000 characters), `source` (`speech` or `typed`), `sentAt` (ms), `ageMinutes` (null when fresh), `continues` (a turn id or null), `urgency` (`quick`, `deep` or null: the lane the phone or speaker asked for, read by Helm, never by the hub). One turn for the voice chat; sent again every 45 s until `voice_ack` |
//! | hub → Helm | `voice_stop` | `turn`, `personId` (optional): the phone cancelled a turn Helm may already have taken |
//! | hub → Helm | `voice_heard` | `reports`, `personId` (optional): what the phone did and did not play (see `voice.rs`) |
//! | hub → Helm | `voice_presence` | `live`, `mode`, `personId` (optional): whether the phone's talk screen is open, and in which mode |
//! | hub → Helm | `voice_fresh` | `personId` (optional): start a new voice conversation |
//! | hub → Helm | `voice_ai` | `model`, `effort` (each text or null: null is Helm's usual new-chat setting), `updatedAt` (hub clock, ms; 0 when the hub never stored a choice), `personId` (optional): the AI the person's voice line and new Telegram chats open with. Sent down every line that acts for the person when it comes up (even with nothing stored) and after every accepted change; not acknowledged. Helm applies it when `updatedAt` is newer than the last one it applied |
//! | Helm → hub | `voice_ai_set` | `model`, `effort` (text or null), `at` (ms), `personId` (optional): the person's choice was changed on this PC. Stored when `at` is not older than the stored `updatedAt` (the last write wins); the hub then sends `voice_ai` down again either way |
//! | Helm → hub | `voice_ai_options` | `options` (at most 100 of `{id, name}`: the models a person may pick, as the PC's own picker lists them) and `efforts` (the effort names), `personId` (optional): sent after every line-up. The hub keeps the latest and serves it to the phone; it needs no freshness |
//! | hub → Helm | `voice` (a room speaker's turn) | the fields above, plus `lane` (`speaker`), `device` and `room` and `area` (text or null), `session` (the speaker session's id), `assurance` (`none`, `claimed` or `verified`: how sure the hub is who is speaking), `person` (the display name of the person identified, or null), `tier` (`do`, or `passcode` while a passcode is in force), `until` (ms when that ends, or null), `context` (what the speaker said just before, or null) and `origin` (`escalation` when the speaker handed the turn over, else null), `mode` is always `conversation`, and `ageMinutes` is null. `personId` is the hub person the turn was routed to. Sent again every 10 s until `voice_ack`. Only a line whose last `device` frame claimed that person with `speaker` true is sent one |
//! | hub → Helm | `speaker_record` | `id`, `personId`, `lane` (`speaker`), `device`, `room`, `area`, `session`, `startedAt` and `sentAt` (ms), `text` (what was asked), `answer` (what the speaker said), `kind` (`answer`, `escalated` or `error`), `toolCalls` (`{name, summary, ok}` each), `leftover` (short notes of anything still open), `timings` (object or null), `model`: an exchange the speaker answered by itself, for Helm to keep as a chat. No answer comes back and nothing runs; Helm acknowledges it with a speaker `voice_ack` carrying the same `id`. Sent again every 10 s until then, and given up on after two minutes without an acknowledgement or half an hour without a line that takes the speaker |
//! | Helm → hub | `voice_ack` | `id`, `lane` (absent or `voice` for the phone's, `speaker` for a speaker's; any other value drops the frame), `personId` (optional): the turn is placed in the voice chat |
//! | Helm → hub | `voice_status` | `turn`, `text` (at most 300 characters), `lane` (as for `voice_ack`), `personId` (optional): the working line, shown and never spoken |
//! | Helm → hub | `voice_attachment` | `reply`, `n` (1-4), `kind`, `title`, and by kind `mediaType` + `data` (base64), `markdown` or `url`, `personId` (optional): one attachment, sent before its reply and held for 60 s. The phone's only: a frame with `lane` `speaker` is dropped |
//! | Helm → hub | `voice_final` | `id` (the reply), `turn`, `mode`, `sentences`, `text`, `truncated`, `conversation`, `at`, `attachments` (a count), `lane` (as for `voice_ack`), `personId` (optional): the answer to a turn. A speaker's answer is taken only when `personId` is the person the turn was routed to |
//! | Helm → hub | `voice_notify` | as `voice_final`, with `turn` null and `about` (`{"chat": title}` or null): news Helm starts. The phone's only: a frame with `lane` `speaker` is dropped |
//! | Helm → hub | `voice_es` | `id` (the phone message it renders: a reply id or a turn id), `rendering` (an object: the Spanish view of that message), `personId` (optional). The phone's only; at most 64 KiB, and an invalid id drops the frame. Passed on to the phone as `es` |
//! | Helm → hub | `voice_es_state` | `active` (boolean), `until` (ms or null), `personId` (optional): whether the phone should show Spanish now. Passed on as `es_state`; only the latest is kept |
//! | Helm → hub | `voice_es_span` | `request` (the phone's id for the selection, 1-64 of `A-Za-z0-9_-`), `text` or `error` (one of them, at most 8000 characters), `personId` (optional): the answer to a selection the phone asked to translate. Passed on as `es_span` |
//! | hub → Helm | `voice_es_events` | `personId`, `events` (at most 50 of `{id, seen, taps, spans, at}`): what the phone's reader did with Spanish messages (`POST /voice/es`) |
//! | hub → Helm | `voice_es_translate` | `personId`, `request`, `text` (1-2000 characters), `to` (`en` or `es`): a selection the phone wants translated (`POST /voice/es`); answered with `voice_es_span` |
//! | Helm → hub | `device` | `uid`, `name`, `run` (whether other devices may run this Helm's chats), `alerts` (optional: this Helm understands `telegram_alert`), `people` (optional list of `{personId, telegram, voice, speaker}`: the hub people this PC acts for, its home person first, and whether it takes each one's Telegram / voice / speaker turns; a PC whose last frame did not claim a person with `speaker` true is never sent that person's speaker turns): sent after `sharing` on every line-up and on change. Only a token with the `peer` scope takes part; the hub answers every `peer` line with a fresh `devices`, and keeps the channel flags only while the line is up |
//! | hub → Helm | `devices` | `list`: every device of the household, `{uid, name, personId, person, people ([{personId, person}]), online, lastSeenAt, run, self}`; sent to each `peer` line when a device frame arrives and whenever a line comes up or drops |
//! | Helm → hub | `person_ensure` | `id`, `name`: make (or find, ignoring case) a hub person of this name for one of this PC's profiles; answered with `person_result`. Needs the `peer` scope |
//! | hub → Helm | `person_result` | `id` (the `person_ensure`'s), `ok`, `personId`, `person` (the stored name), `created` (bool); or `ok` false with `error` |
//! | Helm → hub | `tg_link` / `tg_unlink` / `tg_status` | `id` (answered back on the result), `personId`: the profile asks to link its Telegram to that hub person, to unlink it, or asks whether it is linked. Only honoured for a person this PC acts for; answered with the matching `_result` frame below |
//! | hub → Helm | `tg_link_result` | `id`, `ok`, `url` (`https://t.me/<bot>?start=<code>`: the person taps it once, which is what proves the Telegram account is theirs), or `ok` false with `error` |
//! | hub → Helm | `tg_unlink_result` / `tg_status_result` | `id`, `ok`, and for a status `linked` (bool), `telegramId` and `handle` when it is linked; or `ok` false with `error` |
//! | Helm → hub | `route_pin` | `personId`, `channel` (`telegram`, `voice`, `speaker` or `app`), optional `id`, `clear` (an unpin, back to automatic routing), `machine` (another of the person's PCs, by name) and `show` (change nothing): this PC asks to be the one that receives that person's channel, or that `machine` is, until it picks otherwise; only honoured for a person this PC acts for. `machine` and `show` need the `route_choose` feature |
//! | hub → Helm | `route_pin_result` | `id` (the frame's, if it had one), `ok`, `cleared` (whether it was an unpin) or `error`: whether the pin took; and with `ok`, `machines`: the PCs that act for that person, each `name`, `on` (its line is up), `takes` (it says it takes the channel), `pinned` and `now` (the next message goes there) |
//! | hub → Helm | `channel_take` | `personId`, `channel`: another PC of the household chose this one for that person's channel, and this one said it does not take it: take it from now on |
//! | Helm → hub | `dev` | `id`, `to` (a device uid), `op`, `args`, `as` (optional list of person ids: the acting person first, then anyone a read may also return): a call for another device, answered with `dev_result` (see `devices.rs`) |
//! | hub → Helm | `dev_call` | `id` (the hub's), `from` (`{uid, name, personId (the acting person, verified), person, people (all verified entries, acting first), machinePersonId (the sender machine's own person)}`), `op`, `args`: another device's call for this one |
//! | Helm → hub | `dev_result` | `id` (the `dev_call`'s), `ok`, `result` or `error` (`{code, message}`): the answer to a `dev_call` |
//! | hub → Helm | `dev_result` | `id` (the `dev` frame's), `ok`, `result` or `error` (`{code, message}`). The hub's own errors: `offline`, `timeout`, `scope`, `too_large`, `bad_request` |
//! | Helm → hub | `dev_push` | `to` (a device uid), `sub`, `seq`, `event`: handed on to that device, or dropped when it is not up |
//! | hub → Helm | `dev_push` | `from` (the sender's device uid), `sub`, `seq`, `event` |
//! | Helm → hub | `kn_pull` | `id`, `since` (a hub sequence), `limit` (at most 200): the knowledge files changed since (see `knowledge.rs`) |
//! | hub → Helm | `kn_files` | `id`, `files` (`{layer, path, seq, sha256, size, deleted, body}`, body in base64 and left out for a deleted file), `cursor`, `more`; or `id` and `error` |
//! | Helm → hub | `kn_put` | `id`, `layer`, `path`, `baseSeq` (0 for a new file), `sha256`, `deleted`, `body` (base64) |
//! | hub → Helm | `kn_put_result` | `id`, `ok`, `seq`; or `ok` false with `conflict` (`{seq, sha256}`) or `error` |
//! | hub → Helm | `kn_changed` | `seq`: some device changed a knowledge file; sent to every `peer` line |
//! | hub → Helm | `lib_changed` | `seq`: an item or an album of the household library changed; sent to every `peer` line |
//! | Helm → hub | `speech_beat` | `up` (boolean), `detail` (optional plain sentence): the machine that runs the speech server says whether its own health check answers; sent about once a minute. Handled by the hub itself, never passed to another machine's bridge |
//! | hub → Helm | `service_down` | `service`, `since`, `personId`, `detail` (optional), `port` (optional): the hub decided an outage for that service; at most one per ten minutes while it runs. `port` is where a machine hosting the service itself can check, and `detail` says why in plain words |
//! | hub → Helm | `service_up` | `service`, `since`, `back`, `personId`: an outage of that service the PC heard about has ended; one per outage, retried on later healthy ticks until a line carries it |
//! | Helm → hub | `ix_hello` | `id`, `sources` (`{id, kind, name, docs, digest}`: a source is a folder, `helm_chats`, `claude_code` or `chat_logs`; the first machine to name a source owns it): answered with `ix_state` (`sources` as `{id, docs, digest}` or `{id, error}`, and `features`). The digest is the sha256 of the source's `key:hash` lines, sorted by key bytes and joined by newlines. Needs the `peer` scope; all `ix_*` frames do |
//! | Helm → hub | `ix_manifest` | `id`, `source`, `afterKey`, `limit` (at most 1000): answered with `ix_manifest_page` (`items` of `{key, hash}` in key order, `more`) |
//! | Helm → hub | `ix_put` | `id`, `source`, `kind` (when the source is new), `model`, `docs` (`{key, hash, title, locator, owner, scope, readers, tier, occurredAt, chunks}`, at most 200 chunks and 2 MiB in all; a chunk is `{ord, text, heading, at, anchor, vec, scale, model}`, `vec` being base64 int8): answered with `ix_put_result` (`results` of `{key, status: inserted, replaced, unchanged or refused, reason}`). `scope` is `me`, `everyone` or `some` (with `readers`); `owner` must be this machine's person or one it may act for |
//! | Helm → hub | `ix_delete` | `id`, `source`, `keys`: answered with `ix_delete_result` (`deleted`) |
//! | Helm → hub | `ix_pending` | `id`, `limit` (at most 200): answered with `ix_pending_list` (`chunks` of `{chunk, text}` and `model`): chunks with no vector for the hub's model, of docs this machine's people own or this machine sent |
//! | Helm → hub | `ix_vectors` | `id`, `model`, `items` (`{chunk, vec, scale, model}`): answered with `ix_vectors_result` (`stored`); only chunks of docs this machine's people own or this machine sent are stored |
//! | hub → Helm | `ix_embed` | `id`, `text` (already prefixed for a query: embed it as it is): answered with `ix_embedded` (`id`, `vec` as numbers, `model`; or `locked` true when the local models are busy) |
//! | hub → Helm | `ix_trace` | `id`, `viewer` (person id), `chat` (the doc's key), `source`, `kind`, `owner` (the person the doc is filed under), `query`, `after`, `before`, `limit`: answered with `ix_trace_result` (`id`, `ok`, `results`, or `error`) |
//!
//! New frames go in the table above, a `match` arm in [`Line::receive`] and, for what Helm sends
//! up that is not a call result, an [`Upstream`] variant.
//!
//! A newer line from the same client replaces an older one (the PC reconnected before the old
//! socket timed out). When the line drops, calls waiting on it are answered
//! "may or may not have run": they were sent, so the hub cannot say nothing
//! changed.

use crate::voice::{
    ai_option, valid_ai_effort_name, valid_id, valid_request, Attachment, ReplyIn, MAX_AI_EFFORTS,
    MAX_AI_OPTIONS, MAX_ES_FRAME, MAX_ES_SPAN_CHARS, MAX_STATUS_CHARS,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub const PROTOCOL_VERSION: u64 = 1;

/// The fixed answer when the line is down: nothing was sent, so nothing changed.
pub const OFFLINE: &str = "Helm offline, nothing sent or changed.";

/// How long a forwarded call may wait for Helm's answer.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Largest frame accepted from Helm: one voice attachment holds an image of up to 1 MiB, which is
/// about 1.4 MB as base64, and one knowledge file of up to 2 MiB is about 2.8 MB.
pub const MAX_FRAME: usize = 4 * 1024 * 1024;

/// Largest `tg_file` frame accepted from Helm: a file of up to 50 MiB (the Bot API's upload cap)
/// is about 67 MB as base64, plus the JSON envelope. The socket accepts this much for every
/// frame, but [`Line::receive`] holds every other frame type to [`MAX_FRAME`].
pub const MAX_FILE_FRAME: usize = 72 * 1024 * 1024;

/// Whether a frame from Helm is over the ceiling its type allows: [`MAX_FILE_FRAME`] for a
/// `tg_file` upload (a 50 MiB file is about 67 MB as base64), [`MAX_FRAME`] for every other
/// type, so the protection the line has always had does not widen with file support. Only a
/// frame past `MAX_FRAME` is looked at, and then only for its `type`: every other value is
/// skipped without being built, so a big frame of the wrong type costs one scan, never a parse
/// into memory. Key order does not matter. The socket loop ends the line on an oversize frame.
pub fn oversize(text: &str) -> bool {
    if text.len() <= MAX_FRAME {
        return false;
    }
    if text.len() > MAX_FILE_FRAME {
        return true;
    }
    #[derive(serde::Deserialize)]
    struct Kind<'a> {
        #[serde(borrow, rename = "type")]
        kind: Option<std::borrow::Cow<'a, str>>,
    }
    serde_json::from_str::<Kind>(text)
        .ok()
        .and_then(|k| k.kind)
        .as_deref()
        != Some("tg_file")
}

/// Largest `dev`, `dev_result` or `dev_push` frame the hub passes between devices.
pub const MAX_DEV_FRAME: usize = 1024 * 1024;

/// What a `dev_result` that was over [`MAX_DEV_FRAME`] is turned into on its way to the waiting
/// call, so the router can answer the sender with `too_large`.
pub const TOO_LARGE: &str = "too_large";

/// What Helm sent up the line that is not a call result.
#[derive(Debug, Clone, PartialEq)]
pub enum Upstream {
    TelegramAck(String),
    /// Helm has the alert it was offered (`telegram_alert`), on its list or for its digest.
    TelegramAlertAck(String),
    TelegramStatus(String),
    TelegramFinal(String),
    TelegramNotify(String),
    TelegramAsk {
        id: String,
        text: String,
        options: Vec<String>,
    },
    TelegramAskDone {
        id: String,
        text: String,
    },
    /// A question about the household. The line's owner (`lines.rs`) answers it; the Telegram
    /// bridge never sees it.
    Peer {
        id: Value,
        op: String,
        args: Value,
    },
    /// The turn is placed in the voice chat. The voice frames go to the voice bridge, never to
    /// the Telegram one.
    VoiceAck(String),
    VoiceStatus {
        turn: String,
        text: String,
    },
    VoiceAttachment(Attachment),
    VoiceFinal(ReplyIn),
    VoiceNotify(ReplyIn),
    /// The Spanish view of the phone's messages: a rendering of one message, whether the phone
    /// should show Spanish now, and the answer to a selection the phone asked to translate. All
    /// three go to the voice bridge.
    VoiceEs {
        id: String,
        rendering: Value,
    },
    VoiceEsState {
        active: bool,
        until: Option<i64>,
    },
    VoiceEsSpan {
        request: String,
        text: Option<String>,
        error: Option<String>,
    },
    /// The same three replies for a room speaker's turn (`"lane": "speaker"`). They go to the
    /// speaker bridge only, so the phone's bridge never sees one and the speaker's never sees a
    /// phone's.
    SpeakerAck(String),
    SpeakerStatus {
        turn: String,
        text: String,
    },
    SpeakerFinal(ReplyIn),
    /// The person's AI choice was changed on the PC: the new model and effort (`None`: Helm's
    /// usual) and when, on the PC's clock. Goes to the voice bridge, which keeps the choice.
    VoiceAiSet {
        model: Option<String>,
        effort: Option<String>,
        at: i64,
    },
    /// The models and efforts the PC offers for that choice. Goes to the voice bridge, which
    /// keeps the latest for the phone to list.
    VoiceAiOptions {
        options: Vec<(String, String)>,
        efforts: Vec<String>,
    },
    /// The line's Helm announced the device it is, and the people it acts for. Answered by
    /// `devices.rs`.
    Device {
        uid: String,
        name: String,
        run: bool,
        people: Vec<DeviceClaim>,
    },
    /// A call for another device. `size` is the frame's length, for the `too_large` check;
    /// `persons` is the frame's `as` list, the acting person first (empty when the frame named
    /// none, meaning the sender's own person).
    Dev {
        id: Value,
        to: String,
        op: String,
        args: Value,
        size: usize,
        persons: Vec<String>,
    },
    /// A profile asked for its hub person. Answered by `lines.rs` with a `person_result`.
    PersonEnsure {
        id: Value,
        name: String,
    },
    /// The PC asked to be the one that receives a person's channel, or (with `clear`) to stop
    /// being one. Answered by `lines.rs` with a `route_pin_result`, echoing `id` if it had one.
    RoutePin {
        id: Value,
        person_id: String,
        channel: String,
        clear: bool,
        /// Another PC to choose instead of the one asking, by name.
        machine: Option<String>,
        /// Change nothing: only answer with how the channel is routed.
        show: bool,
    },
    /// A profile asked about its own Telegram link: `op` is `link`, `unlink` or `status`, and
    /// `person_id` the person it asks for. Answered by `telegram.rs` down the line that asked,
    /// with `tg_link_result`, `tg_unlink_result` or `tg_status_result`.
    TgAdmin {
        id: Value,
        op: String,
        person_id: String,
    },
    /// Helm has a group message (`telegram_group`). Named with its person like the other
    /// Telegram frames, and routed by `telegram.rs` before any person's bridge.
    TelegramGroupAck(String),
    /// A profile asks the bot to speak in a listed group: `op` is `send` (`text`, `reply_to`) or
    /// `react` (`message_id`, `emoji`). Answered by `telegram.rs` down the line that asked, with
    /// `tg_group_result`. A `replyTo` or `messageId` that is not a whole number arrives as 0,
    /// which is refused.
    TgGroup {
        id: Value,
        op: String,
        person_id: String,
        group_id: String,
        text: Option<String>,
        reply_to: Option<i64>,
        message_id: Option<i64>,
        emoji: Option<String>,
    },
    /// A profile asks the bot to put one file on a phone: `kind` is `photo`, `video` or
    /// `document`, and `data` is the file in base64 (standard alphabet). The frame's `name`
    /// arrives reduced to a basename of at most 200 characters, `media_type` and `caption` may be
    /// empty, and the bytes are decoded and weighed in `telegram.rs`, before any Bot API call.
    /// Answered by `telegram.rs` down the line that asked, with `telegram_file_result`; whose
    /// phone it is comes from the frame's `personId`, checked by `lines.rs` like every other
    /// person-named frame.
    TgFile {
        id: Value,
        kind: String,
        name: String,
        media_type: String,
        caption: String,
        data: String,
    },
    /// A profile asks the bot to send, edit, pin, unpin or delete one message in a private
    /// chat: `op` is `send` (`text`, optional `reply_to` and `silent`), `edit` (`text` and
    /// `message_id`), `pin` or `delete` (`message_id`) or `unpin` (optional `message_id`;
    /// none is the most recent pin). Answered by `telegram.rs` down the line that asked,
    /// with `tg_message_result`; whose phone it is comes from the frame's `personId`,
    /// checked by `lines.rs` like every other person-named frame. A `replyTo` or
    /// `messageId` that is not a whole number arrives as 0, which is refused.
    TgMessage {
        id: Value,
        op: String,
        text: Option<String>,
        reply_to: Option<i64>,
        silent: bool,
        message_id: Option<i64>,
    },
    DevPush {
        to: String,
        sub: Value,
        seq: Value,
        event: Value,
    },
    /// Knowledge frames, answered by `knowledge.rs`.
    KnPull {
        id: Value,
        since: i64,
        limit: usize,
    },
    KnPut {
        id: Value,
        layer: String,
        path: String,
        base_seq: i64,
        sha256: String,
        deleted: bool,
        body: Option<String>,
    },
    /// A search-index frame (`ix_hello`, `ix_manifest`, `ix_put`, `ix_delete`, `ix_pending`,
    /// `ix_vectors`), answered by `index.rs`. `frame` is the whole frame; `size` its length.
    Ix {
        kind: String,
        id: Value,
        frame: Value,
        size: usize,
    },
    /// The machine that hosts the speech server saying whether its own health check answers.
    /// Handled by `lines.rs`; it never reaches a bridge.
    SpeechBeat {
        up: bool,
        detail: Option<String>,
    },
}

impl Upstream {
    /// A frame for the voice bridge.
    pub fn is_voice(&self) -> bool {
        matches!(
            self,
            Upstream::VoiceAck(_)
                | Upstream::VoiceStatus { .. }
                | Upstream::VoiceAttachment(_)
                | Upstream::VoiceFinal(_)
                | Upstream::VoiceNotify(_)
                | Upstream::VoiceEs { .. }
                | Upstream::VoiceEsState { .. }
                | Upstream::VoiceEsSpan { .. }
                | Upstream::VoiceAiSet { .. }
                | Upstream::VoiceAiOptions { .. }
        )
    }

    /// A frame for the speaker bridge.
    pub fn is_speaker(&self) -> bool {
        matches!(
            self,
            Upstream::SpeakerAck(_) | Upstream::SpeakerStatus { .. } | Upstream::SpeakerFinal(_)
        )
    }

    /// A frame that may name the person it acts for. Its `personId` is checked by `lines.rs`
    /// against what this machine may do before the frame is tagged with that person.
    pub fn takes_person(&self) -> bool {
        matches!(
            self,
            Upstream::TelegramAck(_)
                | Upstream::TelegramAlertAck(_)
                | Upstream::TelegramGroupAck(_)
                | Upstream::TelegramStatus(_)
                | Upstream::TelegramFinal(_)
                | Upstream::TelegramNotify(_)
                | Upstream::TelegramAsk { .. }
                | Upstream::TelegramAskDone { .. }
                | Upstream::VoiceAck(_)
                | Upstream::VoiceStatus { .. }
                | Upstream::VoiceAttachment(_)
                | Upstream::VoiceFinal(_)
                | Upstream::VoiceNotify(_)
                | Upstream::VoiceEs { .. }
                | Upstream::VoiceEsState { .. }
                | Upstream::VoiceEsSpan { .. }
                | Upstream::VoiceAiSet { .. }
                | Upstream::VoiceAiOptions { .. }
                | Upstream::SpeakerAck(_)
                | Upstream::SpeakerStatus { .. }
                | Upstream::SpeakerFinal(_)
        )
    }
}

/// Which lane a voice reply frame answers: the phone's (no `lane`, or `voice`), a room speaker's
/// (`speaker`), or one the hub does not know, which is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lane {
    Phone,
    Speaker,
    Other,
}

impl Lane {
    fn of(frame: &Value) -> Lane {
        match frame.get("lane") {
            None | Some(Value::Null) => Lane::Phone,
            Some(Value::String(l)) if l == "voice" => Lane::Phone,
            Some(Value::String(l)) if l == "speaker" => Lane::Speaker,
            Some(_) => Lane::Other,
        }
    }
}

/// One `people` entry of a `device` frame: a hub person this PC acts for (its id as written on
/// the wire), and whether this PC takes that person's Telegram / voice / speaker turns while the
/// line is up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceClaim {
    pub person_id: String,
    pub telegram: bool,
    pub voice: bool,
    pub speaker: bool,
    /// It takes that person's Telegram only while none of their own PCs can.
    pub stand_in: bool,
}

/// The channels a person's messages are routed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    Telegram,
    Voice,
    /// A room speaker's turns, for the person the speaker's token belongs to.
    Speaker,
    App,
}

impl Channel {
    pub fn parse(name: &str) -> Option<Channel> {
        match name {
            "telegram" => Some(Channel::Telegram),
            "voice" => Some(Channel::Voice),
            "speaker" => Some(Channel::Speaker),
            "app" => Some(Channel::App),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Channel::Telegram => "telegram",
            Channel::Voice => "voice",
            Channel::Speaker => "speaker",
            Channel::App => "app",
        }
    }
}

/// What a line sent up, with the person id the frame named for it, if any (as written on the
/// wire). `lines.rs` verifies it before the frame is passed on tagged with that person.
pub type RawUpstream = (Option<String>, Upstream);

/// An ask's id: 16 to 32 lowercase hex characters, so it fits a button's callback data.
pub fn valid_ask_id(id: &str) -> bool {
    (16..=32).contains(&id.len()) && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The name a `tg_file` frame may carry: the last path element (either kind of separator), with
/// control characters gone and at most 200 characters. A file's real path is none of Telegram's
/// business, and nothing in this string should ever need quoting. `None` when nothing survives —
/// a file with no name is not sent.
fn file_name(name: &str) -> Option<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean = base
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect::<String>();
    (!clean.is_empty()).then_some(clean)
}

/// A `tg_file` payload as text: at least one character, and only the base64 alphabet. Whether it
/// decodes, and what the bytes weigh, is checked in `telegram.rs` before any Bot API call; this
/// check only keeps nonsense from being carried up the line at all.
fn looks_base64(data: &str) -> bool {
    !data.is_empty()
        && data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// The outcome of a forwarded call, as the MCP caller sees it.
#[derive(Debug, Clone, PartialEq)]
pub enum CallOutcome {
    Ok(Value),
    /// A refusal or failure from Helm; `changed` is false when Helm says nothing changed.
    Err {
        text: String,
        changed: bool,
    },
    /// The line is down: nothing was sent.
    Offline,
    /// Sent, but no answer came back (timeout or the line dropped mid-call).
    Unknown(String),
}

/// What the household may do with one machine's chats. All off until Helm says otherwise.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Sharing {
    /// Others may list this machine's chats.
    pub chats: bool,
    /// Others may read their transcripts.
    pub transcripts: bool,
    /// Others may send messages into them.
    pub messages: bool,
}

/// Where the Telegram bridge sends frames and learns whether anyone can receive them: one
/// [`Line`], or all of a person's machines (see `lines.rs`).
pub trait Route: Send + Sync {
    fn is_up(&self) -> bool;
    /// Identifies the connection frames go down, so an unacknowledged message can be resent when
    /// the connection changes.
    fn generation(&self) -> Option<u64>;
    fn send(&self, frame: &Value) -> bool;
    /// Whether the connection `generation` is still up on this route. A person's route has one
    /// per machine, so a message stays with the machine it went to while that one is up.
    fn holds(&self, generation: u64) -> bool {
        self.generation() == Some(generation)
    }
    /// Send down the connection `generation` only; false when it is not up.
    fn send_on(&self, generation: u64, frame: &Value) -> bool {
        self.holds(generation) && self.send(frame)
    }
}

/// Orders lines by how recently they did something worth routing to.
static ACTIVITY: AtomicU64 = AtomicU64::new(0);

fn next_activity() -> u64 {
    ACTIVITY.fetch_add(1, Ordering::SeqCst) + 1
}

struct Conn {
    generation: u64,
    tx: mpsc::UnboundedSender<String>,
}

#[derive(Default)]
struct Inner {
    conn: Option<Conn>,
    pending: HashMap<String, (u64, oneshot::Sender<CallOutcome>)>,
}

/// The hub's end of the line. One per hub.
pub struct Line {
    inner: Mutex<Inner>,
    /// Keeps generations of different clients' lines apart: the high 32 bits of every one.
    namespace: u64,
    generation: AtomicU64,
    /// When this line last attached or handled a Telegram frame ([`next_activity`]); 0 never.
    activity: AtomicU64,
    sharing: Mutex<Sharing>,
    /// Which people's Telegram / voice / speaker turns this PC takes, as its last `device` frame
    /// said. Only meaningful while the line is up: a new connection starts with none, like
    /// `sharing`.
    claims: Mutex<HashMap<i64, (bool, bool, bool)>>,
    /// Whose Telegram this PC takes only while none of their own PCs can, from the same frame.
    stand_ins: Mutex<HashSet<i64>>,
    /// When the last connection ended, in Unix ms; 0 never.
    down_since: AtomicI64,
    /// Whether this PC keeps the alerts that need not disturb anyone, as its last `device` frame
    /// said. Forgotten with the claims.
    takes_alerts: AtomicBool,
    upstream: mpsc::UnboundedSender<RawUpstream>,
    /// Told `true` when a connection attaches and `false` when the current one ends (the
    /// household's device list follows it).
    on_change: Mutex<Option<StateHook>>,
    /// Woken when a line comes up (the Telegram queue flushes on it).
    pub up: tokio::sync::Notify,
    /// Whether the hub renders Telegram text as HTML, so the welcome announces `html`.
    html: AtomicBool,
}

type StateHook = std::sync::Arc<dyn Fn(bool) + Send + Sync>;

/// The features this line announces on welcome: the index's own, `tg_message` (every hub takes
/// the frame; one without a bot answers it with why), `route_choose` (a `route_pin` may name
/// another PC or only ask), and `html` when the hub renders Telegram
/// text as HTML (a bot is configured and `HUB_TELEGRAM_FORMAT` is `html`).
/// `crate::index::FEATURES` itself is left alone: the index answers with it too, and neither
/// `html` nor `tg_message` is an index feature.
pub fn welcome_features(html: bool) -> Vec<&'static str> {
    let mut features = crate::index::FEATURES.to_vec();
    features.push("tg_message");
    features.push("route_choose");
    if html {
        features.push("html");
    }
    features
}

impl Line {
    /// The line, plus the receiver for what Helm sends that is not a call result.
    pub fn new() -> (Self, mpsc::UnboundedReceiver<RawUpstream>) {
        Self::in_namespace(0)
    }

    /// A line whose generations never equal another namespace's (one namespace per client).
    pub fn in_namespace(namespace: u64) -> (Self, mpsc::UnboundedReceiver<RawUpstream>) {
        let (upstream, rx) = mpsc::unbounded_channel();
        (
            Line {
                inner: Mutex::new(Inner::default()),
                namespace: namespace & 0x7fff_ffff,
                generation: AtomicU64::new(0),
                activity: AtomicU64::new(0),
                sharing: Mutex::new(Sharing::default()),
                claims: Mutex::new(HashMap::new()),
                stand_ins: Mutex::new(HashSet::new()),
                down_since: AtomicI64::new(0),
                takes_alerts: AtomicBool::new(false),
                upstream,
                on_change: Mutex::new(None),
                up: tokio::sync::Notify::new(),
                html: AtomicBool::new(false),
            },
            rx,
        )
    }

    /// Whether the hub renders Telegram text as HTML; set once at startup, before any line
    /// attaches. The welcome frame announces `html` when it is `true`.
    pub fn set_html(&self, html: bool) {
        self.html.store(html, Ordering::SeqCst);
    }

    /// Call `hook` with `true` after a connection attaches and `false` after the current one
    /// ends. It runs with no lock of the line held.
    pub fn on_change(&self, hook: impl Fn(bool) + Send + Sync + 'static) {
        *self.on_change.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::sync::Arc::new(hook));
    }

    fn changed(&self, up: bool) {
        let hook = self
            .on_change
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(up);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn is_up(&self) -> bool {
        self.lock().conn.as_ref().is_some_and(|c| !c.tx.is_closed())
    }

    /// The current connection's generation, or `None` when the line is down.
    pub fn generation(&self) -> Option<u64> {
        self.lock()
            .conn
            .as_ref()
            .filter(|c| !c.tx.is_closed())
            .map(|c| c.generation)
    }

    /// What the household may do with this machine's chats, as the current line last said.
    pub fn sharing(&self) -> Sharing {
        *self.sharing.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn set_sharing(&self, s: Sharing) {
        *self.sharing.lock().unwrap_or_else(|p| p.into_inner()) = s;
    }

    /// Replace this line's channel claims with what its latest `device` frame announced.
    pub fn set_claims(&self, claims: Vec<(i64, bool, bool, bool)>) {
        *self.claims.lock().unwrap_or_else(|p| p.into_inner()) = claims
            .into_iter()
            .map(|(id, tg, voice, speaker)| (id, (tg, voice, speaker)))
            .collect();
    }

    /// Whether this PC keeps the alerts that need not disturb anyone.
    pub fn takes_alerts(&self) -> bool {
        self.takes_alerts.load(Ordering::SeqCst)
    }

    fn reset_claims(&self) {
        self.takes_alerts.store(false, Ordering::SeqCst);
        self.claims
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.set_stand_ins(HashSet::new());
    }

    /// Replace whose Telegram this line stands in for, from the same `device` frame.
    pub fn set_stand_ins(&self, people: HashSet<i64>) {
        *self.stand_ins.lock().unwrap_or_else(|p| p.into_inner()) = people;
    }

    /// Whether this line offered to take `person`'s Telegram while none of their own PCs can.
    pub fn stands_in_for(&self, person_id: i64) -> bool {
        self.stand_ins
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&person_id)
    }

    /// When the last connection ended, in Unix ms; 0 when none has.
    pub fn down_since(&self) -> i64 {
        self.down_since.load(Ordering::SeqCst)
    }

    /// Whether this line's last `device` frame claimed `person`, and with which flags.
    pub fn claim_for(&self, person_id: i64) -> Option<(bool, bool, bool)> {
        self.claims
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&person_id)
            .copied()
    }

    /// How recently this line attached or handled a Telegram frame; higher is later.
    pub fn activity(&self) -> u64 {
        self.activity.load(Ordering::SeqCst)
    }

    fn bump(&self) {
        self.activity.store(next_activity(), Ordering::SeqCst);
    }

    /// Install a new connection; returns its generation. Replaces (and so closes) any older one.
    pub fn attach(&self, tx: mpsc::UnboundedSender<String>) -> u64 {
        self.attach_as(tx, json!({}))
    }

    /// [`Line::attach`], with `who` (an object) merged into the welcome frame.
    pub fn attach_as(&self, tx: mpsc::UnboundedSender<String>, who: Value) -> u64 {
        let generation =
            (self.namespace << 32) | (self.generation.fetch_add(1, Ordering::SeqCst) + 1);
        let mut welcome = json!({
            "type": "welcome",
            "version": PROTOCOL_VERSION,
            "features": welcome_features(self.html.load(Ordering::SeqCst)),
        });
        if let (Some(w), Some(extra)) = (welcome.as_object_mut(), who.as_object()) {
            for (k, v) in extra {
                w.insert(k.clone(), v.clone());
            }
        }
        let _ = tx.send(welcome.to_string());
        // A new connection starts private until its Helm says what is shared, and takes no
        // person's channels until its next `device` frame says whose it takes.
        self.set_sharing(Sharing::default());
        self.reset_claims();
        self.bump();
        let old = {
            let mut g = self.lock();
            let old = g.conn.replace(Conn { generation, tx });
            // Calls sent down the old connection can no longer be answered.
            let stale: Vec<String> = g
                .pending
                .iter()
                .filter(|(_, (gen, _))| *gen != generation)
                .map(|(id, _)| id.clone())
                .collect();
            let senders: Vec<_> = stale
                .into_iter()
                .filter_map(|id| g.pending.remove(&id))
                .collect();
            (old, senders)
        };
        for (_, s) in old.1 {
            let _ = s.send(CallOutcome::Unknown(dropped_text()));
        }
        drop(old.0);
        self.up.notify_waiters();
        self.changed(true);
        generation
    }

    /// The connection of `generation` ended. A newer connection is left alone.
    pub fn detach(&self, generation: u64) {
        let senders = {
            let mut g = self.lock();
            if g.conn.as_ref().is_none_or(|c| c.generation != generation) {
                return;
            }
            g.conn = None;
            self.down_since
                .store(crate::telegram::now_ms(), Ordering::SeqCst);
            self.set_sharing(Sharing::default());
            self.reset_claims();
            let ids: Vec<String> = g
                .pending
                .iter()
                .filter(|(_, (gen, _))| *gen == generation)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| g.pending.remove(&id))
                .collect::<Vec<_>>()
        };
        for (_, s) in senders {
            let _ = s.send(CallOutcome::Unknown(dropped_text()));
        }
        self.changed(false);
    }

    /// Send one frame down the current line. False when the line is down.
    pub fn send(&self, frame: &Value) -> bool {
        let g = self.lock();
        match &g.conn {
            Some(c) => c.tx.send(frame.to_string()).is_ok(),
            None => false,
        }
    }

    /// Forward one tool call and wait for Helm's answer. `person`, when given, names the hub
    /// person the call acts as, so the PC can answer from that profile.
    pub async fn call(
        &self,
        client: &str,
        tool: &str,
        args: &Value,
        person: Option<i64>,
    ) -> CallOutcome {
        self.call_with_timeout(client, tool, args, CALL_TIMEOUT, person)
            .await
    }

    pub async fn call_with_timeout(
        &self,
        client: &str,
        tool: &str,
        args: &Value,
        timeout: Duration,
        person: Option<i64>,
    ) -> CallOutcome {
        self.request(timeout, |id| {
            let mut frame = json!({
                "type": "call", "id": id, "client": client, "tool": tool, "args": args
            });
            if let Some(p) = person {
                frame["personId"] = json!(p.to_string());
            }
            frame
        })
        .await
    }

    /// [`Line::call`] for a call made on the Remote page: the frame says `"scope": "remote"`, which
    /// is what lets Helm's gate admit the page's own tools. Only the hub sets it, and only for a
    /// token with the `remote` scope.
    pub async fn call_remote(
        &self,
        client: &str,
        tool: &str,
        args: &Value,
        person: Option<i64>,
    ) -> CallOutcome {
        self.request(CALL_TIMEOUT, |id| {
            let mut frame = json!({ "type": "call", "id": id, "client": client, "scope": "remote",
                "tool": tool, "args": args });
            if let Some(p) = person {
                frame["personId"] = json!(p.to_string());
            }
            frame
        })
        .await
    }

    /// Ask this machine's Helm a household question for `person` and wait for its answer.
    pub async fn peer_call(
        &self,
        person: &str,
        op: &str,
        args: &Value,
        timeout: Duration,
    ) -> CallOutcome {
        self.request(
            timeout,
            |id| json!({ "type": "peer_call", "id": id, "person": person, "op": op, "args": args }),
        )
        .await
    }

    /// Pass another device's call to this one and wait for its `dev_result`, which comes back
    /// whole (`CallOutcome::Ok` holds the frame) so the caller can read its `ok`, `result` and
    /// `error {code, message}`. A frame over [`MAX_DEV_FRAME`] comes back as
    /// `CallOutcome::Err` with [`TOO_LARGE`].
    pub async fn dev_call(
        &self,
        from: &Value,
        op: &str,
        args: &Value,
        timeout: Duration,
    ) -> CallOutcome {
        self.request(
            timeout,
            |id| json!({ "type": "dev_call", "id": id, "from": from, "op": op, "args": args }),
        )
        .await
    }

    /// Send the frame `build` makes for a fresh id and wait for the answer frame with that id
    /// (`ix_embedded`, `ix_trace_result`), which comes back whole in `CallOutcome::Ok`.
    pub async fn ix_request(
        &self,
        timeout: Duration,
        build: impl FnOnce(&str) -> Value,
    ) -> CallOutcome {
        self.request(timeout, build).await
    }

    /// Send the frame `build` makes for a fresh id and wait for the `result` frame with that id.
    async fn request(&self, timeout: Duration, build: impl FnOnce(&str) -> Value) -> CallOutcome {
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut g = self.lock();
            let Some(conn) = g.conn.as_ref() else {
                return CallOutcome::Offline;
            };
            let frame = build(&id);
            let generation = conn.generation;
            if conn.tx.send(frame.to_string()).is_err() {
                return CallOutcome::Offline;
            }
            g.pending.insert(id.clone(), (generation, tx));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => CallOutcome::Unknown(dropped_text()),
            Err(_) => {
                self.lock().pending.remove(&id);
                CallOutcome::Unknown(format!(
                    "Helm did not answer within {} s; the call may or may not have run. \
                     Check the current state before trying again.",
                    timeout.as_secs()
                ))
            }
        }
    }

    /// One frame from Helm. Malformed and oversize frames are dropped (and reported as false);
    /// the socket loop ends the line on an oversize one before it gets here.
    pub fn receive(&self, generation: u64, text: &str) -> bool {
        !oversize(text) && self.receive_sized(generation, text)
    }

    /// [`Line::receive`] for a frame already known not to be [`oversize`].
    pub fn receive_sized(&self, generation: u64, text: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            return false;
        };
        let kind = v.get("type").and_then(Value::as_str);
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        // A frame may name the person it acts for; `lines.rs` checks that before using it.
        let claimed = s("personId");
        match kind {
            Some("result") => {
                let Some(id) = s("id") else { return false };
                let sender = {
                    let mut g = self.lock();
                    match g.pending.get(&id) {
                        // Only the connection the call went down may answer it.
                        Some((gen, _)) if *gen == generation => g.pending.remove(&id),
                        _ => None,
                    }
                };
                let Some((_, sender)) = sender else {
                    return false;
                };
                let outcome = if v.get("ok") == Some(&Value::Bool(true)) {
                    CallOutcome::Ok(v.get("result").cloned().unwrap_or(Value::Null))
                } else {
                    CallOutcome::Err {
                        text: s("error").unwrap_or_else(|| "Helm refused the call.".into()),
                        changed: v.get("changed").and_then(Value::as_str) != Some("no"),
                    }
                };
                let _ = sender.send(outcome);
                true
            }
            Some("sharing") => {
                let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
                self.set_sharing(Sharing {
                    chats: flag("chats"),
                    transcripts: flag("transcripts"),
                    messages: flag("messages"),
                });
                true
            }
            Some("peer") => match (v.get("id"), s("op")) {
                (Some(id), Some(op)) if id.is_string() || id.is_number() => {
                    let args = match v.get("args") {
                        Some(a) if a.is_object() => a.clone(),
                        _ => json!({}),
                    };
                    self.upstream
                        .send((
                            None,
                            Upstream::Peer {
                                id: id.clone(),
                                op,
                                args,
                            },
                        ))
                        .is_ok()
                }
                _ => false,
            },
            Some("telegram_ack") => match s("id") {
                Some(id) => {
                    self.bump();
                    self.upstream
                        .send((claimed, Upstream::TelegramAck(id)))
                        .is_ok()
                }
                None => false,
            },
            Some("telegram_alert_ack") => match s("id") {
                Some(id) => self
                    .upstream
                    .send((claimed, Upstream::TelegramAlertAck(id)))
                    .is_ok(),
                None => false,
            },
            Some("telegram_group_ack") => match s("id") {
                Some(id) => self
                    .upstream
                    .send((claimed, Upstream::TelegramGroupAck(id)))
                    .is_ok(),
                None => false,
            },
            Some("telegram_status") => match s("text") {
                Some(t) => {
                    self.bump();
                    self.upstream
                        .send((claimed, Upstream::TelegramStatus(t)))
                        .is_ok()
                }
                None => false,
            },
            Some("telegram_final") => match s("text") {
                Some(t) => {
                    self.bump();
                    self.upstream
                        .send((claimed, Upstream::TelegramFinal(t)))
                        .is_ok()
                }
                None => false,
            },
            Some("telegram_notify") => match s("text") {
                Some(t) => {
                    self.bump();
                    self.upstream
                        .send((claimed, Upstream::TelegramNotify(t)))
                        .is_ok()
                }
                None => false,
            },
            Some("telegram_ask") => {
                // Telegram refuses an empty message or button, so such an ask is malformed.
                let options: Option<Vec<String>> = v
                    .get("options")
                    .and_then(Value::as_array)
                    .and_then(|a| a.iter().map(|o| o.as_str().map(str::to_owned)).collect());
                match (s("id"), s("text"), options) {
                    (Some(id), Some(text), Some(options))
                        if valid_ask_id(&id)
                            && !text.trim().is_empty()
                            && (1..=4).contains(&options.len())
                            && options.iter().all(|o| !o.trim().is_empty()) =>
                    {
                        self.bump();
                        self.upstream
                            .send((claimed, Upstream::TelegramAsk { id, text, options }))
                            .is_ok()
                    }
                    _ => false,
                }
            }
            Some("telegram_ask_done") => match (s("id"), s("text")) {
                (Some(id), Some(text)) => self
                    .upstream
                    .send((claimed, Upstream::TelegramAskDone { id, text }))
                    .is_ok(),
                _ => false,
            },
            // The voice reply frames carry the lane they answer: none or `voice` is the phone's,
            // `speaker` a room speaker's, anything else is dropped. The lanes get their own
            // variants, so one lane's bridge can never see the other's reply.
            Some("voice_ack") => match (Lane::of(&v), s("id")) {
                (Lane::Other, _) => false,
                (lane, Some(id)) => {
                    self.bump();
                    let up = match lane {
                        Lane::Speaker => Upstream::SpeakerAck(id),
                        _ => Upstream::VoiceAck(id),
                    };
                    self.upstream.send((claimed, up)).is_ok()
                }
                _ => false,
            },
            Some("voice_status") => match (Lane::of(&v), s("turn"), s("text")) {
                (Lane::Other, _, _) => false,
                (lane, Some(turn), Some(text)) => {
                    let text = text.chars().take(MAX_STATUS_CHARS).collect();
                    let up = match lane {
                        Lane::Speaker => Upstream::SpeakerStatus { turn, text },
                        _ => Upstream::VoiceStatus { turn, text },
                    };
                    self.upstream.send((claimed, up)).is_ok()
                }
                _ => false,
            },
            // A speaker's attachment is dropped: it has no screen to show it on.
            Some("voice_attachment") => match (Lane::of(&v), Attachment::parse(&v)) {
                (Lane::Phone, Some(a)) => self
                    .upstream
                    .send((claimed, Upstream::VoiceAttachment(a)))
                    .is_ok(),
                _ => false,
            },
            Some("voice_final") => match (Lane::of(&v), ReplyIn::parse(&v, false)) {
                (Lane::Other, _) | (_, None) => false,
                (lane, Some(r)) => {
                    self.bump();
                    let up = match lane {
                        Lane::Speaker => Upstream::SpeakerFinal(r),
                        _ => Upstream::VoiceFinal(r),
                    };
                    self.upstream.send((claimed, up)).is_ok()
                }
            },
            // News Helm starts is the phone's alone: unprompted speech in a room is not offered.
            Some("voice_notify") => match (Lane::of(&v), ReplyIn::parse(&v, true)) {
                (Lane::Phone, Some(r)) => {
                    self.bump();
                    self.upstream
                        .send((claimed, Upstream::VoiceNotify(r)))
                        .is_ok()
                }
                _ => false,
            },
            // The Spanish view is the phone's alone, like news: a frame marked for a speaker is
            // dropped. A rendering is cut off at 64 KiB, and a message id must be a valid one.
            Some("voice_es") => match (Lane::of(&v), s("id"), v.get("rendering")) {
                (Lane::Phone, Some(id), Some(rendering))
                    if valid_id(&id) && rendering.is_object() && text.len() <= MAX_ES_FRAME =>
                {
                    self.upstream
                        .send((
                            claimed,
                            Upstream::VoiceEs {
                                id,
                                rendering: rendering.clone(),
                            },
                        ))
                        .is_ok()
                }
                _ => false,
            },
            Some("voice_es_state") => {
                match (Lane::of(&v), v.get("active").and_then(Value::as_bool)) {
                    (Lane::Phone, Some(active)) => self
                        .upstream
                        .send((
                            claimed,
                            Upstream::VoiceEsState {
                                active,
                                until: v.get("until").and_then(Value::as_i64),
                            },
                        ))
                        .is_ok(),
                    _ => false,
                }
            }
            Some("voice_es_span") => {
                let cut = |k: &str| {
                    s(k).map(|t| t.chars().take(MAX_ES_SPAN_CHARS).collect::<String>())
                        .filter(|t| !t.trim().is_empty())
                };
                match (Lane::of(&v), s("request"), cut("text"), cut("error")) {
                    (Lane::Phone, Some(request), text, error)
                        if valid_request(&request) && (text.is_some() || error.is_some()) =>
                    {
                        self.upstream
                            .send((
                                claimed,
                                Upstream::VoiceEsSpan {
                                    request,
                                    text,
                                    error,
                                },
                            ))
                            .is_ok()
                    }
                    _ => false,
                }
            }
            // The person's AI choice, changed on the PC. The values are checked where the choice
            // is kept; this only reads the shape.
            Some("voice_ai_set") => {
                let field = |k: &str| match v.get(k) {
                    None | Some(Value::Null) => Some(None),
                    Some(Value::String(t)) => Some(Some(t.clone())),
                    Some(_) => None,
                };
                match (
                    field("model"),
                    field("effort"),
                    v.get("at").and_then(Value::as_i64),
                ) {
                    (Some(model), Some(effort), Some(at)) => self
                        .upstream
                        .send((claimed, Upstream::VoiceAiSet { model, effort, at }))
                        .is_ok(),
                    _ => false,
                }
            }
            // The models and efforts the PC offers: entries that are not `{id, name}` text are
            // skipped and the list is cut at the most the hub keeps.
            Some("voice_ai_options") => match v.get("options").and_then(Value::as_array) {
                Some(list) => {
                    let options = list
                        .iter()
                        .filter_map(|o| {
                            let id = o.get("id").and_then(Value::as_str)?;
                            let name = o.get("name").and_then(Value::as_str).unwrap_or("");
                            ai_option(id, name)
                        })
                        .take(MAX_AI_OPTIONS)
                        .collect();
                    let efforts = v
                        .get("efforts")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .filter(|e| valid_ai_effort_name(e))
                                .map(str::to_owned)
                                .take(MAX_AI_EFFORTS)
                                .collect()
                        })
                        .unwrap_or_default();
                    self.upstream
                        .send((claimed, Upstream::VoiceAiOptions { options, efforts }))
                        .is_ok()
                }
                None => false,
            },
            Some("device") => match (s("uid"), s("name")) {
                (Some(uid), Some(name)) => {
                    let alerts = v.get("alerts").and_then(Value::as_bool);
                    self.takes_alerts
                        .store(alerts.unwrap_or(false), Ordering::SeqCst);
                    let people = match v.get("people") {
                        None => Some(Vec::new()),
                        Some(Value::Null) => Some(Vec::new()),
                        // A malformed entry is skipped, not fatal: the rest of the announcement
                        // (uid, name, run and the good entries) still stands.
                        Some(Value::Array(list)) => Some(
                            list.iter()
                                .filter_map(|p| {
                                    Some(DeviceClaim {
                                        person_id: p
                                            .get("personId")
                                            .and_then(Value::as_str)?
                                            .to_owned(),
                                        telegram: p
                                            .get("telegram")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false),
                                        voice: p
                                            .get("voice")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false),
                                        speaker: p
                                            .get("speaker")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false),
                                        stand_in: p
                                            .get("standIn")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false),
                                    })
                                })
                                .collect(),
                        ),
                        Some(_) => None,
                    };
                    match people {
                        Some(people) => self
                            .upstream
                            .send((
                                None,
                                Upstream::Device {
                                    uid,
                                    name,
                                    run: v.get("run").and_then(Value::as_bool).unwrap_or(false),
                                    people,
                                },
                            ))
                            .is_ok(),
                        None => false,
                    }
                }
                _ => false,
            },
            Some("person_ensure") => match (v.get("id"), s("name")) {
                (Some(id), Some(name)) if id.is_string() || id.is_number() => self
                    .upstream
                    .send((
                        None,
                        Upstream::PersonEnsure {
                            id: id.clone(),
                            name,
                        },
                    ))
                    .is_ok(),
                _ => false,
            },
            Some("route_pin") => match (s("personId"), s("channel")) {
                (Some(person_id), Some(channel)) => self
                    .upstream
                    .send((
                        None,
                        Upstream::RoutePin {
                            id: v.get("id").cloned().unwrap_or(Value::Null),
                            person_id,
                            channel,
                            clear: v.get("clear").and_then(Value::as_bool).unwrap_or(false),
                            machine: s("machine").filter(|m| !m.trim().is_empty()),
                            show: v.get("show").and_then(Value::as_bool).unwrap_or(false),
                        },
                    ))
                    .is_ok(),
                _ => false,
            },
            Some(op @ ("tg_link" | "tg_unlink" | "tg_status")) => {
                match (v.get("id"), s("personId")) {
                    (Some(id), Some(person_id)) if id.is_string() || id.is_number() => self
                        .upstream
                        .send((
                            None,
                            Upstream::TgAdmin {
                                id: id.clone(),
                                op: op.strip_prefix("tg_").unwrap_or(op).to_owned(),
                                person_id,
                            },
                        ))
                        .is_ok(),
                    _ => false,
                }
            }
            // Anything with an id is passed on, so a malformed ask is answered with why rather than
            // left to time out.
            Some("tg_group") => match v.get("id") {
                Some(id) if id.is_string() || id.is_number() => {
                    let num = |k: &str| match v.get(k) {
                        None | Some(Value::Null) => None,
                        Some(n) => Some(n.as_i64().unwrap_or(0)),
                    };
                    let group_id = match v.get("groupId") {
                        Some(Value::Number(n)) => n.to_string(),
                        _ => s("groupId").unwrap_or_default(),
                    };
                    self.upstream
                        .send((
                            None,
                            Upstream::TgGroup {
                                id: id.clone(),
                                op: s("op").unwrap_or_default(),
                                person_id: s("personId").unwrap_or_default(),
                                group_id,
                                text: s("text"),
                                reply_to: num("replyTo"),
                                message_id: num("messageId"),
                                emoji: s("emoji"),
                            },
                        ))
                        .is_ok()
                }
                _ => false,
            },
            // An upload to a phone. The frame is validated here only as far as its shape goes —
            // kind, a sane name, base64-shaped text; the bytes are decoded and weighed in
            // `telegram.rs`, before anything is asked of the Bot API. A malformed one is dropped
            // like any other bad frame: the asking PC learns by its own wait that this hub did
            // not take it.
            Some("tg_file") => match (
                v.get("id"),
                s("kind"),
                s("name").and_then(|n| file_name(&n)),
                s("data"),
            ) {
                (Some(id), Some(kind), Some(name), Some(data))
                    if (id.is_string() || id.is_number())
                        && matches!(kind.as_str(), "photo" | "video" | "document")
                        && looks_base64(&data) =>
                {
                    self.upstream
                        .send((
                            claimed,
                            Upstream::TgFile {
                                id: id.clone(),
                                kind,
                                name,
                                media_type: s("mediaType").unwrap_or_default(),
                                caption: s("caption").unwrap_or_default(),
                                data,
                            },
                        ))
                        .is_ok()
                }
                _ => false,
            },
            // A send, edit, pin, unpin or delete on a private chat. Anything with an id is
            // passed on, so a bad op or a missing message number is answered with why rather
            // than left to time out; what the Bot API's own arguments must be is checked
            // there. A frame with no id is dropped: there is nothing to answer it on.
            Some("tg_message") => match v.get("id") {
                Some(id) if id.is_string() || id.is_number() => {
                    let num = |k: &str| match v.get(k) {
                        None | Some(Value::Null) => None,
                        Some(n) => Some(n.as_i64().unwrap_or(0)),
                    };
                    self.upstream
                        .send((
                            claimed,
                            Upstream::TgMessage {
                                id: id.clone(),
                                op: s("op").unwrap_or_default(),
                                text: s("text"),
                                reply_to: num("replyTo"),
                                silent: v.get("silent").and_then(Value::as_bool).unwrap_or(false),
                                message_id: num("messageId"),
                            },
                        ))
                        .is_ok()
                }
                _ => false,
            },
            Some("dev") => match (v.get("id"), s("to"), s("op")) {
                (Some(id), Some(to), Some(op)) if id.is_string() || id.is_number() => {
                    let args = match v.get("args") {
                        Some(a) if a.is_object() => a.clone(),
                        _ => json!({}),
                    };
                    let persons = match v.get("as") {
                        None | Some(Value::Null) => Some(Vec::new()),
                        Some(Value::Array(list)) => {
                            list.iter().map(|p| p.as_str().map(str::to_owned)).collect()
                        }
                        Some(_) => None,
                    };
                    match persons {
                        Some(persons) => self
                            .upstream
                            .send((
                                None,
                                Upstream::Dev {
                                    id: id.clone(),
                                    to,
                                    op,
                                    args,
                                    size: text.len(),
                                    persons,
                                },
                            ))
                            .is_ok(),
                        // A call whose `as` list is malformed is answered, not swallowed: the
                        // caller waits for a `dev_result` either way, so silence is a timeout.
                        None => self.send_on(
                            generation,
                            &crate::devices::error_frame(
                                id,
                                "bad_request",
                                "The `as` list must be a list of person ids as text.",
                            ),
                        ),
                    }
                }
                _ => false,
            },
            Some("dev_result") => {
                let Some(id) = s("id") else { return false };
                let Some(sender) = self.take_pending(&id, generation) else {
                    return false;
                };
                let outcome = if text.len() > MAX_DEV_FRAME {
                    CallOutcome::Err {
                        text: TOO_LARGE.into(),
                        changed: true,
                    }
                } else {
                    CallOutcome::Ok(v.clone())
                };
                let _ = sender.send(outcome);
                true
            }
            Some("dev_push") => match (s("to"), v.get("sub"), v.get("seq"), v.get("event")) {
                (Some(to), Some(sub), Some(seq), Some(event)) if text.len() <= MAX_DEV_FRAME => {
                    self.upstream
                        .send((
                            None,
                            Upstream::DevPush {
                                to,
                                sub: sub.clone(),
                                seq: seq.clone(),
                                event: event.clone(),
                            },
                        ))
                        .is_ok()
                }
                _ => false,
            },
            Some(
                kind @ ("ix_hello" | "ix_manifest" | "ix_put" | "ix_delete" | "ix_pending"
                | "ix_vectors"),
            ) => match v.get("id") {
                Some(id) if id.is_string() || id.is_number() => self
                    .upstream
                    .send((
                        None,
                        Upstream::Ix {
                            kind: kind.to_owned(),
                            id: id.clone(),
                            frame: v.clone(),
                            size: text.len(),
                        },
                    ))
                    .is_ok(),
                _ => false,
            },
            Some("ix_embedded" | "ix_trace_result") => {
                let Some(id) = s("id") else { return false };
                let Some(sender) = self.take_pending(&id, generation) else {
                    return false;
                };
                let _ = sender.send(CallOutcome::Ok(v.clone()));
                true
            }
            Some("kn_pull") => match v.get("id") {
                Some(id) if id.is_string() || id.is_number() => self
                    .upstream
                    .send((
                        None,
                        Upstream::KnPull {
                            id: id.clone(),
                            since: v.get("since").and_then(Value::as_i64).unwrap_or(0).max(0),
                            limit: v
                                .get("limit")
                                .and_then(Value::as_u64)
                                .map_or(200, |n| n.clamp(1, 200) as usize),
                        },
                    ))
                    .is_ok(),
                _ => false,
            },
            Some("kn_put") => match (v.get("id"), s("layer"), s("path")) {
                (Some(id), Some(layer), Some(path)) if id.is_string() || id.is_number() => self
                    .upstream
                    .send((
                        None,
                        Upstream::KnPut {
                            id: id.clone(),
                            layer,
                            path,
                            base_seq: v.get("baseSeq").and_then(Value::as_i64).unwrap_or(0),
                            sha256: s("sha256").unwrap_or_default(),
                            deleted: v.get("deleted").and_then(Value::as_bool).unwrap_or(false),
                            body: s("body"),
                        },
                    ))
                    .is_ok(),
                _ => false,
            },
            Some("speech_beat") => match v.get("up").and_then(Value::as_bool) {
                Some(up) => self
                    .upstream
                    .send((
                        None,
                        Upstream::SpeechBeat {
                            up,
                            // The machine's own words; kept short, like every other free text.
                            detail: s("detail").map(|d| crate::telegram::cut(&d, 200)),
                        },
                    ))
                    .is_ok(),
                None => false,
            },
            _ => false,
        }
    }

    /// The caller waiting on `id`, if the connection of `generation` is the one the call went
    /// down.
    fn take_pending(&self, id: &str, generation: u64) -> Option<oneshot::Sender<CallOutcome>> {
        let mut g = self.lock();
        match g.pending.get(id) {
            Some((gen, _)) if *gen == generation => g.pending.remove(id).map(|(_, s)| s),
            _ => None,
        }
    }
}

impl Route for Line {
    fn is_up(&self) -> bool {
        Line::is_up(self)
    }

    fn generation(&self) -> Option<u64> {
        Line::generation(self)
    }

    fn send(&self, frame: &Value) -> bool {
        Line::send(self, frame)
    }
}

fn dropped_text() -> String {
    "The line to Helm dropped during the call; it may or may not have run. Check the current \
     state before trying again."
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(rx: &mut mpsc::UnboundedReceiver<String>) -> Vec<Value> {
        let mut out = vec![];
        while let Ok(f) = rx.try_recv() {
            out.push(serde_json::from_str(&f).unwrap());
        }
        out
    }

    #[tokio::test]
    async fn a_call_with_no_line_sends_nothing() {
        let (line, _up) = Line::new();
        assert!(!line.is_up());
        let out = line
            .call("remote", "app_list_chats", &json!({}), None)
            .await;
        assert_eq!(out, CallOutcome::Offline);
    }

    #[tokio::test]
    async fn a_call_is_answered_by_its_own_line_only() {
        let (line, _up) = Line::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let gen = line.attach(tx);
        assert_eq!(frames(&mut rx)[0]["type"], "welcome");
        let line = std::sync::Arc::new(line);
        let l2 = line.clone();
        let task =
            tokio::spawn(
                async move { l2.call("remote", "app_list_chats", &json!({}), None).await },
            );
        tokio::task::yield_now().await;
        let call = loop {
            if let Some(f) = frames(&mut rx).pop() {
                break f;
            }
            tokio::task::yield_now().await;
        };
        assert_eq!(call["type"], "call");
        assert_eq!(call["client"], "remote");
        assert!(
            call.get("scope").is_none(),
            "an ordinary call carries no scope"
        );
        let id = call["id"].as_str().unwrap().to_owned();
        // A stale generation cannot answer.
        let answer =
            json!({"type": "result", "id": id, "ok": true, "result": {"n": 1}}).to_string();
        assert!(!line.receive(gen + 7, &answer));
        assert!(line.receive(gen, &answer));
        assert_eq!(task.await.unwrap(), CallOutcome::Ok(json!({"n": 1})));
    }

    #[tokio::test]
    async fn a_dropped_line_answers_waiting_calls_as_unknown() {
        let (line, _up) = Line::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        let gen = line.attach(tx);
        let line = std::sync::Arc::new(line);
        let l2 = line.clone();
        let task =
            tokio::spawn(async move { l2.call("remote", "app_stop_chat", &json!({}), None).await });
        tokio::task::yield_now().await;
        line.detach(gen);
        assert!(matches!(task.await.unwrap(), CallOutcome::Unknown(_)));
        assert!(!line.is_up());
    }

    #[tokio::test]
    async fn a_refusal_that_changed_nothing_says_so() {
        let (line, _up) = Line::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let gen = line.attach(tx);
        let line = std::sync::Arc::new(line);
        let l2 = line.clone();
        let task = tokio::spawn(async move { l2.call("remote", "app_x", &json!({}), None).await });
        let call = loop {
            if let Some(f) = frames(&mut rx).into_iter().find(|f| f["type"] == "call") {
                break f;
            }
            tokio::task::yield_now().await;
        };
        let r = json!({"type": "result", "id": call["id"], "ok": false, "error": "denied", "changed": "no"});
        assert!(line.receive(gen, &r.to_string()));
        assert_eq!(
            task.await.unwrap(),
            CallOutcome::Err {
                text: "denied".into(),
                changed: false
            }
        );
    }

    #[tokio::test]
    async fn telegram_frames_go_upstream_and_junk_is_dropped() {
        let (line, mut up) = Line::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        let gen = line.attach(tx);
        assert!(line.receive(gen, r#"{"type":"telegram_status","text":"Running tests"}"#));
        assert!(line.receive(gen, r#"{"type":"telegram_final","text":"Done"}"#));
        assert!(line.receive(gen, r#"{"type":"telegram_ack","id":"m1"}"#));
        assert!(line.receive(gen, r#"{"type":"telegram_notify","text":"Build finished"}"#));
        let id = "0123456789abcdef";
        let ask = |id: &str, options: Value| {
            json!({"type": "telegram_ask", "id": id, "text": "Run it?", "options": options})
                .to_string()
        };
        assert!(line.receive(gen, &ask(id, json!(["Allow", "Deny"]))));
        assert!(line.receive(
            gen,
            &json!({"type": "telegram_ask_done", "id": id, "text": "Allowed in Helm"}).to_string()
        ));
        // A bad id, no options, too many, an empty or a non-string option: dropped.
        let long = "a".repeat(33);
        for (id, options) in [
            ("0123456789ABCDEF", json!(["Allow"])),
            ("0123456789abcde", json!(["Allow"])),
            (long.as_str(), json!(["Allow"])),
            (id, json!([])),
            (id, json!(["1", "2", "3", "4", "5"])),
            (id, json!(["Allow", " "])),
            (id, json!(["Allow", 2])),
            (id, json!("Allow")),
        ] {
            assert!(
                !line.receive(gen, &ask(id, options.clone())),
                "{id} {options}"
            );
        }
        assert!(!line.receive(gen, "not json"));
        assert!(!line.receive(gen, r#"{"type":"call","id":"x"}"#));
        assert_eq!(
            up.try_recv().unwrap(),
            (None, Upstream::TelegramStatus("Running tests".into()))
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (None, Upstream::TelegramFinal("Done".into()))
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (None, Upstream::TelegramAck("m1".into()))
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (None, Upstream::TelegramNotify("Build finished".into()))
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (
                None,
                Upstream::TelegramAsk {
                    id: id.into(),
                    text: "Run it?".into(),
                    options: vec!["Allow".into(), "Deny".into()]
                }
            )
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (
                None,
                Upstream::TelegramAskDone {
                    id: id.into(),
                    text: "Allowed in Helm".into()
                }
            )
        );
        // A frame may name the person it is for; it comes up beside it, unverified.
        assert!(line.receive(
            gen,
            r#"{"type":"telegram_final","text":"as Sam","personId":"7"}"#
        ));
        assert_eq!(
            up.try_recv().unwrap(),
            (Some("7".into()), Upstream::TelegramFinal("as Sam".into()))
        );
        // The group frames: an acknowledgement named with its person, and an ask to speak, whose
        // bad parts still come up so it can be answered with why.
        assert!(line.receive(
            gen,
            r#"{"type":"telegram_group_ack","id":"g1","personId":"7"}"#
        ));
        assert_eq!(
            up.try_recv().unwrap(),
            (Some("7".into()), Upstream::TelegramGroupAck("g1".into()))
        );
        assert!(!line.receive(gen, r#"{"type":"telegram_group_ack"}"#));
        for (frame, want) in [
            (
                json!({"type": "tg_group", "id": "r1", "op": "send", "personId": "7",
                       "groupId": "-100200", "text": "hi", "replyTo": 12}),
                ("send", "-100200", Some("hi"), Some(12), None, None),
            ),
            (
                json!({"type": "tg_group", "id": 5, "op": "react", "personId": "7",
                       "groupId": -100200, "messageId": 12, "emoji": ""}),
                ("react", "-100200", None, None, Some(12), Some("")),
            ),
            (
                json!({"type": "tg_group", "id": "r3", "messageId": "twelve"}),
                ("", "", None, None, Some(0), None),
            ),
        ] {
            assert!(line.receive(gen, &frame.to_string()), "{frame}");
            let (claimed, got) = up.try_recv().unwrap();
            assert_eq!(claimed, None, "{frame}");
            let Upstream::TgGroup {
                id,
                op,
                group_id,
                text,
                reply_to,
                message_id,
                emoji,
                ..
            } = got
            else {
                panic!("{frame} came up as {got:?}");
            };
            assert_eq!(id, frame["id"]);
            assert_eq!(
                (
                    op.as_str(),
                    group_id.as_str(),
                    text.as_deref(),
                    reply_to,
                    message_id,
                    emoji.as_deref()
                ),
                want,
                "{frame}"
            );
        }
        assert!(!line.receive(gen, r#"{"type":"tg_group","op":"send"}"#));
        assert!(up.try_recv().is_err(), "nothing malformed went upstream");
        // The message frames: every op comes up named with its person and with its parts; a bad
        // op or a malformed message number still comes up so it can be answered with why.
        let long = "x".repeat(4001);
        for (frame, who, want) in [
            (
                json!({"type": "tg_message", "id": "m1", "personId": "7", "op": "send",
                       "text": "hi", "replyTo": 12, "silent": true}),
                Some("7"),
                ("send", Some("hi"), Some(12), true, None),
            ),
            (
                json!({"type": "tg_message", "id": 5, "op": "edit", "messageId": 12,
                       "text": "ho"}),
                None,
                ("edit", Some("ho"), None, false, Some(12)),
            ),
            (
                json!({"type": "tg_message", "id": "m3", "op": "pin", "messageId": 12}),
                None,
                ("pin", None, None, false, Some(12)),
            ),
            (
                json!({"type": "tg_message", "id": "m4", "op": "unpin"}),
                None,
                ("unpin", None, None, false, None),
            ),
            (
                json!({"type": "tg_message", "id": "m5", "op": "delete", "messageId": 12}),
                None,
                ("delete", None, None, false, Some(12)),
            ),
            (
                json!({"type": "tg_message", "id": "m6", "op": "frobnicate"}),
                None,
                ("frobnicate", None, None, false, None),
            ),
            (
                json!({"type": "tg_message", "id": "m7", "op": "edit",
                       "messageId": "twelve", "text": long.as_str()}),
                None,
                ("edit", Some(long.as_str()), None, false, Some(0)),
            ),
        ] {
            assert!(line.receive(gen, &frame.to_string()), "{frame}");
            let (claimed, got) = up.try_recv().unwrap();
            assert_eq!(claimed.as_deref(), who, "{frame}");
            let Upstream::TgMessage {
                id,
                op,
                text,
                reply_to,
                silent,
                message_id,
            } = got
            else {
                panic!("{frame} came up as {got:?}");
            };
            assert_eq!(id, frame["id"]);
            assert_eq!(
                (op.as_str(), text.as_deref(), reply_to, silent, message_id),
                want,
                "{frame}"
            );
        }
        // A frame with no id is dropped: there is nothing to answer it on.
        assert!(!line.receive(gen, r#"{"type":"tg_message","op":"send","text":"hi"}"#));
    }

    #[tokio::test]
    async fn a_tg_file_frame_is_validated_and_only_files_run_long() {
        let (line, mut up) = Line::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        let gen = line.attach(tx);
        // A small, well-formed upload comes up named with its person and with a safe basename:
        // the path it traveled is cut away.
        assert!(line.receive(
            gen,
            r#"{"type":"tg_file","id":"f1","personId":"7","kind":"photo",
                "name":"C:\\temp\\..\\the photo.png","mediaType":"image/png",
                "data":"aGVsbG8=","caption":"look"}"#
        ));
        let (claimed, got) = up.try_recv().unwrap();
        assert_eq!(claimed.as_deref(), Some("7"));
        assert_eq!(
            got,
            Upstream::TgFile {
                id: json!("f1"),
                kind: "photo".into(),
                name: "the photo.png".into(),
                media_type: "image/png".into(),
                caption: "look".into(),
                data: "aGVsbG8=".into(),
            }
        );

        // A missing id, a kind the Bot API has no method for, a name with nothing left after
        // the path and control characters are stripped, and payload text outside the base64
        // alphabet (or empty): none of them goes upstream.
        for frame in [
            json!({"type": "tg_file", "kind": "photo", "name": "a.png", "data": "aGk="}),
            json!({"type": "tg_file", "id": "f2", "kind": "sticker", "name": "a.png", "data": "aGk="}),
            json!({"type": "tg_file", "id": "f3", "kind": "photo", "data": "aGk="}),
            json!({"type": "tg_file", "id": "f4", "kind": "photo", "name": "  ", "data": "aGk="}),
            json!({"type": "tg_file", "id": "f5", "kind": "photo", "name": "\u{7}\u{8}", "data": "aGk="}),
            json!({"type": "tg_file", "id": "f6", "kind": "video", "name": "a.mp4", "data": ""}),
            json!({"type": "tg_file", "id": "f7", "kind": "document", "name": "a.pdf", "data": "!!!"}),
        ] {
            assert!(!line.receive(gen, &frame.to_string()), "{frame}");
        }
        // A very long name is kept as a basename of at most 200 characters.
        let long_name = "n".repeat(300);
        assert!(line.receive(
            gen,
            &json!({"type": "tg_file", "id": "f8", "kind": "document",
                    "name": format!("{long_name}.pdf"), "data": "aGk="})
            .to_string()
        ));
        let Upstream::TgFile { name, .. } = up.try_recv().unwrap().1 else {
            panic!("the long-named file did not come up");
        };
        assert_eq!(
            name.chars().count(),
            200,
            "cut to the cap, not dropped: {name}"
        );

        // The size rules. Past the ordinary ceiling only a `tg_file` gets through: another type
        // that large is still refused exactly as before, a file frame of that size comes up, and
        // one past even the file ceiling is refused whole. The oversized non-file frame is well
        // formed and would otherwise be accepted (a plain notify with long text), so the refusal
        // proves the size guard itself, not the JSON parse.
        let pad = "x".repeat(MAX_FRAME + 8);
        assert!(
            !line.receive(
                gen,
                &json!({"type": "telegram_notify", "text": pad}).to_string()
            ),
            "another frame type over MAX_FRAME is still refused"
        );
        assert!(
            up.try_recv().is_err(),
            "the oversized notify never went upstream"
        );
        let mid = "A".repeat(5 * 1024 * 1024);
        assert!(
            line.receive(
                gen,
                &json!({"type": "tg_file", "id": "f9", "kind": "document",
                    "name": "mid.bin", "data": mid})
                .to_string()
            ),
            "a file frame past MAX_FRAME is accepted"
        );
        assert!(up.try_recv().is_ok());
        let huge = "A".repeat(MAX_FILE_FRAME);
        assert!(
            !line.receive(
                gen,
                &json!({"type": "tg_file", "id": "f10", "kind": "document",
                        "name": "huge.bin", "data": huge})
                .to_string()
            ),
            "a file frame past the file ceiling is refused whole"
        );
        assert!(up.try_recv().is_err(), "nothing refused went upstream");

        // The type check before the parse reads the real `type` wherever it sits, and only that.
        let big = "A".repeat(MAX_FRAME);
        for (frame, over, why) in [
            (
                format!(r#"{{"type":"telegram_notify","text":"{big}"}}"#),
                true,
                "notify",
            ),
            (
                format!(r#"{{"data":"{big}","type":"tg_file"}}"#),
                false,
                "type last",
            ),
            (
                format!(r#"{{"type":"tg_file","data":"{big}"}}"#),
                false,
                "type first",
            ),
            (
                format!(r#"{{"type":"x","data":"\"type\":\"tg_file\" {big}"}}"#),
                true,
                "in a value",
            ),
            (format!(r#"{{"data":"{big}"}}"#), true, "no type"),
            (
                format!(r#"{{"type":"tg_file","data":"{big}""#),
                true,
                "cut short",
            ),
            (
                r#"{"type":"telegram_notify","text":"short"}"#.to_owned(),
                false,
                "small",
            ),
        ] {
            assert_eq!(oversize(&frame), over, "{why}");
        }
    }

    #[tokio::test]
    async fn voice_frames_go_upstream_and_junk_is_dropped() {
        let (line, mut up) = Line::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        let gen = line.attach(tx);
        let reply = |frame_type: &str, extra: Value| {
            let mut v = json!({
                "type": frame_type, "id": "reply-0001", "turn": "turn-0001",
                "mode": "conversation", "text": "Synthetic.", "attachments": 1
            });
            for (k, x) in extra.as_object().unwrap() {
                v[k] = x.clone();
            }
            v.to_string()
        };
        let attachment = json!({
            "type": "voice_attachment", "reply": "reply-0001", "n": 1, "kind": "link",
            "title": "The page", "url": "https://example.test/p"
        });
        assert!(line.receive(gen, r#"{"type":"voice_ack","id":"turn-0001"}"#));
        assert!(line.receive(
            gen,
            r#"{"type":"voice_status","turn":"turn-0001","text":"Thinking"}"#
        ));
        assert!(line.receive(gen, &attachment.to_string()));
        assert!(line.receive(gen, &reply("voice_final", json!({}))));
        assert!(line.receive(
            gen,
            &reply(
                "voice_notify",
                json!({"turn": null, "about": {"chat": "Build"}})
            )
        ));
        // A missing id, a bad mode, an answer with no turn, a link that is not https, an empty
        // text: dropped.
        assert!(!line.receive(gen, r#"{"type":"voice_ack"}"#));
        assert!(!line.receive(gen, r#"{"type":"voice_status","turn":"turn-0001"}"#));
        assert!(!line.receive(gen, &reply("voice_final", json!({"mode": "loud"}))));
        assert!(!line.receive(gen, &reply("voice_final", json!({"turn": null}))));
        assert!(!line.receive(gen, &reply("voice_final", json!({"text": " "}))));
        let insecure = attachment.to_string().replace("https://", "http://");
        assert!(!line.receive(gen, &insecure));
        assert_eq!(
            up.try_recv().unwrap(),
            (None, Upstream::VoiceAck("turn-0001".into()))
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (
                None,
                Upstream::VoiceStatus {
                    turn: "turn-0001".into(),
                    text: "Thinking".into()
                }
            )
        );
        let (_, Upstream::VoiceAttachment(a)) = up.try_recv().unwrap() else {
            panic!("expected the attachment");
        };
        assert_eq!(
            (a.reply.as_str(), a.n, a.kind.as_str()),
            ("reply-0001", 1, "link")
        );
        let (_, Upstream::VoiceFinal(f)) = up.try_recv().unwrap() else {
            panic!("expected the answer");
        };
        assert_eq!((f.turn.as_deref(), f.attachments), (Some("turn-0001"), 1));
        let (_, Upstream::VoiceNotify(n)) = up.try_recv().unwrap() else {
            panic!("expected the news");
        };
        assert_eq!((n.turn, n.about.as_deref()), (None, Some("Build")));
        assert!(up.try_recv().is_err(), "nothing malformed went upstream");
        assert!(Upstream::VoiceAck(String::new()).is_voice());
        assert!(!Upstream::TelegramAck(String::new()).is_voice());

        // The lane a reply names decides which bridge it can reach: none or `voice` the phone's,
        // `speaker` a room speaker's (its own variants), anything else is dropped. A speaker's
        // attachment and news are dropped too.
        let lane = |frame_type: &str, lane: Value| {
            let mut v: Value = serde_json::from_str(&reply(frame_type, json!({}))).unwrap();
            v["lane"] = lane;
            v.to_string()
        };
        assert!(line.receive(
            gen,
            r#"{"type":"voice_ack","id":"turn-0002","lane":"speaker","personId":"4"}"#
        ));
        assert!(line.receive(
            gen,
            r#"{"type":"voice_status","turn":"turn-0002","text":"Looking","lane":"speaker"}"#
        ));
        assert!(line.receive(gen, &lane("voice_final", json!("speaker"))));
        assert!(line.receive(gen, &lane("voice_final", json!("voice"))));
        assert!(line.receive(gen, r#"{"type":"voice_ack","id":"turn-0003","lane":null}"#));
        for bad in [
            r#"{"type":"voice_ack","id":"turn-0004","lane":"kitchen"}"#.to_owned(),
            r#"{"type":"voice_ack","id":"turn-0004","lane":7}"#.to_owned(),
            r#"{"type":"voice_status","turn":"turn-0004","text":"x","lane":"phone"}"#.to_owned(),
            lane("voice_final", json!("elsewhere")),
            lane("voice_notify", json!("speaker")),
            {
                let mut a = attachment.clone();
                a["lane"] = json!("speaker");
                a.to_string()
            },
        ] {
            assert!(!line.receive(gen, &bad), "{bad}");
        }
        let (tag, up_ack) = up.try_recv().unwrap();
        assert_eq!(
            (tag, up_ack),
            (Some("4".into()), Upstream::SpeakerAck("turn-0002".into()))
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (
                None,
                Upstream::SpeakerStatus {
                    turn: "turn-0002".into(),
                    text: "Looking".into()
                }
            )
        );
        assert!(matches!(
            up.try_recv().unwrap().1,
            Upstream::SpeakerFinal(r) if r.turn.as_deref() == Some("turn-0001")
        ));
        assert!(matches!(up.try_recv().unwrap().1, Upstream::VoiceFinal(_)));
        assert_eq!(
            up.try_recv().unwrap().1,
            Upstream::VoiceAck("turn-0003".into())
        );
        assert!(up.try_recv().is_err(), "nothing else went upstream");
        assert!(Upstream::SpeakerAck(String::new()).is_speaker());
        assert!(!Upstream::SpeakerAck(String::new()).is_voice());
        assert!(!Upstream::VoiceAck(String::new()).is_speaker());

        // The AI choice: a missing or null model or effort is Helm's usual; anything that is not
        // text, or no `at`, is dropped. A list of models keeps the good entries, cut to the most
        // the hub keeps, and the efforts that are plain words.
        assert!(line.receive(
            gen,
            r#"{"type":"voice_ai_set","model":"model-a","effort":null,"at":5,"personId":"4"}"#
        ));
        assert!(line.receive(gen, r#"{"type":"voice_ai_set","at":6}"#));
        for bad in [
            r#"{"type":"voice_ai_set","model":3,"effort":null,"at":5}"#,
            r#"{"type":"voice_ai_set","model":"a","effort":["x"],"at":5}"#,
            r#"{"type":"voice_ai_set","model":"a","effort":"low"}"#,
            r#"{"type":"voice_ai_set","model":"a","effort":"low","at":"5"}"#,
            r#"{"type":"voice_ai_options","efforts":["low"]}"#,
            r#"{"type":"voice_ai_options","options":"model-a"}"#,
        ] {
            assert!(!line.receive(gen, bad), "{bad}");
        }
        let many: Vec<Value> = (0..120)
            .map(|n| json!({"id": format!("model-{n}"), "name": format!("Model {n}")}))
            .collect();
        let mut options = vec![
            json!({"id": "", "name": "No id"}),
            json!({"name": "No id either"}),
            json!({"id": "with\nbreak", "name": "Broken"}),
            json!({"id": "plain-model"}),
        ];
        options.extend(many);
        assert!(line.receive(
            gen,
            &json!({"type": "voice_ai_options", "options": options,
                    "efforts": ["low", "high", "two words", 3, "max"]})
            .to_string()
        ));
        assert_eq!(
            up.try_recv().unwrap(),
            (
                Some("4".into()),
                Upstream::VoiceAiSet {
                    model: Some("model-a".into()),
                    effort: None,
                    at: 5
                }
            )
        );
        assert_eq!(
            up.try_recv().unwrap().1,
            Upstream::VoiceAiSet {
                model: None,
                effort: None,
                at: 6
            }
        );
        let (_, Upstream::VoiceAiOptions { options, efforts }) = up.try_recv().unwrap() else {
            panic!("expected the list of models");
        };
        assert_eq!(options.len(), MAX_AI_OPTIONS);
        assert_eq!(options[0], ("plain-model".into(), "plain-model".into()));
        assert_eq!(options[1], ("model-0".into(), "Model 0".into()));
        assert_eq!(efforts, ["low", "high", "max"]);
        let set = Upstream::VoiceAiSet {
            model: None,
            effort: None,
            at: 0,
        };
        assert!(set.is_voice() && set.takes_person() && !set.is_speaker());
        assert!(up.try_recv().is_err(), "nothing malformed went upstream");
    }

    #[tokio::test]
    async fn the_spanish_frames_go_to_the_voice_bridge_for_the_person_they_name() {
        let (line, mut up) = Line::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        let gen = line.attach(tx);
        let rendering = json!({"mode": "full", "spanish": "Hola."});
        for ok in [
            json!({"type": "voice_es", "id": "reply-0001", "rendering": rendering,
                   "personId": "4"}),
            json!({"type": "voice_es_state", "active": true, "until": 9}),
            json!({"type": "voice_es_state", "active": false, "until": null}),
            json!({"type": "voice_es_span", "request": "q", "text": "the house"}),
            json!({"type": "voice_es_span", "request": "q", "error": "No local model."}),
        ] {
            assert!(line.receive(gen, &ok.to_string()), "{ok}");
        }
        let (tag, first) = up.try_recv().unwrap();
        assert_eq!(tag.as_deref(), Some("4"));
        assert_eq!(
            first,
            Upstream::VoiceEs {
                id: "reply-0001".into(),
                rendering
            }
        );
        assert_eq!(
            up.try_recv().unwrap().1,
            Upstream::VoiceEsState {
                active: true,
                until: Some(9)
            }
        );
        assert_eq!(
            up.try_recv().unwrap().1,
            Upstream::VoiceEsState {
                active: false,
                until: None
            }
        );
        assert_eq!(
            up.try_recv().unwrap().1,
            Upstream::VoiceEsSpan {
                request: "q".into(),
                text: Some("the house".into()),
                error: None
            }
        );
        let (_, last) = up.try_recv().unwrap();
        assert!(last.is_voice() && last.takes_person() && !last.is_speaker());
        // A rendering over 64 KiB, a short id, no rendering, a room speaker's lane, no `active`
        // and an answer with neither text nor error are dropped.
        let big = json!({"type": "voice_es", "id": "reply-0001",
                         "rendering": {"spanish": "a".repeat(64 * 1024)}});
        for bad in [
            big,
            json!({"type": "voice_es", "id": "x", "rendering": {}}),
            json!({"type": "voice_es", "id": "reply-0001"}),
            json!({"type": "voice_es", "id": "reply-0001", "rendering": {}, "lane": "speaker"}),
            json!({"type": "voice_es_state"}),
            json!({"type": "voice_es_span", "request": "q"}),
        ] {
            assert!(!line.receive(gen, &bad.to_string()), "{bad}");
        }
        assert!(up.try_recv().is_err(), "nothing malformed went upstream");
    }

    #[tokio::test]
    async fn household_frames_sharing_peer_questions_and_peer_calls() {
        let (line, mut up) = Line::in_namespace(5);
        let line = std::sync::Arc::new(line);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let gen = line.attach_as(tx, json!({ "person": "Sam" }));
        assert_eq!(gen >> 32, 5, "generations carry their client's namespace");
        let welcome = frames(&mut rx).remove(0);
        assert_eq!(
            (welcome["type"].as_str(), welcome["person"].as_str()),
            (Some("welcome"), Some("Sam"))
        );

        // Nothing is shared until Helm says so; a drop takes it back.
        assert_eq!(line.sharing(), Sharing::default());
        assert!(line.receive(gen, r#"{"type":"sharing","chats":true,"messages":true}"#));
        let shared = Sharing {
            chats: true,
            transcripts: false,
            messages: true,
        };
        assert_eq!(line.sharing(), shared);
        line.detach(gen);
        assert_eq!(line.sharing(), Sharing::default());

        // A household question goes upstream with its id as sent; malformed ones are dropped.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let gen = line.attach(tx);
        assert!(line.receive(
            gen,
            r#"{"type":"peer","id":7,"op":"people","args":{"personId":3}}"#
        ));
        assert_eq!(
            up.try_recv().unwrap(),
            (
                None,
                Upstream::Peer {
                    id: json!(7),
                    op: "people".into(),
                    args: json!({ "personId": 3 })
                }
            )
        );
        assert!(!line.receive(gen, r#"{"type":"peer","id":"q"}"#));
        assert!(!line.receive(gen, r#"{"type":"peer","id":[1],"op":"people"}"#));
        assert!(up.try_recv().is_err());

        // A peer_call is answered by an ordinary result frame.
        let l2 = line.clone();
        let task = tokio::spawn(async move {
            l2.peer_call(
                "Bea",
                "list_chats",
                &json!({ "limit": 5 }),
                Duration::from_secs(5),
            )
            .await
        });
        let call = loop {
            if let Some(f) = frames(&mut rx)
                .into_iter()
                .find(|f| f["type"] == "peer_call")
            {
                break f;
            }
            tokio::task::yield_now().await;
        };
        assert_eq!(
            (
                call["person"].as_str(),
                call["op"].as_str(),
                call["args"].clone()
            ),
            (Some("Bea"), Some("list_chats"), json!({ "limit": 5 }))
        );
        let r =
            json!({ "type": "result", "id": call["id"], "ok": true, "result": { "chats": [] } });
        assert!(line.receive(gen, &r.to_string()));
        assert_eq!(task.await.unwrap(), CallOutcome::Ok(json!({ "chats": [] })));
    }

    #[tokio::test]
    async fn a_newer_line_replaces_the_old_one() {
        let (line, _up) = Line::new();
        let (tx1, _rx1) = mpsc::unbounded_channel();
        let g1 = line.attach(tx1);
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        let g2 = line.attach(tx2);
        // The old socket closing later does not take the new line down.
        line.detach(g1);
        assert!(line.is_up());
        assert!(line.send(&json!({"type": "telegram_stop"})));
        let f = frames(&mut rx2);
        assert_eq!(f.last().unwrap()["type"], "telegram_stop");
        line.detach(g2);
        assert!(!line.is_up());
    }

    #[tokio::test]
    async fn device_and_knowledge_frames_go_upstream_and_a_device_call_waits_for_its_answer() {
        let (line, mut up) = Line::new();
        let line = std::sync::Arc::new(line);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let gen = line.attach(tx);
        let _ = frames(&mut rx);
        let changes = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = changes.clone();
        line.on_change(move |now_up| seen.lock().unwrap().push(now_up));

        assert!(line.receive(
            gen,
            r#"{"type":"device","uid":"u1","name":"Desk","run":true,
                "people":[{"personId":"7","telegram":true,"voice":false,"speaker":true},{"personId":"3"}]}"#
        ));
        assert!(line.receive(
            gen,
            r#"{"type":"dev","id":"c1","to":"u2","op":"hello","as":["7","3"]}"#
        ));
        // One unreadable `people` entry is skipped, not fatal: the announcement still stands
        // with the entry that can be read.
        assert!(line.receive(
            gen,
            r#"{"type":"device","uid":"u9","name":"Nine","run":false,
                "people":[{"personId":9},{"personId":"10","voice":true}]}"#
        ));
        // A call whose `as` list cannot be read is answered, not swallowed.
        assert!(line.receive(
            gen,
            r#"{"type":"dev","id":"c2","to":"u2","op":"hello","as":[7]}"#
        ));
        assert!(line.receive(gen, r#"{"type":"person_ensure","id":"p1","name":"Kit"}"#));
        assert!(line.receive(
            gen,
            r#"{"type":"route_pin","id":"r7","personId":"7","channel":"telegram","clear":true}"#
        ));
        assert!(line.receive(
            gen,
            r#"{"type":"dev_push","to":"u2","sub":"s","seq":3,"event":{"k":1}}"#
        ));
        assert!(line.receive(gen, r#"{"type":"kn_pull","id":1,"since":-5,"limit":999}"#));
        assert!(line.receive(
            gen,
            r#"{"type":"kn_put","id":"p","layer":"everyone","path":"rules/a.md","baseSeq":2,"deleted":true}"#
        ));
        let (_, up_device) = up.try_recv().unwrap();
        assert_eq!(
            up_device,
            Upstream::Device {
                uid: "u1".into(),
                name: "Desk".into(),
                run: true,
                people: vec![
                    DeviceClaim {
                        person_id: "7".into(),
                        telegram: true,
                        voice: false,
                        speaker: true,
                        stand_in: false,
                    },
                    DeviceClaim {
                        person_id: "3".into(),
                        telegram: false,
                        voice: false,
                        speaker: false,
                        stand_in: false,
                    },
                ],
            }
        );
        let (
            _,
            Upstream::Dev {
                id,
                to,
                op,
                args,
                size,
                persons,
            },
        ) = up.try_recv().unwrap()
        else {
            panic!("expected the call");
        };
        assert_eq!(
            (id, to.as_str(), op.as_str(), args, size > 0, persons),
            (
                json!("c1"),
                "u2",
                "hello",
                json!({}),
                true,
                vec!["7".to_owned(), "3".to_owned()]
            )
        );
        let (_, up_nine) = up.try_recv().unwrap();
        assert_eq!(
            up_nine,
            Upstream::Device {
                uid: "u9".into(),
                name: "Nine".into(),
                run: false,
                people: vec![DeviceClaim {
                    person_id: "10".into(),
                    telegram: false,
                    voice: true,
                    speaker: false,
                    stand_in: false,
                }],
            }
        );
        let answered = frames(&mut rx)
            .into_iter()
            .find(|f| f["type"] == "dev_result")
            .expect("the unreadable `as` list got no answer");
        assert_eq!(
            (
                answered["id"].as_str(),
                answered["ok"].as_bool(),
                answered["error"]["code"].as_str()
            ),
            (Some("c2"), Some(false), Some("bad_request")),
            "answered with {answered}"
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (
                None,
                Upstream::PersonEnsure {
                    id: json!("p1"),
                    name: "Kit".into()
                }
            )
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (
                None,
                Upstream::RoutePin {
                    id: json!("r7"),
                    person_id: "7".into(),
                    channel: "telegram".into(),
                    clear: true,
                    machine: None,
                    show: false
                }
            )
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (
                None,
                Upstream::DevPush {
                    to: "u2".into(),
                    sub: json!("s"),
                    seq: json!(3),
                    event: json!({ "k": 1 })
                }
            )
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (
                None,
                Upstream::KnPull {
                    id: json!(1),
                    since: 0,
                    limit: 200
                }
            )
        );
        assert_eq!(
            up.try_recv().unwrap(),
            (
                None,
                Upstream::KnPut {
                    id: json!("p"),
                    layer: "everyone".into(),
                    path: "rules/a.md".into(),
                    base_seq: 2,
                    sha256: String::new(),
                    deleted: true,
                    body: None
                }
            )
        );
        // A bad id, a missing field and an oversized push are dropped.
        let big = "x".repeat(MAX_DEV_FRAME);
        for bad in [
            r#"{"type":"device","uid":"u1"}"#.to_owned(),
            r#"{"type":"dev","id":[1],"to":"u2","op":"hello"}"#.to_owned(),
            r#"{"type":"dev","id":"c","op":"hello"}"#.to_owned(),
            r#"{"type":"dev_push","to":"u2","sub":"s","seq":1}"#.to_owned(),
            format!(r#"{{"type":"dev_push","to":"u2","sub":"s","seq":1,"event":"{big}"}}"#),
            r#"{"type":"kn_pull"}"#.to_owned(),
            r#"{"type":"kn_put","id":"p","layer":"everyone"}"#.to_owned(),
            r#"{"type":"dev_result","id":"nobody-asked","ok":true}"#.to_owned(),
            r#"{"type":"device","uid":"u1","name":"D","people":"x"}"#.to_owned(),
            r#"{"type":"person_ensure","id":"p"}"#.to_owned(),
            r#"{"type":"route_pin","personId":"7"}"#.to_owned(),
        ] {
            assert!(!line.receive(gen, &bad), "{}", &bad[..bad.len().min(60)]);
        }
        assert!(up.try_recv().is_err(), "nothing malformed went upstream");

        // A device call goes out as a dev_call and its dev_result comes back whole, an answer
        // that is too big as too_large, and silence as unknown.
        let ask = |wait: u64| {
            let line = line.clone();
            tokio::spawn(async move {
                let from = json!({ "uid": "u1" });
                line.dev_call(
                    &from,
                    "hello",
                    &json!({ "n": 1 }),
                    Duration::from_millis(wait),
                )
                .await
            })
        };
        let mut answer = |result: Value| {
            let mut rx_frames = frames(&mut rx);
            let call = rx_frames.pop().filter(|f| f["type"] == "dev_call");
            call.map(|c| {
                assert_eq!(
                    (c["op"].as_str(), c["from"]["uid"].as_str()),
                    (Some("hello"), Some("u1"))
                );
                json!({ "type": "dev_result", "id": c["id"], "ok": true, "result": result })
            })
        };
        let task = ask(5000);
        let reply = loop {
            tokio::task::yield_now().await;
            if let Some(r) = answer(json!({ "device": "Desk" })) {
                break r;
            }
        };
        assert!(line.receive(gen, &reply.to_string()));
        let CallOutcome::Ok(frame) = task.await.unwrap() else {
            panic!("expected the answer");
        };
        assert_eq!(
            (frame["ok"].as_bool(), frame["result"].clone()),
            (Some(true), json!({ "device": "Desk" }))
        );

        let task = ask(5000);
        let reply = loop {
            tokio::task::yield_now().await;
            if let Some(r) = answer(json!(big)) {
                break r;
            }
        };
        assert!(line.receive(gen, &reply.to_string()));
        assert_eq!(
            task.await.unwrap(),
            CallOutcome::Err {
                text: TOO_LARGE.into(),
                changed: true
            }
        );

        assert!(matches!(ask(20).await.unwrap(), CallOutcome::Unknown(_)));

        // The change hook hears of a drop, and of a new connection.
        line.detach(gen);
        let (tx, _rx) = mpsc::unbounded_channel();
        line.attach(tx);
        assert_eq!(*changes.lock().unwrap(), [false, true]);
    }
}
