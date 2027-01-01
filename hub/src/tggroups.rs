//! Helm's Telegram bot in groups.
//!
//! - **Only the groups the hub lists.** `HUB_TELEGRAM_GROUPS` names each group the bot takes part
//!   in (`<group chat id>:<person>[:<label>]`): its chat id, the hub person whose Helm answers it,
//!   and an optional label for the hub's own log. Unset or empty: no groups, and every group
//!   message is dropped as before. The group itself is what was allowed, so any member of a listed
//!   group is taken, whether or not they are on the allow-list.
//! - **Drop silently.** A message from a bot (this one included, so it never answers itself), a
//!   post made as a chat (`sender_chat`: a channel, or an anonymous admin), a message in a group
//!   that is not listed and a button tap in any group get nothing at all: no forward and no reply.
//!   Commands in a group are never honoured; they travel as plain text.
//! - **The hub forwards, Helm decides.** Every message of a listed group goes to the person's Helm
//!   as one `telegram_group` frame with a `mentioned` flag ([`mentioned`]); Helm applies the
//!   group's mode (answer only when mentioned, listen, or capture), so changing a mode needs no
//!   change here.
//! - **Text only.** The text or caption goes through; a file is named by its label line with
//!   [`NOT_PASSED`], and nothing is downloaded or transcribed. A reply carries who it replies to
//!   and their text, cut to [`MAX_QUOTE`] characters.
//! - **Queue.** Each group has its own queue in memory, sent down the person's routed line, held
//!   until `telegram_group_ack`, sent again every [`RESEND_AFTER`] and dropped after the queue
//!   lifetime. At most the queue's size wait; past that the oldest goes. Nothing is ever said in a
//!   group about Helm being offline, and no PC is started or woken for a group.
//! - **Speaking in a group.** Helm asks with `tg_group` (`send` or `react`) and is answered with
//!   `tg_group_result` on the line that asked. Only a PC that acts for the group's person may ask,
//!   and at most [`CALLS_PER_MINUTE`] calls a group go out a minute (Telegram's own group limit).
//! - **Logs** carry a group's label (else its id) and counts, never message text.

use crate::lines::Lines;
use crate::relay::{Route, Upstream};
use crate::telegram::{
    cut, file_line, forwarded_from, Handled, TelegramApi, MAX_QUOTE, MAX_TEXT, RESEND_AFTER,
    SEEN_UPDATES,
};
use crate::tgformat::{is_parse_error, render, Format};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The most calls the bot makes into one group a minute: Telegram's own limit for a group.
pub const CALLS_PER_MINUTE: usize = 20;
/// Behind a file's label line: files stay out of groups.
pub const NOT_PASSED: &str = "(not passed on in groups)";
/// The longest reaction taken, in characters: one emoji with its modifiers.
const MAX_EMOJI: usize = 16;
/// How often a failed `getMe` is tried again: without it nobody can mention the bot.
const IDENTIFY_EVERY_MS: i64 = 60_000;

pub const NOT_LISTED: &str = "This group is not listed on the hub, so nothing was sent.";
pub const NOT_YOURS: &str =
    "This PC does not act for the person this group belongs to, so nothing was sent.";
pub const TOO_MANY: &str = "The bot has already made 20 calls into this group in the last \
                            minute, Telegram's limit, so nothing was sent. Try again in a minute.";

/// One entry of `HUB_TELEGRAM_GROUPS`: the group's chat id, the person as written and the label.
pub type GroupEntry = (i64, String, Option<String>);

/// A listed group, its person resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupConfig {
    pub id: i64,
    pub person: i64,
    pub label: Option<String>,
}

/// `<group chat id>:<person>[:<label>],...`. A group's id is negative and listed once; the person
/// is written as for `HUB_TELEGRAM_ALLOWED_USERS`; the label is 1-40 letters, digits, spaces, `-`
/// or `_`. Empty: no groups.
pub fn parse_groups(list: &str) -> Result<Vec<GroupEntry>, String> {
    const BAD: &str = "HUB_TELEGRAM_GROUPS must be entries of <group chat id>:<person>[:<label>], \
                       each id a negative number";
    let mut out: Vec<GroupEntry> = Vec::new();
    for part in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let mut bits = part.splitn(3, ':').map(str::trim);
        let id = bits
            .next()
            .and_then(|id| id.parse::<i64>().ok())
            .filter(|n| *n < 0)
            .ok_or_else(|| BAD.to_owned())?;
        let person = bits
            .next()
            .filter(|p| {
                !p.is_empty() && p.chars().count() <= 64 && !p.chars().any(char::is_control)
            })
            .ok_or_else(|| format!("HUB_TELEGRAM_GROUPS: group {id} needs a person"))?;
        let label = match bits.next() {
            None => None,
            Some(l) if valid_label(l) => Some(l.to_owned()),
            Some(_) => {
                return Err(format!(
                    "HUB_TELEGRAM_GROUPS: the label of group {id} must be 1-40 letters, digits, \
                     spaces, - or _"
                ))
            }
        };
        if out.iter().any(|(g, _, _)| *g == id) {
            return Err(format!("Telegram group {id} is listed twice"));
        }
        out.push((id, person.to_owned(), label));
    }
    Ok(out)
}

