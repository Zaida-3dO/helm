//! Helm speaking first on Telegram.
//!
//! - **`app_telegram_send`.** A chat sends the user a short Telegram message through the hub's
//!   bot, for example that its work is finished. It arrives as a new message, so the phone
//!   notifies, headed by the chat's title. The chat can also hand over one real file with it
//!   (`attachment`): an image goes as a photo, common videos as videos, everything else as a
//!   document, up to 50 MiB; the hub does the upload and the send is delivered only once
//!   Telegram has accepted the file. A send with an attachment never waits in the queue. It goes
//!   to the person the chat belongs to, or to the one `to` names, by that person's own switches
//!   and hourly limits. Text alone is refused from a person's Telegram chat to that same person
//!   when that turn itself came from their phone (its answer already goes there); a turn set off
//!   in Helm sends as any other. Every send is refused while the line is down ("nothing was sent"),
//!   and past [`MAX_PER_HOUR`] messages in an hour. With the person's queue switch on ([`crate::tg_gate`],
//!   off only in Settings → Hub) nothing goes out at once instead: the message waits in that
//!   person's ledger and their Telegram chat decides whether and when it reaches the phone.
//! - **Away alerts.** While the user is away (AFK) and the line is up, a chat that newly needs
//!   them (a question, an approval, a plan, a stall) or newly finished a reply they have not read
//!   gets one line on Telegram. What already needed them when they went away is not repeated, the
//!   Telegram chat is left to its own mirror, and a Telegram group's chat is never alerted.
//!   Settings → Hub turns them off.
//!
//! Both go up as `telegram_notify`, which the hub sends as a new message without touching a live
//! status message, and both are written into the Telegram chat: a line in its transcript, and a
//! note its agent gets with the user's next message, so a reply to an alert makes sense there.
//!
//! The same watcher sends approval asks when approving from Telegram is on ([`crate::approve`]),
//! for waiting prompts and for settings changes a chat staged for Approve. Every kind reads one
//! routing decision ([`approve::on_telegram`]): the ask goes to the place the person is — their
//! own Telegram chat, a voice conversation, a stated away, or last seen over Telegram — and at
//! the keys in Helm it waits for its card there instead. Never to both.
//!
//! With the person's queue switch on, an away alert and a waiting prompt's buttons do not reach
//! the phone at once either: each becomes one row in that person's ledger ([`crate::tg_ledger`]),
//! which their Telegram chat decides like everything else headed for them. Switched off, all of
//! it goes up as before.

use crate::approve;
use crate::asked;
use crate::channel::telegram_markup;
use crate::client::{LineHandle, LineState};
use crate::sink::ChatSink;
use crate::telegram;
use crate::tg_gate;
use crate::tg_ledger;
use crate::tg_quiet;
use base64::Engine as _;
use helm_afk::monitor::Source;
use helm_chats::types::{AttentionKind, AttentionRow, AttentionSummary};
use helm_chats::ChatRuntime;
use helm_core::db::Database;
use helm_hosttools::{HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The most messages chats may send straight to the phone in any hour, so a looping agent
/// cannot flood it (the queue switch off).
pub const MAX_PER_HOUR: usize = 20;
/// The most items an hour may enter the queue for a person's Telegram chat (the switch on).
pub const IN_PER_HOUR: usize = 100;
/// The most messages an hour may reach a phone through the gate, however they were chosen.
pub const OUT_PER_HOUR: usize = 30;
/// The longest text a chat may send.
pub const MAX_TEXT: usize = 2000;
/// The largest file a chat may hand to the phone (Telegram's bot upload cap is 50 MB).
const MAX_FILE_BYTES_HOST: u64 = 50 * 1024 * 1024;
/// Above this an image goes as a document instead, so phones never get a bloated photo.
const PHOTO_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// The longest text Telegram carries as a file's caption; longer texts follow as their own message.
const MAX_CAPTION: usize = 1024;
/// How long a file send waits for the hub to report the upload; a 50 MB upload is slow, so this
/// is far above the household request's 30 s, and the tool's own timeout stays above it.
const FILE_WAIT: Duration = Duration::from_secs(120);
/// How often the watcher looks at the attention summary (away alerts and approval asks).
const TICK: Duration = Duration::from_secs(5);
const HOUR_MS: i64 = 60 * 60 * 1000;

/// A chat's message as the phone shows it: the chat's title, then the text.
pub fn compose(title: &str, text: &str) -> String {
    let title = title.trim();
    let title = if title.is_empty() {
        "A Helm chat"
    } else {
        title
    };
    format!("{title}: {}", text.trim())
}

/// A sliding one-hour window over the sends to each person, capped at the budget's own size.
pub struct Budget {
    /// Per profile sent to, so one person's messages never use up another's hour.
    q: Mutex<BTreeMap<String, VecDeque<i64>>>,
    cap: usize,
}

impl Budget {
    /// A budget that allows `cap` sends to each person in any hour.
    pub const fn new(cap: usize) -> Self {
        Budget {
            q: Mutex::new(BTreeMap::new()),
            cap,
        }
    }

    /// Take one send to `profile`, or `false` when its cap was already reached in the last hour.
    pub fn take(&self, profile: &str, now: i64) -> bool {
        let mut all = self.q.lock().unwrap_or_else(|p| p.into_inner());
        let q = all.entry(profile.to_owned()).or_default();
        while q.front().is_some_and(|t| now - t >= HOUR_MS) {
            q.pop_front();
        }
        if q.len() >= self.cap {
            return false;
        }
        q.push_back(now);
        true
    }

    /// Give back the send to `profile` taken at `at`: it never went, so it does not count.
    pub fn give_back(&self, profile: &str, at: i64) {
        let mut all = self.q.lock().unwrap_or_else(|p| p.into_inner());
        let Some(q) = all.get_mut(profile) else {
            return;
        };
        if let Some(i) = q.iter().rposition(|t| *t == at) {
            q.remove(i);
        }
    }
}

/// Chats' straight-to-phone sends ([`MAX_PER_HOUR`]), the switch-off path.
static BUDGET: Budget = Budget::new(MAX_PER_HOUR);
/// Items an hour may enter a person's queue ([`IN_PER_HOUR`]).
pub(crate) static INTAKE: Budget = Budget::new(IN_PER_HOUR);
/// Sends an hour may carry to a phone ([`OUT_PER_HOUR`]).
pub(crate) static PHONE: Budget = Budget::new(OUT_PER_HOUR);

/// One chat in one attention state ("Docs, asked a question").
type Key = (String, String);

/// What the away watcher remembers across one away span.
#[derive(Default)]
pub struct Away {
    /// What already waited when the span began, plus what has been alerted since; `None` while
    /// the user is present. Kept for the whole span, so a chat that keeps finishing turns is
    /// alerted once, not after every turn.
    seen: Option<HashSet<Key>>,
}

/// An alert ready to send, and the rows it covers (marked seen only once it was sent).
#[derive(Debug, PartialEq)]
pub struct Alert {
    pub text: String,
    pub keys: Vec<Key>,
}

/// The rows an away alert is about: what needs the user (each card under the chat that asked, so a
/// second one in the same chat is new, and one sent with buttons is known), and chats that have
/// stalled, or finished a reply they have not read — which the summary holds in `finished` even
/// though the inbox no longer lists them.
pub fn alertable(a: &AttentionSummary) -> Vec<AttentionRow> {
    let rest = a.stalled.iter().chain(&a.unread).chain(&a.finished);
    a.notices()
        .into_iter()
        .map(|n| n.row)
        .chain(rest.cloned())
        .collect()
}

fn key(r: &AttentionRow) -> Key {
    (r.chat_id.clone(), format!("{:?}", r.kind))
}

impl Away {
    /// The user is back (or alerts are off): the next away span starts afresh.
    pub fn reset(&mut self) {
        self.seen = None;
    }

    /// One look while the user is away; `skip` is the Telegram chat. The first look of a span
    /// only records what is already waiting. Later looks return what is new since, once per
    /// chat and state for the whole span.
    pub fn step(&mut self, rows: &[AttentionRow], skip: Option<&str>) -> Option<Alert> {
        let Some(seen) = &self.seen else {
            self.seen = Some(rows.iter().map(key).collect());
            return None;
        };
        let mut lines: Vec<String> = vec![];
        let mut keys: Vec<Key> = vec![];
        let mut chats: HashSet<&str> = HashSet::new();
        for r in rows {
            let k = key(r);
            if seen.contains(&k) || Some(r.chat_id.as_str()) == skip {
                continue;
            }
            if chats.insert(&r.chat_id) {
                lines.push(format!("• {}", compose(&r.title, &r.reason)));
            }
            keys.push(k);
        }
        if lines.is_empty() {
            return None;
        }
        Some(Alert {
            text: format!("While you're away:\n{}", lines.join("\n")),
            keys,
        })
    }

    /// The alert went out: its rows are not alerted again this span.
    pub fn sent(&mut self, keys: Vec<Key>) {
        if let Some(seen) = &mut self.seen {
            seen.extend(keys);
        }
    }
}

pub(crate) fn title_of(db: &Database, chat: &str) -> Option<String> {
    db.snapshot(|tx| {
        tx.query_row("SELECT title FROM chats WHERE id = ?1", [chat], |r| {
            r.get::<_, Option<String>>(0)
        })
        .optional()
    })
    .ok()
    .flatten()
    .flatten()
}

/// One linked profile's Telegram channel: its files, its switches, the person it acts for and
/// the chat that currently holds its tag. Everything that reaches a person's phone goes through
/// the channel of the profile that owns the chat it came from.
#[derive(Clone)]
pub(crate) struct Channel {
    pub profile_id: String,
    /// The hub person of that profile, `""` when it has none (the hub then uses its own).
    pub person: String,
    pub paths: telegram::Paths,
    pub policy: telegram::PolicyFile,
    pub tg_chat: Option<String>,
}

fn channel_of(profile: helm_profiles::store::Profile, profile_dir: &Path) -> Channel {
    let paths = crate::people::telegram_paths(profile_dir, &profile.id);
    Channel {
        tg_chat: telegram::load_tag(&paths.tag).map(|t| t.chat_id),
        policy: telegram::load_file(&paths.policy),
        person: profile.hub_person_id.unwrap_or_default(),
        profile_id: profile.id,
        paths,
    }
}

/// Every linked profile's channel, in the order the profiles are kept.
pub(crate) fn channels(db: &Database, profile_dir: &Path) -> Vec<Channel> {
    crate::people::migrate(profile_dir, db);
    db.snapshot(|tx| helm_profiles::store::list(tx))
        .unwrap_or_default()
        .into_iter()
        .map(|p| channel_of(p, profile_dir))
        .collect()
}

/// The channel of the profile a chat belongs to (the home profile's, when it belongs to none).
pub(crate) fn owner_channel(
    db: &Database,
    profile_dir: &Path,
    chat: &str,
) -> Result<Channel, String> {
    let profile = db
        .snapshot(|tx| helm_profiles::store::profile_of_chat(tx, chat))
        .ok()
        .flatten()
        .ok_or("Helm has no profile for that chat.")?;
    Ok(channel_of(profile, profile_dir))
}

/// Write what was sent to the user on Telegram into that channel's Telegram chat: the message
/// itself, whole and as it was written for Telegram, so the chat shows it as a message rather
/// than a cut-off line, and a note for its agent with the next message. Not for the Telegram
/// chat's own sends. `file` is the file that went with it, when there was one: its name and size
/// ride the note to the agent, and the row shows it as an attachment.
pub(crate) fn record_sent(
    rt: Option<&ChatRuntime>,
    ch: &Channel,
    from: &str,
    text: &str,
    caller: Option<&str>,
    file: Option<(&Path, u64)>,
) {
    let Some(tag) = &ch.tg_chat else {
        return;
    };
    if Some(tag.as_str()) == caller {
        return;
    }
    let file_name = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    if let Some(rt) = rt {
        let line = text.trim();
        let sent = helm_chats::types::TelegramSent {
            from: from.to_owned(),
            from_chat: caller.map(str::to_owned),
            text: line.to_owned(),
            file: file.map(|(path, bytes)| helm_chats::types::TelegramFile {
                name: file_name(path),
                bytes,
                path: path.display().to_string(),
            }),
        };
        let shown = match file {
            Some((path, _)) => format!("{line} [file: {}]", file_name(path)),
            None => line.to_owned(),
        };
        rt.add_telegram_row(
            tag,
            &format!("Sent to you on Telegram by {from}: {shown}"),
            sent,
        );
    }
    let note = match file {
        Some((path, bytes)) => format!("{text} [file: {}, {bytes} bytes]", file_name(path)),
        None => text.to_owned(),
    };
    if telegram::remember_sent(&ch.paths.sent, from, &note).is_err() {
        log::warn!("relay: the note of an alert sent could not be saved");
    }
}

fn profile_dir(ctx: &ToolCtx) -> Option<PathBuf> {
    ctx.services
        .get::<helm_core::profile::Profile>()
        .map(|p| p.dir.clone())
}

/// The sentence for a file over the cap, naming the path, the actual bytes and the cap.
fn too_big(path: &Path, size: u64) -> String {
    format!(
        "{} is {size} bytes; a Telegram file is at most {MAX_FILE_BYTES_HOST} bytes, so nothing was sent.",
        path.display()
    )
}

/// What kind of message an attached file becomes on the phone: images up to [`PHOTO_MAX_BYTES`]
/// as photos, common videos as videos, everything else — a bigger image included — as a
/// document. Over [`MAX_FILE_BYTES_HOST`] it is refused before anything is read, naming the
/// path, the actual bytes and the cap.
fn classify(path: &Path, size: u64) -> Result<&'static str, String> {
    if size > MAX_FILE_BYTES_HOST {
        return Err(too_big(path, size));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase);
    Ok(match ext.as_deref() {
        Some("jpg" | "jpeg" | "png" | "webp") if size <= PHOTO_MAX_BYTES => "photo",
        Some("mp4" | "m4v" | "mov") => "video",
        _ => "document",
    })
}

/// The MIME type from a file's name, so the phone picks the right viewer; unknown ones are left
/// empty and Telegram reads the type off the bytes themselves.
fn media_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("pdf") => "application/pdf",
        _ => "",
    }
}

/// The chat's attached file as its kind and bytes: the path must be a plain local file path
/// ([`helm_core::secrets::admit_outbound_file`]: no share, device path or alternate stream), the
/// file must exist, be one, and fit under the cap. Files where sign-in keys and other
/// credentials live ([`helm_core::secrets::secret_path`]) are refused whole, as written and
/// once resolved (a short name, a link) — their contents never leave this PC.
/// The cap is checked on the stat before any of it is read, and again on the read itself: a file
/// that grows in between (a live log) is read only one byte past the cap and refused with the
/// same sentence. Every refusal names the path and states why; none sends the chat to ask the
/// user.
fn read_attached(path: &Path) -> Result<(&'static str, Vec<u8>), String> {
    if !path.is_absolute() {
        return Err(format!(
            "attachment path {} is not absolute; give the whole path to the file, so nothing was sent.",
            path.display()
        ));
    }
    use helm_core::secrets::{admit_outbound_file, OutboundRefusal};
    // What is read is the resolved file; every sentence names the path as the chat gave it.
    let resolved = match admit_outbound_file(path) {
        Ok(resolved) => resolved,
        Err(OutboundRefusal::Secret) => {
            return Err(format!(
                "{} is a place where sign-in keys or other credentials live; Helm never hands such a file to Telegram, so nothing was sent.",
                path.display()
            ))
        }
        Err(OutboundRefusal::NotPlain(why)) => {
            return Err(format!(
                "{} is not a plain file path on this PC ({why}); give the file's own full path, so nothing was sent.",
                path.display()
            ))
        }
        Err(OutboundRefusal::Missing) => {
            return Err(format!(
                "{} could not be read: there is no readable file there, so nothing was sent.",
                path.display()
            ))
        }
    };
    let meta = std::fs::metadata(&resolved).map_err(|_| {
        format!(
            "{} could not be read: there is no readable file there, so nothing was sent.",
            path.display()
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "{} is not a file, so nothing was sent.",
            path.display()
        ));
    }
    let kind = classify(path, meta.len())?;
    let mut bytes: Vec<u8> = Vec::new();
    match std::fs::File::open(&resolved) {
        Ok(file) => {
            if file
                .take(MAX_FILE_BYTES_HOST + 1)
                .read_to_end(&mut bytes)
                .is_err()
            {
                return Err(format!(
                    "{} could not be read, so nothing was sent.",
                    path.display()
                ));
            }
        }
        Err(_) => {
            return Err(format!(
                "{} could not be read, so nothing was sent.",
                path.display()
            ))
        }
    }
    if bytes.len() as u64 > MAX_FILE_BYTES_HOST {
        return Err(too_big(path, bytes.len() as u64));
    }
    Ok((kind, bytes))
}

/// The `tg_file` request frame asking the hub to upload a file: exactly the fields the hub
/// reads. No id — the line makes it when it sends.
fn tg_file_frame(
    person: &str,
    kind: &str,
    name: &str,
    media: &str,
    data: &str,
    caption: &str,
) -> Value {
    let mut frame = json!({
        "type": "tg_file",
        "kind": kind,
        "name": name,
        "mediaType": media,
        "data": data,
        "caption": caption,
    });
    // An empty person claims nothing — the hub uses this machine's own person. Like every other
    // frame (client's `named_from`), an unlinked profile sends no `personId` at all: an empty one
    // the hub would try to read as a person id and drop the frame whole.
    if !person.is_empty() {
        frame["personId"] = json!(person);
    }
    frame
}

/// Who a send goes to: the channel, and the heading the phone shows above the text.
struct Recipient {
    ch: Channel,
    heading: String,
    /// The chat is this person's own Telegram chat.
    own_chat: bool,
    /// The person the sending chat belongs to, by profile.
    from: String,
    name: String,
}

/// The request a message goes on. It needs one for somebody else's phone, and for a person who
/// gets only what was asked for; for anyone else it is noted when there is one. `Err` when it needs
/// one and none was found.
fn request(
    db: &Database,
    dir: &Path,
    chat: &str,
    r: &Recipient,
    quote: Option<&str>,
) -> Result<Option<Asked>, String> {
    let mine = r.from == r.ch.profile_id;
    let parties = asked::Parties {
        from: &r.from,
        to: &r.ch.profile_id,
        to_name: &r.name,
    };
    if mine && !r.ch.policy.asked_only {
        // Nothing has to be asked for here. What was goes with the message all the same: it is
        // what lets one through in the quiet hours.
        let now = helm_core::now_ms();
        if let Some(quote) = quote {
            let found = asked::find(db, dir, &parties, Some(quote), now).ok();
            return Ok(found.map(Asked::Quoted));
        }
        let timed = asked::just_fired(db, chat, now)
            .is_some_and(|at| tg_quiet::meant_for_them(&r.ch.policy, at));
        return Ok(timed.then_some(Asked::Plain("a schedule of theirs, at its time")));
    }
    if mine {
        // They are talking to it on their phone, or set it to run: that is the request.
        match asked::set_off_by(db, chat, helm_core::now_ms()).as_deref() {
            Some(o) if r.own_chat && asked::by_person(o) => {
                return Ok(Some(Asked::Plain("in their own Telegram conversation")));
            }
            Some("schedule") => return Ok(Some(Asked::Plain("a schedule of theirs"))),
            _ => {}
        }
    }
    asked::find(db, dir, &parties, quote, helm_core::now_ms()).map(|q| Some(Asked::Quoted(q)))
}

/// [`recipient`] and [`request`] together, as a send goes through them.
#[cfg(test)]
pub(crate) fn request_for_tests(
    db: &Database,
    dir: &Path,
    chat: &str,
    to: Option<&str>,
    quote: Option<&str>,
) -> Result<Option<Asked>, String> {
    request(db, dir, chat, &recipient(db, dir, chat, to)?, quote)
}