fn valid_label(l: &str) -> bool {
    (1..=40).contains(&l.chars().count())
        && l.chars()
            .all(|c| c.is_alphanumeric() || c == ' ' || c == '-' || c == '_')
}

/// Who the bot is, from `getMe`: what a mention of it looks like.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BotIdentity {
    pub id: i64,
    pub username: Option<String>,
    pub first_name: Option<String>,
    /// Whether the bot's group privacy is off, so it reads every group message and not only the
    /// ones it is mentioned in (`can_read_all_group_messages`). `None` when `getMe` does not say.
    pub reads_all: Option<bool>,
}

impl BotIdentity {
    /// From `getMe`'s answer; `None` when it does not say who the bot is.
    pub fn from_get_me(me: &Value) -> Option<Self> {
        let text = |k: &str| {
            me.get(k)
                .and_then(Value::as_str)
                .map(|s| s.trim().trim_start_matches('@').to_owned())
                .filter(|s| !s.is_empty())
        };
        Some(BotIdentity {
            id: me.get("id").and_then(Value::as_i64)?,
            username: text("username"),
            first_name: text("first_name"),
            reads_all: me
                .get("can_read_all_group_messages")
                .and_then(Value::as_bool),
        })
    }
}

/// The text from `offset` for `length` UTF-16 units, which is how Telegram places an entity.
fn slice_units(units: &[u16], entity: &Value) -> Option<String> {
    let at = |k: &str| entity.get(k).and_then(Value::as_u64).map(|n| n as usize);
    let (offset, length) = (at("offset")?, at("length")?);
    let piece = units.get(offset..offset.checked_add(length)?)?;
    Some(String::from_utf16_lossy(piece))
}

/// Whether `needle` stands in `hay` as a whole word: no letter, digit or `_` either side.
fn has_word(hay: &str, needle: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    hay.match_indices(needle).any(|(i, m)| {
        !hay[..i].chars().next_back().is_some_and(word)
            && !hay[i + m.len()..].chars().next().is_some_and(word)
    })
}