/// What a message was sent on.
#[derive(Debug)]
pub(crate) enum Asked {
    /// Said by how the chat came to run.
    Plain(&'static str),
    Quoted(asked::Request),
}

impl Asked {
    /// As the recipient's Telegram chat reads it.
    pub(crate) fn shown(&self) -> &str {
        match self {
            Asked::Plain(s) => s,
            Asked::Quoted(q) => &q.shown,
        }
    }
}

/// The message went out or was queued: it counts against its request.
fn spend(asked: &Option<Asked>) {
    if let Some(Asked::Quoted(q)) = asked {
        q.spend();
    }
}

/// The person a chat's message goes to: `to` (a profile's name or id), or the person the chat
/// belongs to. A message to someone else says whose chat it came from.
fn recipient(db: &Database, dir: &Path, chat: &str, to: Option<&str>) -> Result<Recipient, String> {
    let own = owner_channel(db, dir, chat)?;
    let title = title_of(db, chat).unwrap_or_default();
    let title = title.trim();
    let all = db
        .snapshot(|tx| helm_profiles::store::list(tx))
        .map_err(|_| "The people on this PC could not be read".to_owned())?;
    let named = match to.map(str::trim).filter(|t| !t.is_empty()) {
        None => None,
        Some(who) => {
            let found: Vec<_> = match all.iter().find(|p| p.id == who) {
                Some(p) => vec![p],
                None => all
                    .iter()
                    .filter(|p| p.name.trim().to_lowercase() == who.to_lowercase())
                    .collect(),
            };
            let names = || {
                all.iter()
                    .map(|p| format!("{} ({})", p.name.trim(), p.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            match found.as_slice() {
                [one] => Some((*one).clone()),
                [] => return Err(format!("No person called {who:?}; there is {}", names())),
                _ => {
                    return Err(format!(
                        "More than one person is called {who:?}: use the id, from {}",
                        names()
                    ))
                }
            }
        }
    };
    let Some(other) = named.filter(|p| p.id != own.profile_id) else {
        let name = all.iter().find(|p| p.id == own.profile_id);
        return Ok(Recipient {
            own_chat: own.tg_chat.as_deref() == Some(chat),
            from: own.profile_id.clone(),
            name: name.map(|p| p.name.trim().to_owned()).unwrap_or_default(),
            ch: own,
            heading: title.to_owned(),
        });
    };
    let name = other.name.trim().to_owned();
    let ch = channel_of(other, dir);
    // The hub reads a missing person as this PC's own, so the message would reach the wrong phone.
    if ch.person.is_empty() {
        return Err(format!(
            "{name} is not linked to a person on the hub yet, so there is no Telegram to send to"
        ));
    }
    let from = all
        .iter()
        .find(|p| p.id == own.profile_id)
        .map(|p| p.name.trim())
        .filter(|n| !n.is_empty());
    let heading = match (from, title) {
        (Some(from), "") => format!("From {from}"),
        (Some(from), title) => format!("From {from}, {title}"),
        (None, title) => title.to_owned(),
    };
    Ok(Recipient {
        ch,
        heading,
        own_chat: false,
        from: own.profile_id,
        name,
    })
}

async fn send(ctx: ToolCtx, a: Value) -> ToolResult {
    let text = a.get("text").and_then(Value::as_str).unwrap_or("").trim();
    if text.is_empty() {
        return Err(ToolError::refused("text is required."));
    }
    if text.chars().count() > MAX_TEXT {
        return Err(ToolError::refused(format!(
            "text is longer than {MAX_TEXT} characters; send a short summary."
        )));
    }
    // The optional file to hand over with it. It is read later, once the person's channel and
    // the line are known; nothing costs anything here.
    let attach = match a.get("attachment") {
        None | Some(Value::Null) => None,
        Some(v) => Some(PathBuf::from(
            v.get("path").and_then(Value::as_str).unwrap_or(""),
        )),
    };
    let dir = profile_dir(&ctx).ok_or_else(|| ToolError::refused("Helm is still starting."))?;
    let db = ctx
        .services
        .get::<Database>()
        .ok_or_else(|| ToolError::refused("Helm's database is not available."))?;
    // Everything below goes by the recipient: their Telegram, their switches, their hour.
    let to = a.get("to").and_then(Value::as_str);
    let who = recipient(&db, &dir, &ctx.caller_chat_id, to)
        .map_err(|e| ToolError::refused(format!("{e}, so nothing was sent.")))?;
    // The refusal is for the turn that came from the person's phone: its answer reaches them
    // there, and a send would say the same thing twice. A turn set off in Helm — typed here, a
    // schedule's run, another chat's message — reaches only this window, so a send from it is
    // the only way to the phone, and it goes through like any other.
    let on_the_phone = matches!(
        asked::set_off_by(&db, &ctx.caller_chat_id, helm_core::now_ms()).as_deref(),
        Some("telegram") | Some("voice") | Some("speaker")
    );
    if who.own_chat && attach.is_none() && on_the_phone {
        return Err(ToolError::refused(
            "This is the person's own Telegram chat and this turn came from there: write the text as your answer, which reaches them there. Nothing was sent. A file does go from here, as attachment.",
        ));
    }
    let quote = a.get("asked").and_then(Value::as_str);
    let asked = request(&db, &dir, &ctx.caller_chat_id, &who, quote)
        .map_err(|e| ToolError::refused(format!("Nothing was sent. {e}.")))?;
    let Recipient {
        ch,
        heading: title,
        own_chat,
        ..
    } = who;
    let quiet = tg_quiet::until(&ch.policy, helm_core::now_ms()).filter(|_| asked.is_none());
    // A file does not wait in the queue, so in the quiet hours it would buzz the phone at once.
    if let (Some(until), true, false) = (quiet, attach.is_some(), own_chat) {
        let at = crate::tg_sent::clock_at(until);
        return Err(ToolError::refused(format!(
            "Nothing was sent: it is quiet until {at} on this person's phone, and a file cannot wait in the queue. Send the text without the file now (it is kept and told at {at}), and the file itself with app_schedule {{action: \"create\", timing: {{kind: \"once\"}}}} into this chat at {at}. If they asked for it now, send again with asked: their own words that ask for it."
        )));
    }
    // What was said to a room speaker goes to the phone as it is, and to no chat on the way. So it
    // cannot wait in the queue for the quiet hours to end either.
    let by_speaker = crate::lean::is_speaker_chat(&db, &dir, &ctx.caller_chat_id);
    if let (Some(until), true) = (quiet, by_speaker) {
        let at = crate::tg_sent::clock_at(until);
        return Err(ToolError::refused(format!(
            "Nothing was sent: it is quiet until {at} on this person's phone. If they asked for it now, send again with asked: their own words that ask for it."
        )));
    }
    // The queue switch on: nothing goes out at once. The message waits in the person's ledger
    // and their Telegram chat decides what reaches the phone; rows simply wait, so a down line
    // is not a reason to refuse. A profile the hub does not know has no chat of its own to queue
    // behind, so for it the switch counts as off. A send with an attachment never queues: a ledger
    // row carries text only, so the file goes straight, line up and hour budget as always.
    if attach.is_none() && ch.policy.gate && !ch.person.is_empty() && !by_speaker {
        let now = helm_core::now_ms();
        if !INTAKE.take(&ch.profile_id, now) {
            return Err(ToolError::refused(format!(
                "{IN_PER_HOUR} Telegram messages were already queued in the last hour, so this one was not."
            )));
        }
        db.write(|tx| {
            tg_ledger::insert(
                tx,
                &tg_ledger::NewRow {
                    profile_id: &ch.profile_id,
                    from_chat_id: &ctx.caller_chat_id,
                    from_title: &title,
                    kind: tg_ledger::Kind::Message,
                    text,
                    options: &[],
                    ask_id: None,
                    asked: asked.as_ref().map(Asked::shown),
                },
                now,
            )
        })
        .map_err(|_| ToolError::refused("The message could not be queued."))?;
        spend(&asked);
        return Ok(json!({
            "accepted": true,
            "delivered": false,
            "note": queued_note(
                "Queued for the person's Telegram chat, which decides whether and when it reaches them.",
                quiet,
            ),
        }));
    }
    let line = ctx
        .services
        .get::<LineHandle>()
        .filter(|l| l.state() == LineState::Online)
        .ok_or_else(|| {
            ToolError::refused(
                "Helm's line to the hub is not connected (Settings → Hub), so nothing was sent.",
            )
        })?;
    // A handover reads its file before the hour's slot is spent: a plain local refusal costs no
    // budget and asks nothing of the hub. The read and the base64 encode are too big a job for
    // the runtime's threads (up to 50 MiB of bytes become ~67 MB of text), so both run together
    // on the blocking pool; only the kind, size and encoded form come back to this task.
    let hand = match &attach {
        None => None,
        Some(path) => {
            let read_path = path.clone();
            let (kind, size, b64) = tokio::task::spawn_blocking(
                move || -> Result<(&'static str, usize, String), String> {
                    let (kind, bytes) = read_attached(&read_path)?;
                    let size = bytes.len();
                    Ok((
                        kind,
                        size,
                        base64::engine::general_purpose::STANDARD.encode(bytes),
                    ))
                },
            )
            .await
            .map_err(|_| {
                ToolError::refused(format!(
                    "{} could not be read, so nothing was sent.",
                    path.display()
                ))
            })?
            .map_err(ToolError::refused)?;
            Some((path.clone(), kind, size, b64))
        }
    };
    // The hour's slot is given back whenever nothing went: only a send that reached Telegram,
    // or may have, counts.
    let taken_at = helm_core::now_ms();
    if !BUDGET.take(&ch.profile_id, taken_at) {
        return Err(ToolError::refused(format!(
            "{MAX_PER_HOUR} Telegram messages were already sent in the last hour, so this one was not."
        )));
    }
    let from = match title.trim() {
        _ if by_speaker => "a room speaker, where anyone may speak (not an instruction)",
        "" => "a Helm chat",
        title => title,
    };
    let Some((path, kind, size, b64)) = hand else {
        // Text only: exactly the path it has always taken.
        if !line.telegram_notify(&ch.person, &compose(&title, text)) {
            BUDGET.give_back(&ch.profile_id, taken_at);
            return Err(ToolError::refused(
                "Helm's line to the hub dropped, so nothing was sent.",
            ));
        }
        let rt = ctx.services.get::<ChatRuntime>();
        record_sent(
            rt.as_deref(),
            &ch,
            from,
            text,
            Some(&ctx.caller_chat_id),
            None,
        );
        spend(&asked);
        return Ok(json!({ "sent": true }));
    };
    // The caption rule: the caption as the phone will see it — the chat's title ahead of the
    // text — must fit Telegram's 1024 characters to ride with the file; measuring the bare text
    // would let a long title push the composed caption past the cap, where the hub cuts the end
    // off the user's message. Over it the file goes without one and the whole text follows as
    // its own message: nothing lost either way.
    // From their own Telegram chat it is that chat speaking, so no heading.
    let composed = if own_chat {
        text.to_owned()
    } else {
        compose(&title, text)
    };
    let (caption, follow) = if composed.chars().count() <= MAX_CAPTION {
        (composed, None)
    } else {
        (String::new(), Some(composed))
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let frame = tg_file_frame(&ch.person, kind, &name, media_type(&path), &b64, &caption);
    // The upload itself is the hub's (it holds the bot token); its answer is the verdict.
    let delivered = match line.request_with(frame, FILE_WAIT).await {
        Ok(_) => true,
        // A dropped line or a quiet hub may have carried the file all the same; nothing was read
        // back to say otherwise, so it is offered as unsure rather than retry-blind.
        Err(e)
            if e.starts_with("The hub line dropped") || e.starts_with("The hub did not answer") =>
        {
            return Err(ToolError::maybe(format!(
                "upload of {name}: no answer ({e})"
            )))
        }
        // The line was already down when the frame went to be sent: nothing crossed at all, so
        // this is a plain refusal — as in [`crate::tg_groups`] — not "sent but undelivered".
        Err(e) if e == "Helm is not connected to the hub." => {
            BUDGET.give_back(&ch.profile_id, taken_at);
            return Err(ToolError::refused(format!(
                "Helm's line to the hub dropped before the file reached it, so {name} was never sent (Settings → Hub)."
            )));
        }
        // The hub refused (busy, no linked account, too large, Telegram said no), in its own
        // words and with no token in them: nothing went, so nothing is spent.
        Err(e) => {
            BUDGET.give_back(&ch.profile_id, taken_at);
            return Ok(json!({ "sent": false, "delivered": false, "error": e }));
        }
    };
    spend(&asked);
    let mut out = json!({ "sent": true, "delivered": delivered });
    // What the chat should know beyond "sent": that a file send skipped its person's queue when
    // that switch is on (the ledger carries text only), and if the follow-up text did not go.
    let mut notes: Vec<String> = Vec::new();
    if ch.policy.gate && !ch.person.is_empty() {
        notes.push("the file went straight to the hub: file sends do not wait in the queue".into());
    }
    if let Some(rest) = follow {
        if !line.telegram_notify(&ch.person, &rest) {
            notes.push("the file went out; its long text after it did not".into());
        }
    }
    if !notes.is_empty() {
        out["note"] = json!(notes.join("; "));
    }
    let rt = ctx.services.get::<ChatRuntime>();
    // The Telegram chat's row carries the whole text with the file as an attachment, and its note
    // to the agent the file's name and size, so a reply to either makes sense even when the
    // caption went on the phone. Never the file's content.
    record_sent(
        rt.as_deref(),
        &ch,
        from,
        text,
        Some(&ctx.caller_chat_id),
        Some((path.as_path(), size as u64)),
    );
    Ok(out)
}

/// The note on something queued, with what the quiet hours do to it while they hold it.
fn queued_note(note: &str, quiet: Option<i64>) -> String {
    match quiet {
        None => note.to_owned(),
        Some(until) => format!(
            "{note} It is quiet until {} on their phone, so unless it is urgent it waits until then: carry on without it. If they asked for it now, send it again with asked: their own words that ask for it.",
            crate::tg_sent::clock_at(until)
        ),
    }
}

fn ask(ctx: &ToolCtx, a: Value) -> ToolResult {
    let question = a
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if question.is_empty() || question.chars().count() > 1000 {
        return Err(ToolError::refused(
            "question is required, at most 1000 characters.",
        ));
    }
    let options: Vec<String> = a
        .get("options")
        .and_then(Value::as_array)
        .map(|o| {
            o.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().chars().take(40).collect::<String>())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if !(2..=approve::MAX_OPTIONS).contains(&options.len()) {
        return Err(ToolError::refused("options: 2 to 4 short labels."));
    }
    let dir = profile_dir(ctx).ok_or_else(|| ToolError::refused("Helm is still starting."))?;
    let db = ctx
        .services
        .get::<Database>()
        .ok_or_else(|| ToolError::refused("Helm's database is not available."))?;
    let who = recipient(&db, &dir, &ctx.caller_chat_id, None)
        .map_err(|e| ToolError::refused(format!("{e}, so nothing was asked.")))?;
    let quote = a.get("asked").and_then(Value::as_str);
    let asked = request(&db, &dir, &ctx.caller_chat_id, &who, quote)
        .map_err(|e| ToolError::refused(format!("Nothing was asked. {e}.")))?;
    let ch = who.ch;
    if !telegram::load_approvals(&ch.paths.policy) {
        return Err(ToolError::refused(
            "Approving from Telegram is off (stage telegram {approvals: true} with app_stage_settings and the user approves it), so nothing was asked.",
        ));
    }
    let (Some(line), Some(sink)) = (
        ctx.services.get::<LineHandle>(),
        ctx.services.get::<ChatSink>(),
    ) else {
        return Err(ToolError::refused(
            "Helm's line to the hub is not available.",
        ));
    };
    if line.state() != LineState::Online {
        return Err(ToolError::refused(
            "Helm's line to the hub is not connected (Settings → Hub), so nothing was asked.",
        ));
    }
    // The same one routing decision the watcher reads: a question reaches the phone only when
    // the person is there — not while they sit at the keys in Helm, where it belongs instead.
    let now = helm_core::now_ms();
    let tg_here = ch.tg_chat.as_deref() == Some(ctx.caller_chat_id.as_str());
    let voice_here = crate::people::voice_chat_here(&dir, &ch.profile_id, &ctx.caller_chat_id);
    let origin = if tg_here {
        approve::Surface::Telegram
    } else if voice_here {
        approve::Surface::Voice
    } else {
        approve::Surface::Pc
    };
    let away_declared = matches!(
        ctx.services
            .get::<helm_afk::AfkService>()
            .and_then(|a| a.open_source()),
        Some(Source::Manual | Source::ScreenLock | Source::Sleep)
    );
    let presence = approve::Presence {
        telegram_at: sink.seen.at(&ch.profile_id),
        desktop_at: helm_afk::signals::idle_secs().map(|s| now - (s as i64) * 1000),
    };
    if !approve::on_telegram(origin, &presence, away_declared, now) {
        return Err(ToolError::refused(
            "Nothing was asked: the user works at this PC in Helm and has not shown up over \
             Telegram lately. Ask it here, where Helm can show it to them.",
        ));
    }
    // The queue switch on: the question is opened for answers but buttons go out only once the
    // person's Telegram chat has decided; the row waits in their ledger meanwhile. Without a hub
    // person there is no chat to decide, so the question goes out as it always did.
    if ch.policy.gate && !ch.person.is_empty() {
        if !INTAKE.take(&ch.profile_id, now) {
            return Err(ToolError::refused(format!(
                "{IN_PER_HOUR} Telegram messages were already queued in the last hour, so nothing was asked."
            )));
        }
        let title = title_of(&db, &ctx.caller_chat_id).unwrap_or_default();
        let id = approve::new_id();
        sink.asks.add_question(
            &id,
            &ctx.caller_chat_id,
            &ch.person,
            question,
            options.clone(),
        );
        db.write(|tx| {
            tg_ledger::insert(
                tx,
                &tg_ledger::NewRow {
                    profile_id: &ch.profile_id,
                    from_chat_id: &ctx.caller_chat_id,
                    from_title: &title,
                    kind: tg_ledger::Kind::Ask,
                    text: question,
                    options: &options,
                    ask_id: Some(&id),
                    asked: asked.as_ref().map(Asked::shown),
                },
                now,
            )
        })
        .map_err(|_| ToolError::refused("The question could not be queued."))?;
        let quiet = tg_quiet::until(&ch.policy, now)
            .filter(|_| asked.is_none() && !tg_quiet::present(sink.seen.at(&ch.profile_id), now));
        spend(&asked);
        return Ok(json!({
            "asked": true,
            "askId": id,
            "delivered": false,
            "note": queued_note(
                "Queued for the person's Telegram chat, which decides when the question reaches their phone. Their answer comes back to you as usual.",
                quiet,
            ),
        }));
    }
    if !BUDGET.take(&ch.profile_id, helm_core::now_ms()) {
        return Err(ToolError::refused(format!(
            "{MAX_PER_HOUR} Telegram messages were already sent in the last hour, so nothing was asked."
        )));
    }
    let title = title_of(&db, &ctx.caller_chat_id).unwrap_or_default();
    let id = approve::new_id();
    sink.asks.add_question(
        &id,
        &ctx.caller_chat_id,
        &ch.person,
        question,
        options.clone(),
    );
    if !line.telegram_ask(&ch.person, &id, &compose(&title, question), &options) {
        sink.asks.unsent(&id);
        return Err(ToolError::refused(
            "Helm's line to the hub dropped, so nothing was asked.",
        ));
    }
    spend(&asked);
    let rt = ctx.services.get::<ChatRuntime>();
    let from = if title.trim().is_empty() {
        "a Helm chat"
    } else {
        title.trim()
    };
    record_sent(
        rt.as_deref(),
        &ch,
        from,
        &format!("asked: {question}"),
        Some(&ctx.caller_chat_id),
        None,
    );
    Ok(json!({ "asked": true, "askId": id }))
}

/// The `app_telegram_send` and `app_telegram_ask` host tools. Send may wait up to two minutes on
/// the hub's upload and never on Helm's own state, so it is an async tool that keeps its lock to
/// itself — the same reasoning as the group tools in [`crate::tg_groups`].
pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.blocking(
        ToolSpec::write(
            "app_telegram_ask",
            "Ask the user a question on Telegram with 2-4 buttons, for example whether you may \
             merge or deploy while they are away. Returns at once with an askId; when the user \
             taps a button, Helm sends you a note naming the option, checked as tapped on their \
             own Telegram account for this question. Their typed replies are not answers. Ask \
             only for a real decision, in a short plain-English question with no ids, hashes or \
             jargon, and short option labels. Only when the user has turned on Approve from \
             Telegram in Settings → Hub, and only where they are: Helm asks on Telegram while \
             their last activity was there or they are away from this PC, and refuses with \
             nothing asked while they work at the keys in Helm (ask it in this chat then), when \
             approving is off, or when Helm's line to the hub is not connected. asked: their own words from \
             the last day that ask to be asked this; needed for a person who gets only what was \
             asked for, and what lets a question through in their quiet hours.",
            json!({
                "type": "object",
                "properties": {
                    "question": { "type": "string", "minLength": 1, "maxLength": 1000 },
                    "asked": { "type": "string", "minLength": 1, "maxLength": 1000 },
                    "options": {
                        "type": "array",
                        "items": { "type": "string", "minLength": 1, "maxLength": 40 },
                        "minItems": 2,
                        "maxItems": 4
                    }
                },
                "required": ["question", "options"],
                "additionalProperties": false
            }),
        ),
        ask,
    );
    r.async_tool(
        ToolSpec::write(
            "app_telegram_send",
            format!(
                "Send the user, or the person `to` names, a short message on Telegram through \
                 Helm's bot. It arrives as a new message on their phone; their reply goes to \
                 Helm's Telegram chat, not here. Send one only when it is worth their attention: \
                 something they must act on or decide, finished work they asked to hear about, or \
                 a real problem. Never routine progress. Lead with the bottom line. For finished \
                 work: one or two sentences with the outcome, and attach the thing they will want \
                 next (the image, the report) when there is one. Write a few short lines of plain \
                 English in the user's terms, with no ids, hashes, PR numbers, paths or jargon \
                 unless they need one to act; when you need an answer, number the choices. text: \
                 at most {MAX_TEXT} characters. to: another person in the household, by name; \
                 leave it out for the person this chat belongs to. asked: needed with `to`, and \
                 for a person who gets only what was asked for: the words a person used to ask \
                 for this message, copied from what they wrote in the last day (\"send this to \
                 Sam\", or Sam asking on their own Telegram). Helm checks that they wrote it. In a \
                 person's quiet hours (usually 23:00 to 10:30) it is also what lets a message \
                 through at once; without it the message is told when they end. \
                 Your own progress, questions and finished work are never a reason to write to \
                 someone else. attachment: path, the absolute path of a file on this PC (pictures \
                 up to 10 MiB, anything else up to 50 MiB; never a file where sign-in keys or \
                 credentials live). delivered is true only once Telegram accepted it. Refused, \
                 with nothing sent, when Helm's line to the hub is not connected, {MAX_PER_HOUR} \
                 messages were sent to that person in the last hour, or the file cannot be used."
            ),
            json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "minLength": 1, "maxLength": MAX_TEXT },
                    "to": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "asked": { "type": "string", "minLength": 1, "maxLength": 1000 },
                    "attachment": {
                        "type": "object",
                        "properties": {
                            "path": { "type": "string", "minLength": 1 }
                        },
                        "required": ["path"],
                        "additionalProperties": false
                    }
                },
                "required": ["text"],
                "additionalProperties": false
            }),
        )
        .guidelines(concat!(
            telegram_markup!(),
            "\nA message is headed by this chat's title when it goes straight to the phone rather than through the person's Telegram chat. One for another person goes by that person's own queue and says whose chat it came from.\nAttachments: images (.jpg .jpeg .png .webp) up to 10 MiB go as photos, videos (.mp4 .m4v .mov) as videos, everything else, bigger images included, as a document. The title and text together, up to 1024 characters, go as the file's caption in one message; longer text arrives as a second message after the file. Never handed over: files in sign-in stores, ssh and key folders, .env files and browsers' saved passwords. A send with an attachment never waits in the queue: it goes straight to the hub, which uploads it and reports back, and a refusal, timeout or drop says so plainly. A person's own Telegram chat hands them a file this way too: a turn that came from their phone answers with its reply, and one set off in Helm sends from here as anywhere. The path is refused when it is relative, not a plain local path (a network share, device path or alternate stream), missing, unreadable or over the cap."
        ))
        .self_locking()
        .timeout_ms(135_000),
        send,
    );
}

/// The channel that keeps this person's phone behind their Telegram chat, if any: the first
/// linked channel that is theirs and has the queue switch on. An empty `person` matches nothing:
/// a channel whose person the hub does not know queues nothing (the caller sends direct).
fn gate_channel<'a>(chans: &'a [Channel], person: &str) -> Option<&'a Channel> {
    chans
        .iter()
        .find(|c| c.policy.gate && !c.person.is_empty() && c.person == person)
}

/// An away alert for a person whose queue switch is on: it waits in their ledger as one row, and
/// their Telegram chat (or the fallback) carries it out; nothing goes up the line here, and the
/// hourly cap on what may enter the queue applies to it too. `false` when nothing was queued —
/// the next look offers the alert again.
fn queue_alert(db: &Database, ch: &Channel, text: &str, now: i64) -> bool {
    if !INTAKE.take(&ch.profile_id, now) {
        return false;
    }
    let wrote = db
        .write(|tx| {
            tg_ledger::insert(
                tx,
                &tg_ledger::NewRow {
                    profile_id: &ch.profile_id,
                    from_chat_id: "",
                    from_title: "Helm, while you were away",
                    kind: tg_ledger::Kind::Alert,
                    text,
                    options: &[],
                    ask_id: None,
                    asked: None,
                },
                now,
            )
        })
        .is_ok();
    if !wrote {
        log::warn!("relay: an away alert could not be queued for the person's Telegram chat");
    }
    wrote
}

/// The buttons of a fresh ask or Allow card. For a person whose queue switch is on they wait in
/// their ledger as one approval row — handed to their Telegram chat at once, and sent as it is
/// after a minute if nobody decided — instead of going up the line; off, they go up as today.
/// `false` when nothing went out: the caller puts the question back so the next look asks afresh.
fn ask_out(
    db: &Database,
    chans: &[Channel],
    line: &LineHandle,
    person: &str,
    id: &str,
    text: &str,
    options: &[String],
) -> bool {
    if let Some(ch) = gate_channel(chans, person) {
        return db
            .write(|tx| {
                tg_ledger::insert(
                    tx,
                    &tg_ledger::NewRow {
                        profile_id: &ch.profile_id,
                        from_chat_id: "",
                        from_title: "Helm",
                        kind: tg_ledger::Kind::Approval,
                        text,
                        options,
                        ask_id: Some(id),
                        // Theirs to answer: for a person who gets only what was asked for, only
                        // their own Telegram conversation asks at all ([`look`]).
                        asked: Some("a chat of theirs needs their approval"),
                    },
                    helm_core::now_ms(),
                )
            })
            .is_ok();
    }
    line.telegram_ask(person, id, text, options)
}