/// Whether a group message is addressed to the bot: an `@` mention of it (in the text or a
/// caption), a mention of it by name that links its account, a command addressed to it, a reply
/// to one of its messages, or its username or first name standing in the text as a whole word.
/// Letter case never matters.
pub fn mentioned(msg: &Value, bot: &BotIdentity) -> bool {
    if msg
        .pointer("/reply_to_message/from/id")
        .and_then(Value::as_i64)
        == Some(bot.id)
    {
        return true;
    }
    let (text, entities) = match msg.get("text").and_then(Value::as_str) {
        Some(t) => (t, msg.get("entities")),
        None => (
            msg.get("caption").and_then(Value::as_str).unwrap_or(""),
            msg.get("caption_entities"),
        ),
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    let handle = bot
        .username
        .as_deref()
        .map(|u| format!("@{u}").to_lowercase());
    for e in entities.and_then(Value::as_array).into_iter().flatten() {
        let piece = || slice_units(&units, e).map(|p| p.to_lowercase());
        let hit = match e.get("type").and_then(Value::as_str) {
            Some("text_mention") => e.pointer("/user/id").and_then(Value::as_i64) == Some(bot.id),
            Some("mention") => handle.is_some() && piece() == handle,
            Some("bot_command") => handle
                .as_deref()
                .is_some_and(|h| piece().is_some_and(|p| p.ends_with(h))),
            _ => false,
        };
        if hit {
            return true;
        }
    }
    let lower = text.to_lowercase();
    [bot.username.as_deref(), bot.first_name.as_deref()]
        .into_iter()
        .flatten()
        .map(str::to_lowercase)
        .any(|name| !name.is_empty() && has_word(&lower, &name))
}

/// A sender's name as a person reads it: first and last name, else the username.
pub(crate) fn display_name(from: Option<&Value>) -> String {
    let text = |k: &str| {
        from.and_then(|f| f.get(k))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let name = format!("{} {}", text("first_name"), text("last_name"))
        .trim()
        .to_owned();
    match (name.is_empty(), text("username")) {
        (false, _) => name,
        (true, u) if !u.is_empty() => u,
        _ => "Someone".to_owned(),
    }
}

/// The text a group message carries to Helm: its text or caption, and a line naming any file.
/// A message its sender forwarded starts with a line saying whose words it is. `None` when there
/// is nothing to pass on (a sticker, someone joining).
fn group_text(msg: &Value) -> Option<String> {
    let said = own_text(msg)?;
    Some(match forwarded_from(msg) {
        Some(who) => format!("[Forwarded from {who}, not written by the sender]\n{said}"),
        None => said,
    })
}

fn own_text(msg: &Value) -> Option<String> {
    let body = msg
        .get("text")
        .and_then(Value::as_str)
        .or_else(|| msg.get("caption").and_then(Value::as_str))
        .unwrap_or("")
        .trim();
    let file = file_line(msg).map(|l| format!("{l} {NOT_PASSED}"));
    match (body.is_empty(), file) {
        (true, None) => None,
        (true, Some(f)) => Some(f),
        (false, None) => Some(body.to_owned()),
        (false, Some(f)) => Some(format!("{body}\n{f}")),
    }
}

/// What a reply answers: the message's number, who wrote it and its text (the part quoted, else
/// the whole text, else its file's label), on one line and cut. A forum topic's own opening
/// message is not a reply.
fn reply_of(msg: &Value) -> Value {
    let Some(r) = msg.get("reply_to_message") else {
        return Value::Null;
    };
    if r.get("forum_topic_created").is_some() {
        return Value::Null;
    }
    let text = msg
        .pointer("/quote/text")
        .or_else(|| r.get("text"))
        .or_else(|| r.get("caption"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| file_line(r))
        .unwrap_or_default();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let from = match forwarded_from(r) {
        Some(who) => format!("{who}, forwarded by {}", display_name(r.get("from"))),
        None => display_name(r.get("from")),
    };
    json!({
        "messageId": r.get("message_id").and_then(Value::as_i64),
        "from": from,
        "text": cut(&text, MAX_QUOTE),
    })
}

/// The `telegram_group` frame for one message of group `group`, sent as `id` for `person`;
/// `ageMinutes` is filled in each time it goes down the line. `sender` is the hub person whose
/// linked account wrote it, if any. `None` when the message carries nothing to pass on.
pub fn group_frame(
    id: &str,
    person: i64,
    group: i64,
    msg: &Value,
    sender: Option<i64>,
    mentioned: bool,
    now: i64,
) -> Option<Value> {
    let text = group_text(msg)?;
    let from = msg.get("from");
    Some(json!({
        "type": "telegram_group",
        "id": id,
        "personId": person.to_string(),
        "groupId": group.to_string(),
        "groupTitle": msg.pointer("/chat/title").and_then(Value::as_str).unwrap_or(""),
        "messageId": msg.get("message_id").and_then(Value::as_i64),
        "from": {
            "id": from.and_then(|f| f.get("id")).and_then(Value::as_i64),
            "name": display_name(from),
            "username": from.and_then(|f| f.get("username")).and_then(Value::as_str),
            "personId": sender.map(|p| p.to_string()),
        },
        "text": text,
        "sentAt": msg.get("date").and_then(Value::as_i64).map_or(now, |s| s * 1000),
        "ageMinutes": Value::Null,
        "mentioned": mentioned,
        "replyTo": reply_of(msg),
    }))
}

/// One message waiting for Helm's acknowledgement.
#[derive(Debug, Clone)]
struct Waiting {
    id: String,
    frame: Value,
    sent_at_ms: i64,
    /// The connection it went down, while it waits for the acknowledgement.
    sent_on: Option<u64>,
    /// When it last went down that connection, for the resend timer.
    sent_down_ms: i64,
}

#[derive(Default)]
struct GroupState {
    queue: VecDeque<Waiting>,
    /// When each call into the group went out in the last minute, oldest first.
    calls: VecDeque<i64>,
}

struct Group {
    cfg: GroupConfig,
    /// The person's routed line: the PC that takes their Telegram.
    route: Arc<dyn Route>,
    state: Mutex<GroupState>,
}

impl Group {
    fn st(&self) -> std::sync::MutexGuard<'_, GroupState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// What the log calls the group.
    fn name(&self) -> String {
        self.cfg
            .label
            .clone()
            .unwrap_or_else(|| format!("group {}", self.cfg.id))
    }

    /// Send what is due, in order; drop what outlived `lifetime_ms`. The number sent.
    fn flush(&self, now: i64, lifetime_ms: i64) -> usize {
        let generation = self.route.generation();
        let resend_ms = RESEND_AFTER.as_millis() as i64;
        let mut st = self.st();
        for q in st.queue.iter_mut() {
            // A message stays with the machine it went to while that line is up.
            if q.sent_on.is_some_and(|g| !self.route.holds(g)) {
                q.sent_on = None;
            }
        }
        let before = st.queue.len();
        st.queue.retain(|q| now - q.sent_at_ms <= lifetime_ms);
        let expired = before - st.queue.len();
        if expired > 0 {
            eprintln!(
                "telegram: {}: {expired} message(s) expired before Helm took them",
                self.name()
            );
        }
        let Some(generation) = generation else {
            return 0;
        };
        let mut sent = 0;
        for q in st.queue.iter_mut() {
            if q.sent_on.is_some() && now - q.sent_down_ms < resend_ms {
                continue;
            }
            let age = (now - q.sent_at_ms) / 60_000;
            let mut frame = q.frame.clone();
            frame["ageMinutes"] = if age >= 1 { json!(age) } else { Value::Null };
            let on = q.sent_on.unwrap_or(generation);
            if !self.route.send_on(on, &frame) {
                // The line dropped: this one and the rest go on the next one, in order.
                q.sent_on = None;
                break;
            }
            q.sent_on = Some(on);
            q.sent_down_ms = now;
            sent += 1;
        }
        sent
    }
}

/// Every group the hub lists, their queues and the bot's own identity.
pub struct Groups {
    groups: Vec<Group>,
    lifetime_ms: i64,
    queue_max: usize,
    /// How a text is rendered before it is sent into a group (`HUB_TELEGRAM_FORMAT`).
    format: Format,
    identity: Mutex<Option<BotIdentity>>,
    /// When `getMe` was last tried for the identity.
    identify_tried: Mutex<Option<i64>>,
    /// The most recent group `update_id`s handled, oldest first.
    seen: Mutex<VecDeque<i64>>,
}

impl Groups {
    /// The listed groups, each with the route its messages go down, a queue lifetime and the most
    /// messages each group's queue holds.
    pub fn new(list: Vec<(GroupConfig, Arc<dyn Route>)>, lifetime: Duration, max: usize) -> Self {
        Groups {
            groups: list
                .into_iter()
                .map(|(cfg, route)| Group {
                    cfg,
                    route,
                    state: Mutex::new(GroupState::default()),
                })
                .collect(),
            lifetime_ms: lifetime.as_millis() as i64,
            queue_max: max.max(1),
            format: Format::default(),
            identity: Mutex::new(None),
            identify_tried: Mutex::new(None),
            seen: Mutex::new(VecDeque::new()),
        }
    }

    /// No groups: every group message is dropped.
    pub fn none() -> Self {
        Self::new(Vec::new(), Duration::ZERO, 1)
    }

    /// How texts are rendered before they are sent into a group.
    pub fn with_format(mut self, format: Format) -> Self {
        self.format = format;
        self
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// The labels (else ids) of the listed groups, for the start-up log.
    pub fn names(&self) -> Vec<String> {
        self.groups.iter().map(Group::name).collect()
    }

    fn find(&self, id: i64) -> Option<&Group> {
        self.groups.iter().find(|g| g.cfg.id == id)
    }

    /// The bot's identity, once `getMe` has answered.
    pub fn identity(&self) -> Option<BotIdentity> {
        self.identity
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn set_identity(&self, bot: BotIdentity) {
        *self.identity.lock().unwrap_or_else(|p| p.into_inner()) = Some(bot);
    }

    /// Ask `getMe` who the bot is. Until it answers, nothing counts as a mention.
    pub async fn identify(&self, api: &dyn TelegramApi, now: i64) -> Result<(), String> {
        *self
            .identify_tried
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(now);
        let me = api
            .call("getMe", json!({}))
            .await
            .map_err(|e| e.description)?;
        let bot = BotIdentity::from_get_me(&me).ok_or("getMe did not say who the bot is")?;
        match bot.reads_all {
            Some(true) => eprintln!("telegram: the bot reads every group message: yes"),
            Some(false) => eprintln!(
                "telegram: the bot reads every group message: no — turn group privacy off in \
                 BotFather, or untagged group messages never arrive"
            ),
            None => {}
        }
        self.set_identity(bot);
        Ok(())
    }

    /// How many messages wait in all the groups' queues, sent or not.
    pub fn queued(&self) -> usize {
        self.groups.iter().map(|g| g.st().queue.len()).sum()
    }

    /// A group's update, or `None` when the update is not from a group and the private path takes
    /// it. A tap in a group, or a message that is not taken, is [`Handled::Ignored`]. `who` says
    /// which hub person a Telegram account is linked to.
    pub fn on_update(
        &self,
        update: &Value,
        now: i64,
        who: &dyn Fn(i64) -> Option<i64>,
    ) -> Option<Handled> {
        let in_group =
            |t: Option<&Value>| matches!(t.and_then(Value::as_str), Some("group" | "supergroup"));
        if let Some(q) = update.get("callback_query") {
            // The bot never posts buttons in a group, and asks stay private.
            return in_group(q.pointer("/message/chat/type")).then_some(Handled::Ignored);
        }
        let msg = update.get("message")?;
        if !in_group(msg.pointer("/chat/type")) {
            return None;
        }
        Some(self.on_message(update, msg, now, who))
    }

    fn on_message(
        &self,
        update: &Value,
        msg: &Value,
        now: i64,
        who: &dyn Fn(i64) -> Option<i64>,
    ) -> Handled {
        // Before anything else: nothing a bot wrote is taken, this bot's own messages included, so
        // the bot can never answer itself; nor a post made in a chat's name.
        if msg.pointer("/from/is_bot").and_then(Value::as_bool) != Some(false)
            || msg.get("sender_chat").is_some()
        {
            return Handled::Ignored;
        }
        let Some(group) = msg
            .pointer("/chat/id")
            .and_then(Value::as_i64)
            .and_then(|id| self.find(id))
        else {
            return Handled::Ignored;
        };
        if let Some(id) = update.get("update_id").and_then(Value::as_i64) {
            let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
            if seen.contains(&id) {
                return Handled::Duplicate;
            }
            if seen.len() >= SEEN_UPDATES {
                seen.pop_front();
            }
            seen.push_back(id);
        }
        let hit = self.identity().is_some_and(|bot| mentioned(msg, &bot));
        let id = uuid::Uuid::new_v4().to_string();
        let sender = msg
            .pointer("/from/id")
            .and_then(Value::as_i64)
            .and_then(who);
        let Some(frame) = group_frame(&id, group.cfg.person, group.cfg.id, msg, sender, hit, now)
        else {
            return Handled::Ignored;
        };
        {
            let mut st = group.st();
            if st.queue.len() >= self.queue_max {
                st.queue.pop_front();
                eprintln!(
                    "telegram: {}: the queue is full; the oldest message was dropped",
                    group.name()
                );
            }
            st.queue.push_back(Waiting {
                id,
                sent_at_ms: frame["sentAt"].as_i64().unwrap_or(now),
                frame,
                sent_on: None,
                sent_down_ms: now,
            });
        }
        group.flush(now, self.lifetime_ms);
        Handled::Group
    }

    /// Helm has the message: it leaves the queue of the group it was for, when that group is the
    /// acknowledging person's.
    pub fn on_ack(&self, person: i64, id: &str) {
        for g in self.groups.iter().filter(|g| g.cfg.person == person) {
            g.st().queue.retain(|q| q.id != id);
        }
    }

    /// Send what is due in every group. The number sent.
    pub fn flush(&self, now: i64) -> usize {
        self.groups
            .iter()
            .map(|g| g.flush(now, self.lifetime_ms))
            .sum()
    }

    /// One tick: flush the queues, and ask `getMe` again while the bot's identity is unknown.
    pub async fn tick(&self, api: &dyn TelegramApi, now: i64) {
        self.flush(now);
        let due = self.identity().is_none()
            && self
                .identify_tried
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none_or(|t| now - t >= IDENTIFY_EVERY_MS);
        if due {
            if let Err(e) = self.identify(api, now).await {
                eprintln!("telegram: getMe for the groups failed: {e}");
            }
        }
    }

    /// The answer to a `tg_group` from the machine `client_id`: post a message into a listed group
    /// or set (or, with an empty emoji, take back) the bot's reaction to one of its messages.
    pub async fn answer(
        &self,
        api: &dyn TelegramApi,
        lines: &Lines,
        client_id: i64,
        u: &Upstream,
        now: i64,
    ) -> Value {
        let Upstream::TgGroup {
            id,
            op,
            person_id,
            group_id,
            text,
            reply_to,
            message_id,
            emoji,
        } = u
        else {
            return json!({});
        };
        let refused =
            |why: &str| json!({ "type": "tg_group_result", "id": id, "ok": false, "error": why });
        let Some(group) = group_id
            .trim()
            .parse::<i64>()
            .ok()
            .and_then(|g| self.find(g))
        else {
            return refused(NOT_LISTED);
        };
        match person_id.trim().parse::<i64>() {
            Ok(p) if p == group.cfg.person && lines.may_act_as(client_id, p) => {}
            _ => return refused(NOT_YOURS),
        }
        let chat = group.cfg.id;
        // The bare text to resend with if the Bot API refuses the markup as unparseable.
        let mut parse_fallback: Option<String> = None;
        let (method, body) = match op.as_str() {
            "send" => {
                let text = text.as_deref().unwrap_or("");
                if text.trim().is_empty() {
                    return refused("The message is empty, so nothing was sent.");
                }
                if text.chars().count() > MAX_TEXT {
                    return refused(&format!(
                        "The message is longer than {MAX_TEXT} characters, so nothing was sent."
                    ));
                }
                let rendered = render(text);
                let mut body = json!({ "chat_id": chat });
                match self.format {
                    Format::Plain => body["text"] = json!(rendered.plain),
                    Format::Html => {
                        body["text"] = json!(rendered.html);
                        body["parse_mode"] = json!("HTML");
                        parse_fallback = Some(rendered.plain);
                    }
                }
                match reply_to {
                    None => {}
                    Some(n) if *n > 0 => {
                        body["reply_parameters"] =
                            json!({ "message_id": n, "allow_sending_without_reply": true });
                    }
                    Some(_) => {
                        return refused("replyTo must be a message number, so nothing was sent.")
                    }
                }
                ("sendMessage", body)
            }
            "react" => {
                let Some(message) = message_id.filter(|n| *n > 0) else {
                    return refused("messageId must be a message number, so nothing was changed.");
                };
                let emoji = emoji.as_deref().unwrap_or("").trim();
                if emoji.chars().count() > MAX_EMOJI
                    || emoji.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    return refused(
                        "The reaction must be one emoji, or empty to take the reaction back, so \
                         nothing was changed.",
                    );
                }
                let reaction = if emoji.is_empty() {
                    json!([])
                } else {
                    json!([{ "type": "emoji", "emoji": emoji }])
                };
                (
                    "setMessageReaction",
                    json!({ "chat_id": chat, "message_id": message, "reaction": reaction }),
                )
            }
            other => {
                return refused(&format!(
                    "Unknown group operation {:?}: it is send or react.",
                    cut(other, 20)
                ))
            }
        };
        {
            let mut st = group.st();
            st.calls.retain(|t| now - t < 60_000);
            if st.calls.len() >= CALLS_PER_MINUTE {
                return refused(TOO_MANY);
            }
            st.calls.push_back(now);
        }
        let mut result = api.call(method, body.clone()).await;
        // If the Bot API refused the markup as unparseable, resend it once as the bare text,
        // with no parse mode.
        if matches!(&result, Err(e) if is_parse_error(&e.description)) {
            if let Some(plain) = &parse_fallback {
                let mut retry = body;
                retry["text"] = json!(plain);
                if let Some(obj) = retry.as_object_mut() {
                    obj.remove("parse_mode");
                }
                result = api.call("sendMessage", retry).await;
            }
        }
        match result {
            Ok(r) if method == "sendMessage" => json!({
                "type": "tg_group_result", "id": id, "ok": true,
                "messageId": r.get("message_id").and_then(Value::as_i64),
            }),
            Ok(_) => json!({ "type": "tg_group_result", "id": id, "ok": true }),
            // The Bot API's own words; the real client has already taken the token out of them.
            Err(e) => {
                eprintln!(
                    "telegram: {}: {method} failed: {}",
                    group.name(),
                    e.description
                );
                refused(&e.description)
            }
        }
    }
}