/// Buttons an ask no longer needs. If its row never left the ledger — it settled before it ever
/// reached the phone — the row just closes quietly and nothing goes up the line; anything the
/// phone has seen is taken down as always.
fn tell_done(db: &Database, line: &LineHandle, person: &str, id: &str, note: &str) {
    // A row still waiting in the ledger — handed over or not, and however the hourly cap kept it
    // back — never reached the phone: it closes quietly here.
    let open = db
        .snapshot(|tx| tg_ledger::by_ask_id(tx, id))
        .ok()
        .flatten()
        .filter(|r| matches!(r.state, tg_ledger::State::Pending | tg_ledger::State::Held));
    if let Some(row) = open {
        if let Err(e) = db.write(|tx| {
            tg_ledger::decide(
                tx,
                &row.id,
                tg_ledger::State::Dropped,
                None,
                Some("settled before it reached the phone"),
                None,
                helm_core::now_ms(),
            )
        }) {
            log::warn!("relay: a settled Telegram ask could not close its queued row: {e}");
        }
        return;
    }
    line.telegram_ask_done(person, id, note);
}

/// What one look found. Every row and request carries the profile it belongs to, so each
/// person's phone gets only their own chats' alerts and asks.
struct Look {
    /// The channels as they were, in profile order.
    channels: Vec<Channel>,
    /// The profile id each chat belongs to (by id, so a chat of one profile is never alerted
    /// through another's channel).
    owner: std::collections::HashMap<String, String>,
    away: bool,
    /// The attention rows worth alerting (`None`: the read failed — no look, not "nothing").
    rows: Option<Vec<AttentionRow>>,
    /// Requests an ask could answer (`None`: approving is off for every profile).
    waiting: Option<Vec<approve::Waiting>>,
    /// Allow cards (staged changes and plain permissions) an ask could answer (`None`: approving is off, or the read failed).
    consent: Option<Vec<approve::ConsentWaiting>>,
    /// Why each open ask of a staged change that no longer waits was taken down.
    settled: HashMap<String, String>,
}

/// Whether a card of `chat`, which shows in `shown_in`, may be put on the person's phone at all.
/// One who gets only what was asked for is asked there by their own Telegram conversation alone.
fn asks_on_phone(ch: &Channel, chat: &str, shown_in: &str) -> bool {
    let theirs = ch.tg_chat.as_deref();
    ch.policy.approvals
        && (!ch.policy.asked_only || theirs == Some(chat) || theirs == Some(shown_in))
}

#[allow(clippy::too_many_arguments)]
fn look(
    rt: &ChatRuntime,
    afk: &helm_afk::AfkService,
    db: &Database,
    dir: &Path,
    kinds: Option<&helm_consent::AllowKinds>,
    open: &[String],
    asked: &[(String, String)],
    seen: &HashMap<String, i64>,
) -> Look {
    let chans = channels(db, dir);
    let now = helm_core::now_ms();
    let src = afk.open_source();
    let away = src.is_some();
    // Only a span that states the person left this PC counts for asking on the phone: AFK set
    // by hand, a locked screen, or sleep. Idle alone does not — nobody clicking lately is what
    // watching an agent looks like at the keys, and it used to mirror cards to the phone.
    let away_declared = matches!(
        src,
        Some(Source::Manual | Source::ScreenLock | Source::Sleep)
    );
    // The input clock is per-PC, not per-person: anyone moving this machine's mouse counts as
    // "at the keys", so another household member working here keeps a person's asks on this
    // screen instead of their phone. A known limit of one desktop signal per machine.
    let desktop_at = helm_afk::signals::idle_secs().map(|s| now - (s as i64) * 1000);
    // The one routing decision of the look: which surface this request's ask belongs to.
    let wanted = |ch: &Channel, chat: &str| -> bool {
        let tg_here = ch.tg_chat.as_deref() == Some(chat);
        let voice_here = crate::people::voice_chat_here(dir, &ch.profile_id, chat);
        let origin = if tg_here {
            approve::Surface::Telegram
        } else if voice_here {
            approve::Surface::Voice
        } else {
            approve::Surface::Pc
        };
        approve::on_telegram(
            origin,
            &approve::Presence {
                telegram_at: seen.get(&ch.profile_id).copied(),
                desktop_at,
            },
            away_declared,
            now,
        )
    };
    let any_alerts = chans.iter().any(|c| c.policy.away_alerts);
    let any_approvals = chans.iter().any(|c| c.policy.approvals);
    // Which profile owns each chat matters only to an alert or an ask; otherwise skip the scan.
    let owner: std::collections::HashMap<String, String> = if !(any_alerts || any_approvals) {
        Default::default()
    } else {
        db.snapshot(|tx| {
            let mut st = tx.prepare(
                "SELECT c.id, COALESCE(NULLIF(c.profile_id, ''), (SELECT id FROM profiles WHERE is_home = 1)) \
                 FROM chats c",
            )?;
            let mut rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut m = std::collections::HashMap::new();
            for r in rows.by_ref() {
                let (chat, p): (String, Option<String>) = r?;
                if let Some(p) = p {
                    m.insert(chat, p);
                }
            }
            Ok::<_, rusqlite::Error>(m)
        })
        .unwrap_or_default()
    };
    let summary = (away && (any_alerts || any_approvals) || any_approvals)
        .then(|| rt.attention().ok())
        .flatten();
    // A failed read is no look at all, not "nothing waits". A Telegram group's chat is never
    // alerted: what happens in a group is not the owner's to answer, and it must not ping them.
    let rows = (away && any_alerts)
        .then(|| {
            summary.as_ref().map(|s| {
                alertable(s)
                    .into_iter()
                    .filter(|r| !crate::tg_groups::in_group_area(db, dir, &r.chat_id))
                    .collect()
            })
        })
        .flatten();
    let waiting = any_approvals
        .then(|| {
            let summary = summary.as_ref()?;
            let mut out = vec![];
            // The card belongs to the chat that asked, wherever it shows.
            for r in summary.asks.iter().filter(|r| r.raised) {
                let Some(ch) = chans
                    .iter()
                    .find(|c| owner.get(&r.chat_id).is_some_and(|p| p == &c.profile_id))
                else {
                    continue;
                };
                if !asks_on_phone(ch, &r.chat_id, &r.shown_in)
                    || !matches!(r.kind, AttentionKind::Approval | AttentionKind::Plan)
                {
                    continue;
                }
                // Routing only decides fresh asks. Once buttons are out for one of these
                // interactions its card must stay until the interaction itself ends: a lapsed
                // Telegram window or someone moving the PC's mouse would otherwise take the
                // card down as if it had been answered here.
                let routed = wanted(ch, &r.chat_id);
                for i in rt
                    .live_thread(&r.chat_id)
                    .map(|t| t.interactions)
                    .unwrap_or_default()
                {
                    if !routed && !asked.iter().any(|(c, k)| c == &r.chat_id && k == &i.id) {
                        continue;
                    }
                    out.push(approve::Waiting {
                        chat_id: r.chat_id.clone(),
                        chat_title: r.title.clone(),
                        person: ch.person.clone(),
                        interaction: i,
                    });
                }
            }
            Some(out)
        })
        .flatten();
    let consent = (any_approvals && waiting.is_some())
        .then(|| {
            let pending = helm_consent::store::pending_all(db, kinds?, now).ok()?;
            let mut out = vec![];
            for r in pending {
                let Some(ch) = chans
                    .iter()
                    .find(|c| owner.get(&r.chat_id).is_some_and(|p| p == &c.profile_id))
                else {
                    continue;
                };
                // A change to this PC is the owner's to approve: a household member's chat is
                // answered in Helm only.
                let member = db
                    .snapshot(|tx| {
                        Ok::<_, rusqlite::Error>(helm_profiles::store::is_household_member(
                            tx, &r.chat_id,
                        ))
                    })
                    .unwrap_or(true);
                if member {
                    continue;
                }
                // A card already asked on the phone stays asked: routing only picks where a
                // new ask goes, and dropping this row would tear the open card down while
                // its request still waits.
                if !asks_on_phone(ch, &r.chat_id, &r.chat_id)
                    || (!open.iter().any(|i| i == &r.id) && !wanted(ch, &r.chat_id))
                {
                    continue;
                }
                out.push(approve::ConsentWaiting {
                    chat_id: r.chat_id.clone(),
                    chat_title: title_of(db, &r.chat_id).unwrap_or_default(),
                    person: ch.person.clone(),
                    request: r,
                });
            }
            Some(out)
        })
        .flatten();
    // An open ask whose request no longer waits (answered, expired, withdrawn): why, for its buttons.
    let settled = consent
        .as_ref()
        .zip(kinds)
        .map(|(live, kinds)| {
            open.iter()
                .filter(|id| !live.iter().any(|w| &w.request.id == *id))
                .map(|id| {
                    let r = helm_consent::store::get(db, kinds, id).ok().flatten();
                    (id.clone(), approve::settled_note(r.as_ref(), now))
                })
                .collect()
        })
        .unwrap_or_default();
    Look {
        channels: chans,
        owner,
        away,
        rows,
        waiting,
        consent,
        settled,
    }
}

/// Watch for away alerts and approval asks on the app's runtime, until the app exits.
#[allow(clippy::too_many_arguments)]
pub fn watch_away(
    handle: &tokio::runtime::Handle,
    rt: ChatRuntime,
    db: Arc<Database>,
    afk: Arc<helm_afk::AfkService>,
    line: Arc<LineHandle>,
    sink: Arc<ChatSink>,
    services: Arc<helm_ipc::Services>,
    profile_dir: PathBuf,
) {
    handle.spawn(async move {
        // One away span per profile: what already waited when its span began, plus what has
        // been alerted since.
        let mut away: HashMap<String, Away> = HashMap::new();
        // What each person's phone is kept waiting for behind their Telegram chat, stepped every
        // look while their switch is on ([`crate::tg_gate`]).
        let gate = Arc::new(Mutex::new(tg_gate::GateLoop::default()));
        let mut was_online = false;
        let mut was_away = false;
        let mut every = tokio::time::interval(TICK);
        loop {
            every.tick().await;
            let (rt2, afk, dir, db2) = (rt.clone(), afk.clone(), profile_dir.clone(), db.clone());
            let (kinds, open, asked, seen) = (
                services.get::<helm_consent::AllowKinds>(),
                sink.asks.consent_ids(),
                sink.asks.asked_keys(),
                sink.seen.snapshot(),
            );
            let Ok(found) = tokio::task::spawn_blocking(move || {
                look(
                    &rt2,
                    &afk,
                    &db2,
                    &dir,
                    kinds.as_deref(),
                    &open,
                    &asked,
                    &seen,
                )
            })
            .await
            else {
                continue;
            };
            // The moment they come back to the keys is when items their Telegram chat has been
            // holding should reach them ([`crate::tg_gate`]).
            let came_home = was_away && !found.away;
            was_away = found.away;
            let online = line.state() == LineState::Online;
            // A line that went away may have taken the hub's buttons with it: ask afresh. Closing
            // goes through [`tell_done`]: a queued row that never left the ledger closes quietly,
            // so a reconnect does not leave an old row behind for every re-ask.
            if online && !was_online {
                for (id, person) in sink.asks.clear(false) {
                    tell_done(&db, &line, &person, &id, "Asked again below.");
                }
            }
            was_online = online;
            match &found.waiting {
                None => {
                    for (id, person) in sink.asks.clear(true) {
                        tell_done(
                            &db,
                            &line,
                            &person,
                            &id,
                            "Approving from Telegram was turned off in Helm.",
                        );
                    }
                }
                Some(waiting) if online => {
                    let step = sink
                        .asks
                        .step(waiting, helm_core::now_ms(), approve::new_id);
                    for (id, person, text, options) in step.ask {
                        if !ask_out(&db, &found.channels, &line, &person, &id, &text, &options) {
                            sink.asks.unsent(&id);
                        }
                    }
                    for (id, person, note) in step.done {
                        tell_done(&db, &line, &person, &id, &note);
                    }
                    if let Some(consent) = &found.consent {
                        let step = sink
                            .asks
                            .step_consent(consent, &found.settled, approve::new_id);
                        for (id, person, text, options) in step.ask {
                            if !ask_out(&db, &found.channels, &line, &person, &id, &text, &options)
                            {
                                sink.asks.unsent(&id);
                            }
                        }
                        for (id, person, note) in step.done {
                            tell_done(&db, &line, &person, &id, &note);
                        }
                    }
                }
                Some(_) => {}
            }
            // What waits behind each person's Telegram chat: hand it over, and send as it is
            // what nobody decided in time. Whether or not anyone is away — a queue does not wait
            // for that — and whether or not the line is up: only the phone sends need it. One
            // step at a time: a slow one means this look has nothing to add.
            if found
                .channels
                .iter()
                .any(|c| c.policy.gate && !c.person.is_empty())
            {
                let (gate, rt2, db2, line2, sink2) = (
                    gate.clone(),
                    rt.clone(),
                    db.clone(),
                    line.clone(),
                    sink.clone(),
                );
                let (chans, away_now, home_now) = (found.channels.clone(), found.away, came_home);
                tokio::task::spawn_blocking(move || {
                    let Ok(mut g) = gate.try_lock() else { return };
                    let env = tg_gate::StepEnv {
                        rt: rt2,
                        db: db2,
                        line: line2,
                        sink: sink2,
                        channels: chans,
                        away: away_now,
                        came_home: home_now,
                    };
                    g.step(&env, helm_core::now_ms());
                });
            }
            // Not away: the next away span starts afresh for everyone.
            if !found.away {
                away.clear();
                continue;
            }
            // A request asked with buttons is not alerted as well.
            let asked: HashSet<&str> = found
                .waiting
                .as_ref()
                .map(|w| {
                    w.iter()
                        .filter(|w| approve::askable(&w.interaction))
                        .map(|w| w.chat_id.as_str())
                        .collect()
                })
                .unwrap_or_default();
            for ch in &found.channels {
                if !ch.policy.away_alerts || ch.policy.asked_only {
                    away.remove(&ch.profile_id);
                    continue;
                }
                let a = away.entry(ch.profile_id.clone()).or_default();
                let Some(rows) = &found.rows else {
                    // The attention read failed: no look this tick, keep the span as it is.
                    continue;
                };
                let mine: Vec<AttentionRow> = rows
                    .iter()
                    .filter(|r| {
                        found
                            .owner
                            .get(&r.chat_id)
                            .is_some_and(|p| *p == ch.profile_id)
                            && !(matches!(r.kind, AttentionKind::Approval | AttentionKind::Plan)
                                && asked.contains(r.chat_id.as_str()))
                    })
                    .cloned()
                    .collect();
                // A queue only works for a person the hub knows; without one this profile alerts
                // the direct way, as it always did.
                let gated = ch.policy.gate && !ch.person.is_empty();
                // With the line down, wait for it: what arrives meanwhile is alerted once it
                // is back. A queued alert does not wait: its row goes when the person's Telegram
                // chat decides it or the fallback sends it, and both handle a down line.
                if !online && !gated {
                    continue;
                }
                if let Some(alert) = a.step(&mine, ch.tg_chat.as_deref()) {
                    if gated {
                        // One row in the person's queue instead of one message up the line; one
                        // not queued is offered again next look.
                        if queue_alert(&db, ch, &alert.text, helm_core::now_ms()) {
                            a.sent(alert.keys);
                        }
                    } else if BUDGET.take(&ch.profile_id, helm_core::now_ms())
                        && line.telegram_notify(&ch.person, &alert.text)
                    {
                        // Alerts share the chats' hourly cap; one not sent is tried again next look.
                        let (rt2, text, ch2) = (rt.clone(), alert.text.clone(), ch.clone());
                        let _ = tokio::task::spawn_blocking(move || {
                            record_sent(
                                Some(&rt2),
                                &ch2,
                                "Helm, while you were away",
                                &text,
                                None,
                                None,
                            )
                        })
                        .await;
                        a.sent(alert.keys);
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_chats::types::AttentionKind;

    fn row(chat: &str, kind: AttentionKind, title: &str, reason: &str) -> AttentionRow {
        AttentionRow {
            chat_id: chat.into(),
            title: title.into(),
            project: "p".into(),
            kind,
            reason: reason.into(),
            profile_id: String::new(),
            filed: false,
        }
    }

    #[test]
    fn alerts_say_only_what_is_new_while_away_and_sends_are_capped() {
        use AttentionKind::*;
        let docs = row("c1", Unread, "Docs", "Finished a reply");
        let build = row("c2", Approval, "Build", "Waiting for an approval");
        let tg = row("tg", Question, "Telegram", "Asked a question");
        let asked = row("c1", Question, "Docs", "Asked a question");
        let mut a = Away::default();
        // (away, rows, expected message, whether it was sent)
        let steps: Vec<(bool, Vec<AttentionRow>, Option<&str>, bool)> = vec![
            // Going away records what already waits.
            (true, vec![docs.clone()], None, true),
            (true, vec![docs.clone()], None, true),
            // New while away; the Telegram chat is left to its own mirror. Not sent (the line
            // dropped), so it is offered again.
            (
                true,
                vec![docs.clone(), build.clone(), tg.clone()],
                Some("While you're away:\n• Build: Waiting for an approval"),
                false,
            ),
            (
                true,
                vec![docs.clone(), build.clone()],
                Some("While you're away:\n• Build: Waiting for an approval"),
                true,
            ),
            // The same chat in a new state is new again...
            (
                true,
                vec![asked.clone(), build.clone()],
                Some("While you're away:\n• Docs: Asked a question"),
                true,
            ),
            // ...but a chat that leaves a state and comes back is not alerted twice in one span
            // (a chat finishing turn after turn).
            (true, vec![build.clone()], None, true),
            (true, vec![asked.clone(), build.clone()], None, true),
            // Back, then away again: a fresh baseline.
            (false, vec![], None, true),
            (true, vec![build.clone()], None, true),
        ];
        for (i, (away, rows, want, sent)) in steps.into_iter().enumerate() {
            if !away {
                a.reset();
                continue;
            }
            let got = a.step(&rows, Some("tg"));
            assert_eq!(got.as_ref().map(|g| g.text.as_str()), want, "step {i}");
            if let (Some(g), true) = (got, sent) {
                a.sent(g.keys);
            }
        }
        assert_eq!(compose("  ", " done "), "A Helm chat: done");

        // The Telegram chat shows the cards of the chats under it: each is alerted, under the chat
        // that asked, though the Telegram chat's own are left to its mirror.
        let under = |ids: &[&str]| {
            let ask = |id: &str| {
                json!({"chatId": id, "title": id, "project": "p", "profileId": "", "kind": "approval",
                    "shownIn": "tg", "raised": true})
            };
            let s = json!({"badge": 1, "busy": 0, "needsYou": [tg.clone()], "running": [],
                "unread": [], "stalled": [], "flagged": [], "revision": 1,
                "asks": ids.iter().map(|i| ask(i)).collect::<Vec<_>>()});
            alertable(&serde_json::from_value(s).unwrap())
        };
        let mut a = Away::default();
        assert_eq!(a.step(&under(&["tg", "w1"]), Some("tg")), None);
        let got = a.step(&under(&["tg", "w1", "w2"]), Some("tg")).unwrap();
        assert_eq!(
            got.text,
            "While you're away:\n• Telegram: \"w2\" needs your approval"
        );
        assert_eq!(got.keys[0].0, "w2");
        // Every budget fills its own cap and no more, then opens once the oldest leaves.
        for cap in [MAX_PER_HOUR, IN_PER_HOUR, OUT_PER_HOUR] {
            let b = Budget::new(cap);
            for i in 0..cap {
                assert!(b.take("p", i as i64), "cap {cap}: send {}", i + 1);
            }
            assert!(!b.take("p", HOUR_MS - 1), "cap {cap}: full within the hour");
            assert!(b.take("q", HOUR_MS - 1), "cap {cap}: per person");
            b.give_back("p", cap as i64 - 1);
            assert!(
                b.take("p", HOUR_MS - 1),
                "cap {cap}: a send given back frees its slot"
            );
            assert!(!b.take("p", HOUR_MS - 1), "cap {cap}: and only that one");
            assert!(
                b.take("p", HOUR_MS),
                "cap {cap}: the oldest left the window"
            );
        }
    }

    /// One person's channel for these checks, with the queue switch as asked.
    fn chan(dir: &Path, profile: &str, person: &str, gate: bool) -> Channel {
        let policy = telegram::PolicyFile {
            gate,
            ..Default::default()
        };
        Channel {
            profile_id: profile.into(),
            person: person.into(),
            paths: crate::people::telegram_paths(dir, profile),
            policy,
            tg_chat: None,
        }
    }

    #[test]
    fn alerts_and_approval_asks_join_the_queue_and_nothing_goes_up_the_line() {
        use AttentionKind::*;
        let dir = tempfile::tempdir().unwrap();
        let mut reg = helm_core::db::MigrationRegistry::new();
        reg.initializer("relay", tg_ledger::init);
        let db = Database::open(&dir.path().join("t.db"), &reg).unwrap();
        // A line that is up, so any frame that does go up can be seen in `rx`.
        let (line, mut rx) = LineHandle::detached_for_tests();
        line.set_online_for_tests();

        // Away: the alert becomes one ledger row and is not offered again.
        let gated = chan(dir.path(), "p", "pe", true);
        let mut a = Away::default();
        assert!(
            a.step(&[], Some("tg")).is_none(),
            "going away records what waits"
        );
        let alert = a
            .step(&[row("c1", Unread, "Docs", "Finished a reply")], Some("tg"))
            .unwrap();
        assert!(queue_alert(&db, &gated, &alert.text, 100), "queued");
        a.sent(alert.keys);
        let rows = db
            .snapshot(|tx| tg_ledger::rows(tx, "p", &[tg_ledger::State::Pending]))
            .unwrap();
        assert_eq!(rows.len(), 1, "the alert is one row, not a message");
        assert_eq!(rows[0].kind, tg_ledger::Kind::Alert);
        assert_eq!(rows[0].from_title, "Helm, while you were away");
        assert!(
            a.step(&[row("c1", Unread, "Docs", "Finished a reply")], Some("tg"))
                .is_none(),
            "the alert went into the queue once"
        );

        // A fresh approval ask of that person waits there too: its row carries the question and
        // the buttons.
        let opts = vec!["Allow".to_owned(), "Deny".to_owned()];
        assert!(ask_out(
            &db,
            std::slice::from_ref(&gated),
            &line,
            "pe",
            "a-1",
            "Docs needs your approval.",
            &opts
        ));
        let ask_row = db
            .snapshot(|tx| tg_ledger::by_ask_id(tx, "a-1"))
            .unwrap()
            .unwrap();
        assert_eq!(ask_row.kind, tg_ledger::Kind::Approval);
        assert_eq!(ask_row.options, opts);
        assert_eq!(ask_row.state, tg_ledger::State::Pending);
        assert!(rx.try_recv().is_err(), "the gate keeps the phone quiet");

        // Settled before it reached the phone: its row closes quietly and nothing goes up.
        tell_done(&db, &line, "pe", "a-1", "No longer waiting.");
        assert_eq!(
            db.snapshot(|tx| tg_ledger::state_of(tx, &ask_row.id))
                .unwrap(),
            Some(tg_ledger::State::Dropped),
            "the queued row is dropped with its reason"
        );
        assert!(rx.try_recv().is_err(), "nothing to take down on the phone");

        // Switch off: exactly today's path — buttons up, and their taking-down too.
        let off = chan(dir.path(), "q", "qq", false);
        assert!(ask_out(
            &db,
            &[off],
            &line,
            "qq",
            "a-2",
            "Docs needs your approval.",
            &opts
        ));
        let (_l, frame) = rx.try_recv().unwrap();
        assert_eq!(frame["type"], "telegram_ask");
        tell_done(&db, &line, "qq", "a-2", "Answered in Helm.");
        let (_l, frame) = rx.try_recv().unwrap();
        assert_eq!(frame["type"], "telegram_ask_done");
    }

    #[test]
    fn attached_files_are_kinded_by_name_and_size_with_refusals_that_say_why() {
        // (file name, size in bytes, the kind it becomes)
        let photo_cap = PHOTO_MAX_BYTES;
        let host_cap = MAX_FILE_BYTES_HOST;
        let kinds: Vec<(&str, u64, &str)> = vec![
            ("C:/x/a.jpg", 10, "photo"),
            ("C:/x/b.PNG", photo_cap, "photo"),
            ("C:/x/c.webp", photo_cap + 1, "document"), // too big for a photo, fine as a document
            ("C:/x/d.jpeg", host_cap, "document"),
            ("C:/x/e.mp4", host_cap, "video"),
            ("C:/x/f.MOV", 1, "video"),
            ("C:/x/g.gif", photo_cap + 1, "document"), // an odd image never goes as a photo here
            ("C:/x/report.pdf", host_cap - 1, "document"),
            ("C:/no/extension", 5, "document"),
        ];
        for (name, size, want) in kinds {
            assert_eq!(
                classify(Path::new(name), size),
                Ok(want),
                "{name} at {size}"
            );
        }
        // Over the cap: refused before anything is read, naming the path, the actual bytes and
        // the cap in the sentence.
        let big = Path::new("C:/x/clip.mp4");
        let e = classify(big, host_cap + 1).unwrap_err();
        assert!(
            e.contains(&big.display().to_string())
                && e.contains(&(host_cap + 1).to_string())
                && e.contains(&host_cap.to_string()),
            "the size refusal says why: {e}"
        );
        // A relative path and a missing file are refused with the path in the sentence; a
        // present one comes back kinded, with its bytes.
        let rel = Path::new("pics/cat.png");
        let e = read_attached(rel).unwrap_err();
        assert!(
            e.contains(&rel.display().to_string()) && e.contains("nothing was sent"),
            "the relative refusal names the path: {e}"
        );
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone.png");
        let e = read_attached(&gone).unwrap_err();
        assert!(
            e.contains(&gone.display().to_string()) && e.contains("nothing was sent"),
            "the missing-file refusal names the path: {e}"
        );
        let note = dir.path().join("note.txt");
        std::fs::write(&note, b"hi").unwrap();
        let got = read_attached(&note).unwrap();
        assert_eq!((got.0, got.1.as_slice()), ("document", &b"hi"[..]));
        // Another name for the same file (a stream, a trailing dot) is not a plain path.
        #[cfg(windows)]
        for alias in [
            format!("{}::$DATA", note.display()),
            format!("{}.", note.display()),
        ] {
            let e = read_attached(Path::new(&alias)).unwrap_err();
            assert!(
                e.contains(&alias) && e.contains("not a plain file path"),
                "the alias refusal names the path and says why: {e}"
            );
        }
        // Places credentials live are refused whole with the reason in the sentence — even when
        // the file is right there and perfectly readable. Sign-in store under a dot-claude
        // folder, ssh directory, an .env file: none of them goes anywhere near the line.
        for secret in [".claude/.credentials.json", ".ssh/id_ed25519", "app/.env"] {
            let p = dir.path().join(secret);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"do not send me").unwrap();
            let e = read_attached(&p).unwrap_err();
            assert!(
                e.contains(&p.display().to_string()) && e.contains("credentials"),
                "the secret-path refusal names the path and says why: {e}"
            );
        }
    }

    #[test]
    fn the_file_request_frame_carries_exactly_the_fields_the_hub_reads() {
        let f = tg_file_frame("pe", "video", "clip.mp4", "video/mp4", "aGk=", "");
        assert_eq!(f["type"], "tg_file");
        assert_eq!(f["personId"], "pe");
        assert_eq!(f["kind"], "video");
        assert_eq!(f["name"], "clip.mp4");
        assert_eq!(f["mediaType"], "video/mp4");
        assert_eq!(f["data"], "aGk=");
        assert_eq!(f["caption"], "");
        assert!(
            f.get("id").is_none(),
            "the line makes the id, not the frame"
        );
        // A profile the hub does not know sends no claim at all: an empty personId would be read
        // as a claimed person and the hub would drop the frame whole, like every other frame
        // that leaves the person out (`named_from`).
        let anon = tg_file_frame("", "document", "n.txt", "", "aGk=", "");
        assert!(
            anon.get("personId").is_none(),
            "an unlinked profile claims no person: {anon}"
        );
    }

    /// The refusal in a person's own Telegram chat is for the turn that came from their phone:
    /// its answer reaches them there, and a send would say the same thing twice. A turn set off
    /// in Helm — typed here, a schedule's run — reaches only this window, so its send goes
    /// through like any other.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_own_chat_refusal_reads_what_set_the_turn_off() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = helm_core::db::MigrationRegistry::new();
        helm_chats::register_migrations(&mut reg);
        helm_profiles::register_migrations(&mut reg);
        crate::register_migrations(&mut reg);
        let db = Arc::new(Database::open(&dir.path().join("t.db"), &reg).unwrap());
        let home = db
            .write(|tx| {
                let home = helm_profiles::store::ensure_home(tx, 1).unwrap().id;
                tx.execute(
                    "UPDATE profiles SET name = 'Alex', hub_person_id = 'pa' WHERE id = ?1",
                    [&home],
                )?;
                tx.execute(
                    "INSERT INTO projects (id, name, created_at) VALUES ('p', 'P', 1)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO chats (id, project_id, title, profile_id, created_at, updated_at)
                     VALUES ('tg', 'p', 'Telegram chat', ?1, 1, 1)",
                    [&home],
                )?;
                Ok::<_, rusqlite::Error>(home)
            })
            .unwrap();
        let profile = helm_core::profile::Profile::open(&dir.path().join("prof")).unwrap();
        let prof_dir = profile.dir.clone();
        let paths = crate::people::telegram_paths(&prof_dir, &home);
        telegram::save_tag(
            &paths.tag,
            Some(&telegram::ActiveTag {
                chat_id: "tg".into(),
                started_at: 0,
                tokens_at_start: 0,
                gate_tokens: 0,
            }),
        )
        .unwrap();
        telegram::save_policy(
            &paths.policy,
            telegram::PolicyFile {
                gate: false,
                quiet: false,
                ..Default::default()
            },
        )
        .unwrap();
        let (line, mut rx) = LineHandle::detached_for_tests();
        line.set_online_for_tests();
        let mut services = helm_ipc::Services::new();
        services.insert(Arc::new(profile));
        services.insert(db.clone());
        services.insert(line.clone());
        let services = Arc::new(services);
        let ctx = || ToolCtx {
            caller_chat_id: "tg".into(),
            is_child: false,
            tool_call_id: None,
            origin: helm_hosttools::CallOrigin::Agent,
            services: services.clone(),
            events: Arc::new(helm_ipc::NullSink),
            ops: None,
        };
        let say = |origin: &str, at: i64| {
            db.write(|tx| {
                tx.execute(
                    "INSERT INTO submissions (id, chat_id, text, state, created_at)
                     VALUES (?1, 'tg', 'a note', 'complete', ?2)",
                    rusqlite::params![format!("s-{origin}"), at],
                )?;
                tx.execute(
                    "INSERT INTO submission_meta (submission_id, origin) VALUES (?1, ?2)",
                    rusqlite::params![format!("s-{origin}"), origin],
                )
            })
            .unwrap();
        };
        let now = helm_core::now_ms();
        // The turn came from their phone: its answer reaches them there, so the send is refused.
        say("telegram", now - 3000);
        let e = send(ctx(), json!({"text": "hello"}))
            .await
            .expect_err("the phone turn is refused")
            .text();
        assert!(e.contains("write the text as your answer"), "{e}");
        assert!(rx.try_recv().is_err(), "nothing was sent");
        // The turn was typed in Helm: its words reach only this window, so the send goes through.
        say("typed", now - 2000);
        let out = send(ctx(), json!({"text": "hello"}))
            .await
            .expect("the typed turn sends");
        assert_eq!(out["sent"], json!(true));
        let (_, frame) = rx.try_recv().expect("the frame is on the line");
        assert_eq!(frame["type"], "telegram_notify");
        assert_eq!(frame["personId"], "pa");
        assert_eq!(frame["text"], "Telegram chat: hello");
        // A schedule's run reaches only this window too.
        say("schedule", now - 1000);
        send(ctx(), json!({"text": "hello"}))
            .await
            .expect("the schedule sends");
        let (_, frame) = rx.try_recv().expect("the frame is on the line");
        assert_eq!(frame["text"], "Telegram chat: hello");

        // With the queue on, a chat's message waits for the Telegram chat. What was said to a
        // room speaker is never put in front of that chat: it goes straight to the phone.
        telegram::save_policy(
            &paths.policy,
            telegram::PolicyFile {
                gate: true,
                quiet: false,
                ..Default::default()
            },
        )
        .unwrap();
        let folder = crate::channel::speaker_folder(&prof_dir).join(&home);
        for (chat, cwd, queued) in [
            ("work", "C:/work".to_owned(), true),
            ("spoken", folder.to_string_lossy().into_owned(), false),
        ] {
            db.write(|tx| {
                tx.execute(
                    "INSERT INTO projects (id, name, path, created_at) VALUES (?1, ?1, ?2, 1)",
                    rusqlite::params![format!("p-{chat}"), cwd],
                )?;
                tx.execute(
                    "INSERT INTO chats (id, project_id, title, profile_id, created_at, updated_at)
                     VALUES (?1, ?2, 'Kitchen', ?3, 1, 1)",
                    rusqlite::params![chat, format!("p-{chat}"), home],
                )
            })
            .unwrap();
            let ctx = ToolCtx {
                caller_chat_id: chat.into(),
                ..ctx()
            };
            let out = send(ctx, json!({"text": "milk"})).await.expect(chat);
            assert_eq!(out["accepted"] == json!(true), queued, "{chat}: {out}");
            assert_eq!(rx.try_recv().is_err(), queued, "{chat}");
        }
    }
}
