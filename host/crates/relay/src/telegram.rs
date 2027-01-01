//! The Telegram side of the line, on the PC.
//!
//! - **Origin.** A message from the bot enters its chat with origin `telegram`
//!   ([`TELEGRAM_ORIGIN`]), never as typed. Helm's consent check counts only typed messages, so a
//!   Telegram message never counts as consent, whatever it says (trust-boundary item e).
//! - **The active Telegram chat.** One chat carries the tag. An inbound message attaches to it;
//!   with no tag, or once the tag has expired (age or token threshold, or the chat was archived
//!   or deleted), Helm starts a new chat named `Telegram <profile name> <date>`. The tag is a small
//!   file in the profile, `relay/telegram-chat.json`.
//! - **Queued messages** arrive marked with how long ago they were sent.
//! - **The limits** (age and tokens), the away-alerts switch ([`crate::notify`]) and the model
//!   and effort new Telegram chats open with are set in Settings → Hub and kept beside the tag,
//!   in `relay/telegram-policy.json`; Settings can also drop the tag so the next message starts
//!   fresh. With no model or effort saved, a new Telegram chat opens on the same model and effort
//!   as any other new chat.
//! - **Answered questions.** The hub ids of replies that answered a question are kept in
//!   `relay/telegram-answered.json`, so a resend after a restart is not taken as a new prompt.
//!
//! - **Rendering** for the phone: a short status line while a turn runs, the final answer cut
//!   with a "reply more" hint, questions as numbered options. No thinking, no tool cards.
//!
//! Delivering into a chat goes through [`ChatPort`]; the real one and the mirror are in
//! [`crate::sink`].

use helm_chats::types::SubmissionOrigin;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The origin every Telegram message is stored with.
pub const TELEGRAM_ORIGIN: SubmissionOrigin = SubmissionOrigin::Telegram;

/// When the tag drops on its own. Defaults: a day, or 400k tokens used in the chat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TagPolicy {
    pub max_age_ms: i64,
    pub max_tokens: u64,
}

const HOUR_MS: i64 = 60 * 60 * 1000;
/// The limits Settings accepts: an hour to 30 days, 10k to 5M tokens.
pub const AGE_HOURS: std::ops::RangeInclusive<i64> = 1..=720;
pub const TOKENS: std::ops::RangeInclusive<u64> = 10_000..=5_000_000;

impl Default for TagPolicy {
    fn default() -> Self {
        TagPolicy {
            max_age_ms: 24 * HOUR_MS,
            max_tokens: 400_000,
        }
    }
}

/// The limits, the away-alerts switch and the new chats' model and effort, as stored and as
/// Settings shows them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PolicyFile {
    pub max_age_hours: i64,
    pub max_tokens: u64,
    /// Telegram alerts while the user is away. On unless turned off.
    #[serde(default = "on")]
    pub away_alerts: bool,
    /// Approval prompts can be answered with Telegram buttons ([`crate::approve`]). Off unless
    /// it is turned on in Settings (a chat stages it and the user approves).
    #[serde(default)]
    pub approvals: bool,
    /// Waiting prompts can be answered from the hub's Remote page ([`crate::remote`]). Off unless
    /// it is turned on in Settings (a chat stages it and the user approves).
    #[serde(default)]
    pub remote_answers: bool,
    /// What chats and Helm send this person goes through their Telegram chat first, which decides
    /// for each item whether it reaches the phone now, waits for the digest or is dropped. Off:
    /// straight to the phone, as before. On unless turned off.
    #[serde(default = "on")]
    pub gate: bool,
    /// This person's phone gets only what a person asked for in their own words
    /// ([`crate::asked`]), and no away alerts. What the hub sends itself (reminders, home alerts)
    /// is not touched. Off unless turned on; a chat may turn it on, and off only with approval.
    #[serde(default)]
    pub asked_only: bool,
    /// Items the Telegram chat holds are gathered into a daily digest at [`Self::digest_at`].
    /// On unless turned off.
    #[serde(default = "on")]
    pub digest: bool,
    /// The local time of the daily digest, `HH:MM`.
    #[serde(default = "digest_default")]
    pub digest_at: String,
    /// From [`Self::quiet_from`] to [`Self::quiet_until`] nothing that nobody asked for reaches the
    /// phone ([`crate::tg_quiet`]). On unless turned off; it needs [`Self::gate`].
    #[serde(default = "on")]
    pub quiet: bool,
    /// The local times the quiet hours start and end, `HH:MM`.
    #[serde(default = "quiet_from_default")]
    pub quiet_from: String,
    #[serde(default = "quiet_until_default")]
    pub quiet_until: String,
    /// The model a new Telegram chat opens with. `None` (or blank): the same model as any other
    /// new chat, from the new-chat settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort a new Telegram chat opens with. `None` (or blank): the same effort as any
    /// other new chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Whether this PC takes its person's Telegram ("Take my Telegram on this PC"). `None`:
    /// the default — the home profile takes it, every other profile starts off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_telegram: Option<bool>,
    /// The board new Telegram chats are shown on, group chats included. `None` (or blank): the
    /// board chosen for the speaker and voice chats, if any, else the app's own choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_id: Option<String>,
}

impl PolicyFile {
    /// The model and effort to hand a new Telegram chat, or `None` for each when unset or blank.
    pub fn new_chat(&self) -> (Option<&str>, Option<&str>) {
        fn kept(s: &Option<String>) -> Option<&str> {
            s.as_deref().map(str::trim).filter(|t| !t.is_empty())
        }
        (kept(&self.model), kept(&self.effort))
    }

    /// The board chosen for new Telegram chats, if one is.
    pub fn board(&self) -> Option<&str> {
        self.board_id
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
    }
}

/// Whether `b` can be a board id: one line, not blank, at most 120 characters.
pub(crate) fn board_ok(b: &str) -> bool {
    !b.trim().is_empty() && b.chars().count() <= 120 && !b.chars().any(char::is_control)
}

/// The board new Telegram chats of `profile_id` are shown on: the one chosen for Telegram, else
/// the one chosen for the speaker and voice chats. `None`: the app's own choice.
pub fn board_for(profile_dir: &Path, profile_id: &str, file: &PolicyFile) -> Option<String> {
    file.board().map(str::to_owned).or_else(|| {
        crate::speaker::load_file(&crate::speaker::paths(profile_dir, profile_id).policy)
            .board()
            .map(str::to_owned)
    })
}

fn on() -> bool {
    true
}

/// The default digest time, early evening local.
fn digest_default() -> String {
    "18:00".to_owned()
}

/// The default quiet hours: late evening until mid-morning.
fn quiet_from_default() -> String {
    "23:00".to_owned()
}

fn quiet_until_default() -> String {
    "10:30".to_owned()
}

/// `HH:MM`, 00:00 to 23:59, as hours and minutes.
pub(crate) fn hhmm(s: &str) -> Option<(u32, u32)> {
    let (h, m) = s.split_once(':')?;
    let two = |p: &str| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit());
    if !two(h) || !two(m) {
        return None;
    }
    let (h, m) = (h.parse().ok()?, m.parse().ok()?);
    (h <= 23 && m <= 59).then_some((h, m))
}

impl Default for PolicyFile {
    fn default() -> Self {
        let p = TagPolicy::default();
        PolicyFile {
            max_age_hours: p.max_age_ms / HOUR_MS,
            max_tokens: p.max_tokens,
            away_alerts: true,
            approvals: false,
            remote_answers: false,
            gate: true,
            asked_only: false,
            digest: true,
            digest_at: digest_default(),
            quiet: true,
            quiet_from: quiet_from_default(),
            quiet_until: quiet_until_default(),
            model: None,
            effort: None,
            take_telegram: None,
            board_id: None,
        }
    }
}

impl PolicyFile {
    /// Refuses a value outside the ranges Settings offers.
    pub fn check(&self) -> Result<TagPolicy, String> {
        if !AGE_HOURS.contains(&self.max_age_hours) {
            return Err("The age limit must be 1 to 720 hours.".into());
        }
        if !TOKENS.contains(&self.max_tokens) {
            return Err("The token limit must be 10,000 to 5,000,000.".into());
        }
        if hhmm(&self.digest_at).is_none() {
            return Err("The digest time must be HH:MM, from 00:00 to 23:59.".into());
        }
        if hhmm(&self.quiet_from).is_none() || hhmm(&self.quiet_until).is_none() {
            return Err("The quiet hours must be HH:MM, from 00:00 to 23:59.".into());
        }
        if self.board_id.as_deref().is_some_and(|b| !board_ok(b)) {
            return Err("The board must be a board id, or left unset.".into());
        }
        Ok(TagPolicy {
            max_age_ms: self.max_age_hours * HOUR_MS,
            max_tokens: self.max_tokens,
        })
    }
}

pub fn policy_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("relay").join("telegram-policy.json")
}

/// One profile's Telegram files: its tag, policy, answered ids and sent notes, and the folder
/// its pictures and files are saved in.
#[derive(Clone)]
pub struct Paths {
    pub tag: PathBuf,
    pub policy: PathBuf,
    pub answered: PathBuf,
    pub sent: PathBuf,
    pub folder: PathBuf,
}

/// The folder one profile's new Telegram chats start in.
pub fn chat_folder(profile_dir: &Path, profile_id: &str) -> PathBuf {
    profile_dir.join("telegram").join(profile_id)
}

/// Whether this PC takes its person's Telegram: what the switch says, or the default —
/// on for the home profile, off for every other.
pub fn takes_telegram(f: &PolicyFile, is_home: bool) -> bool {
    f.take_telegram
        .unwrap_or_else(|| helm_profiles::store::channel_default(is_home))
}

/// Whether this PC takes its person's Telegram only while none of their own PCs is on: every
/// profile that is not the home one, until its switch says on (always) or off (never).
pub fn stands_in(f: &PolicyFile, is_home: bool) -> bool {
    f.take_telegram.is_none() && !is_home
}

/// The saved settings, or the defaults when none are saved. A file that is there and cannot be
/// read may have said that only what was asked for is sent, so that stays on until it reads again.
pub fn load_file(path: &Path) -> PolicyFile {
    let read = helm_core::privfs::read_capped(path, 4 * 1024);
    if matches!(&read, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return PolicyFile::default();
    }
    read.ok()
        .and_then(|b| serde_json::from_slice::<PolicyFile>(&b).ok())
        .filter(|f| f.check().is_ok())
        .unwrap_or_else(|| PolicyFile {
            asked_only: true,
            ..PolicyFile::default()
        })
}

/// The saved limits.
pub fn load_policy(path: &Path) -> TagPolicy {
    load_file(path).check().unwrap_or_default()
}

/// Whether away alerts are on.
pub fn load_away_alerts(path: &Path) -> bool {
    load_file(path).away_alerts
}

/// Whether approvals may be answered from Telegram.
pub fn load_approvals(path: &Path) -> bool {
    load_file(path).approvals
}

/// Whether waiting prompts may be answered from the Remote page.
pub fn load_remote_answers(path: &Path) -> bool {
    load_file(path).remote_answers
}

/// What was sent to the user on Telegram outside the Telegram chat (alerts from other chats), so
/// the Telegram chat's agent hears about it with the user's next message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SentNote {
    pub from: String,
    pub text: String,
}

/// How many such notes wait for the next message; older ones go first.
pub const SENT_KEPT: usize = 10;

pub fn sent_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("relay").join("telegram-sent.json")
}

pub fn load_sent(path: &Path) -> Vec<SentNote> {
    helm_core::privfs::read_capped(path, 64 * 1024)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn remember_sent(path: &Path, from: &str, text: &str) -> std::io::Result<()> {
    let mut list = load_sent(path);
    list.push(SentNote {
        from: from.to_owned(),
        text: cut_chars(text, 600).0,
    });
    let skip = list.len().saturating_sub(SENT_KEPT);
    write_private(path, &list[skip..].to_vec())
}

pub fn clear_sent(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Save settings that passed [`PolicyFile::check`].
pub fn save_policy(path: &Path, f: PolicyFile) -> std::io::Result<()> {
    write_private(path, &f)
}

pub(crate) fn write_private<T: Serialize>(path: &Path, v: &T) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        helm_core::privfs::create_private_dir_all(dir)?;
    }
    let bytes = serde_json::to_vec(v).map_err(std::io::Error::other)?;
    helm_core::privfs::write_atomic(path, &bytes)
}

/// How many answered hub ids are remembered; a resend comes long before this many replies.
pub const ANSWERED_KEPT: usize = 256;

pub fn answered_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("relay").join("telegram-answered.json")
}

pub fn load_answered(path: &Path) -> std::collections::VecDeque<String> {
    helm_core::privfs::read_capped(path, 64 * 1024)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Remember one more answered hub id (the oldest go past [`ANSWERED_KEPT`]) and save the list.
pub fn remember_answered(
    path: &Path,
    list: &mut std::collections::VecDeque<String>,
    id: &str,
) -> std::io::Result<()> {
    list.push_back(id.to_owned());
    while list.len() > ANSWERED_KEPT {
        list.pop_front();
    }
    write_private(path, list)
}

/// The tagged chat, as stored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveTag {
    pub chat_id: String,
    pub started_at: i64,
    /// The chat's token count when it was tagged, so the threshold counts Telegram use only.
    pub tokens_at_start: u64,
    /// Tokens the chat spent deciding gate batches for its person; they do not count toward its
    /// token limit. 0 for tags saved before the gate existed.
    #[serde(default)]
    pub gate_tokens: u64,
}

/// What Helm knows about a chat, for the tag check.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChatFacts {
    pub archived: bool,
    pub tokens: u64,
}

/// The chats side, as this module needs it.
pub trait ChatPort {
    /// `None` when the chat no longer exists.
    fn facts(&self, chat_id: &str) -> Option<ChatFacts>;
    /// Start a new chat with this title; its id.
    fn create(&self, title: &str) -> Result<String, String>;
    /// The chat an archived chat was rolled over into, if it was and that successor is still
    /// there. A tag whose chat is archived follows one instead of treating "archived" as gone;
    /// `None` (the default for ports that know no links) means start fresh, as before.
    fn successor(&self, _chat_id: &str) -> Option<String> {
        None
    }
}

/// The tag file inside the profile.
pub fn tag_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("relay").join("telegram-chat.json")
}

pub fn load_tag(path: &Path) -> Option<ActiveTag> {
    let bytes = helm_core::privfs::read_capped(path, 64 * 1024).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn save_tag(path: &Path, tag: Option<&ActiveTag>) -> std::io::Result<()> {
    match tag {
        None => match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
        Some(t) => write_private(path, t),
    }
}

/// Why the current tag no longer holds, or `None` when it does.
pub fn expired(
    tag: &ActiveTag,
    facts: Option<ChatFacts>,
    policy: &TagPolicy,
    now: i64,
) -> Option<&'static str> {
    let Some(f) = facts else {
        return Some("the chat is gone");
    };
    if f.archived {
        return Some("the chat was archived");
    }
    if now - tag.started_at >= policy.max_age_ms {
        return Some("the time limit passed");
    }
    if f.tokens
        .saturating_sub(tag.tokens_at_start.saturating_add(tag.gate_tokens))
        >= policy.max_tokens
    {
        return Some("the token limit passed");
    }
    None
}

/// The chat an inbound message goes to: the tagged one while it holds, else a new one that takes
/// the tag. `profile` is the display name of the profile that owns the channel; a new chat carries
/// it in its title. Returns the chat id and whether it was just created.
pub fn active_chat(
    path: &Path,
    port: &dyn ChatPort,
    policy: &TagPolicy,
    profile: Option<&str>,
    now: i64,
) -> Result<(String, bool), String> {
    if let Some(mut tag) = load_tag(path) {
        if crate::voice::follow_successor(port, &mut tag.chat_id, &mut tag.tokens_at_start) {
            // The chat was archived by a roll over whose successor is live: the tag moves there
            // once and the conversation carries on. A hand-archived chat with no successor does
            // not move, and stays "start fresh".
            save_tag(path, Some(&tag))
                .map_err(|_| "The Telegram chat tag could not be saved.".to_owned())?;
        }
        if expired(&tag, port.facts(&tag.chat_id), policy, now).is_none() {
            return Ok((tag.chat_id, false));
        }
    }
    let id = port.create(&chat_title(profile, now))?;
    let tokens_at_start = port.facts(&id).map(|f| f.tokens).unwrap_or(0);
    let tag = ActiveTag {
        chat_id: id.clone(),
        started_at: now,
        tokens_at_start,
        gate_tokens: 0,
    };
    save_tag(path, Some(&tag))
        .map_err(|_| "The Telegram chat tag could not be saved.".to_owned())?;
    Ok((id, true))
}

/// `Telegram <profile name> <YYYY-MM-DD>` (UTC date); no name part when the name is unknown.
pub fn chat_title(profile: Option<&str>, now: i64) -> String {
    let name = clean_title_name(profile);
    let (y, m, d) = civil_date(now.div_euclid(86_400_000));
    match name.as_deref() {
        Some(n) => format!("Telegram {n} {y:04}-{m:02}-{d:02}"),
        None => format!("Telegram {y:04}-{m:02}-{d:02}"),
    }
}

/// A person's or profile's name made safe for a chat title: no control characters, at most 64
/// characters; `None` when nothing is left. Shared by the Telegram and voice title builders.
pub(crate) fn clean_title_name(raw: Option<&str>) -> Option<String> {
    let cleaned: String = raw?.chars().filter(|c| !c.is_control()).take(64).collect();
    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

/// Days since 1970-01-01 to a calendar date (proleptic Gregorian).
pub(crate) fn civil_date(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

/// The text a Telegram message enters its chat with. A queued message is marked with its age.
pub fn inbound_text(text: &str, age_minutes: Option<i64>) -> String {
    match age_minutes {
        Some(n) if n >= 1 => format!("(sent {n} min ago, queued while Helm was offline)\n{text}"),
        _ => text.to_owned(),
    }
}

/// Whether the hub marked a message as somebody else's, forwarded by the person.
pub fn is_forwarded(text: &str) -> bool {
    text.trim_start().starts_with("[Forwarded from ")
}

/// The start of a quoted message the hub had to cut, from the first line of a message.
pub fn cut_quote(text: &str) -> Option<&str> {
    let line = text.lines().next()?;
    line.strip_prefix("Replying to: \"")?.strip_suffix("…\"")
}

/// Letters and digits only, lowercased: what a message keeps once Telegram has drawn its markup.
pub fn bare_letters(s: &str) -> String {
    let kept = s.chars().filter(|c| c.is_alphanumeric());
    kept.flat_map(char::to_lowercase).collect()
}

/// `text` with a link to the message its quote came from on the line under the quote.
pub fn with_source(text: &str, chat: &str, message: i64) -> String {
    let (quote, rest) = text.split_once('\n').unwrap_or((text, ""));
    format!("{quote}\n(The quoted message in full: helm://chats/{chat}/messages/{message})\n{rest}")
}

/// The submission id for a hub message id: the same message delivered twice (a reconnect before
/// the acknowledgement) maps to the same submission. A UUID, as workers require (version 8, from
/// a SHA-256 of the hub id).
pub fn submission_id(hub_id: &str) -> String {
    use sha2::Digest;
    let h = sha2::Sha256::digest(format!("helm-telegram/{hub_id}"));
    let mut b = [0u8; 16];
    b.copy_from_slice(&h[..16]);
    uuid::Uuid::new_v8(b).to_string()
}

/// The note every Telegram message carries in front of its text, so the agent answers in a form
/// a phone can show. It is guidance only: the message's origin, not this text, is what keeps it
/// from ever counting as consent.
pub const BRIEF_NOTE: &str =
    "[Sent from Telegram: only your final message of the turn reaches the phone.]";

/// The note that tells the agent what other chats sent the user since the last message: one
/// bracketed line, so the bubble can hide it like the brief note.
pub fn sent_line(sent: &[SentNote]) -> Option<String> {
    if sent.is_empty() {
        return None;
    }
    let clean = |s: &str| s.replace(['\n', '\r'], " ").replace(']', ")");
    let items: Vec<String> = sent
        .iter()
        .map(|n| format!("{}: \"{}\"", clean(&n.from), clean(&n.text)))
        .collect();
    Some(format!(
        "[Sent to the user on Telegram by other chats since their last message: {}]",
        items.join("; ")
    ))
}

/// The text a Telegram message is stored with: the brief note, what other chats sent the user
/// meanwhile, then the (age-marked) message.
pub fn delivered_text(text: &str, age_minutes: Option<i64>, sent: &[SentNote]) -> String {
    match sent_line(sent) {
        Some(line) => format!("{BRIEF_NOTE}\n{line}\n{}", inbound_text(text, age_minutes)),
        None => format!("{BRIEF_NOTE}\n{}", inbound_text(text, age_minutes)),
    }
}

/// The last word for a message nothing has started on after two minutes.
pub const NOT_STARTED: &str = "I've not started on that yet. It's saved, so don't send it \
                               again; Helm on the PC shows what's in the way.";
/// The working line while Helm tries again a turn that failed.
pub const RETRYING: &str = "That stopped before it was finished. Helm is trying again by itself.";
/// How long a mirror keeps an exchange open while Helm retries its stopped turn by itself,
/// before it gives the last word anyway (well over Helm's longest run of retries).
pub const RETRY_HOLD_MS: i64 = 35 * 60_000;

/// The last word of an exchange whose turn stopped on an error: its headline, never the raw
/// detail behind it.
pub fn render_stopped(headline: &str) -> String {
    let (out, _) = cut_chars(headline.trim(), MAX_STATUS_CHARS);
    format!("The turn stopped before it finished: {out}")
}

/// The longest text handed to the hub, which splits it into as many Telegram messages as it
/// needs. Only a runaway answer is longer than this.
pub const MAX_FINAL_CHARS: usize = 100_000;
/// The longest status message.
pub const MAX_STATUS_CHARS: usize = 400;

pub(crate) fn cut_chars(s: &str, max: usize) -> (String, bool) {
    let mut it = s.chars();
    let out: String = it.by_ref().take(max).collect();
    (out, it.next().is_some())
}

/// The live status line while a turn runs: what is running now and the last few tools, by name
/// only (no arguments, no thinking, no tool output).
pub fn render_status(running: &[String], recent: &[String]) -> String {
    let mut s = String::from("Working…");
    if !running.is_empty() {
        s.push_str(&format!("\nRunning: {}", running.join(", ")));
    }
    if !recent.is_empty() {
        s.push_str(&format!("\nRecent: {}", recent.join(", ")));
    }
    cut_chars(&s, MAX_STATUS_CHARS).0
}

/// The turn's final answer: the last assistant text, trimmed. It goes whole; past the runaway
/// ceiling it says where the rest is.
pub fn render_final(text: Option<&str>) -> String {
    let t = text.map(str::trim).filter(|t| !t.is_empty());
    let Some(t) = t else {
        return "Done (no text answer).".to_owned();
    };
    let (out, cut) = cut_chars(t, MAX_FINAL_CHARS);
    if cut {
        format!("{out}…\n\n(The rest is in Helm.)")
    } else {
        out
    }
}

/// A question the agent asked, as a Telegram message: the question, then its options numbered
/// from 1. Replying with a number picks that option; any other reply is the answer as typed.
pub fn render_question(title: Option<&str>, message: Option<&str>, options: &[String]) -> String {
    let mut s = String::new();
    for part in [title, message].into_iter().flatten() {
        let p = part.trim();
        if !p.is_empty() && !s.contains(p) {
            if !s.is_empty() {
                s.push('\n');
            }
            s.push_str(p);
        }
    }
    if s.is_empty() {
        s.push_str("A question:");
    }
    for (i, o) in options.iter().enumerate() {
        s.push_str(&format!("\n{}. {}", i + 1, o));
    }
    s.push_str("\n\nReply with a number, or type an answer.");
    cut_chars(&s, MAX_FINAL_CHARS).0
}

/// What the phone is told when the turn waits on something only Helm's window may answer (an
/// approval, a plan or a trust prompt), so it is not left reading "Working…".
pub fn render_blocked(title: Option<&str>, message: Option<&str>) -> String {
    let what = [title, message]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|t| !t.is_empty());
    let mut s = String::from("Waiting for you in Helm");
    if let Some(w) = what {
        s.push_str(": ");
        s.push_str(w);
    }
    s.push_str(
        "\n\nThis can only be answered in the app, not from Telegram. /stop stops the turn.",
    );
    cut_chars(&s, MAX_FINAL_CHARS).0
}

/// The reply that tells the phone its message answered the waiting question.
pub fn render_answered(value: &str) -> String {
    let (v, cut) = cut_chars(value.trim(), 200);
    format!("Answered: {v}{}", if cut { "…" } else { "" })
}

/// The answer a Telegram reply gives to a pending question: a number in range picks that option,
/// anything else is the typed answer.
pub fn question_answer(options: &[String], reply: &str) -> String {
    let r = reply.trim();
    match r.parse::<usize>() {
        Ok(n) if (1..=options.len()).contains(&n) => options[n - 1].clone(),
        _ => r.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    const T0: i64 = 1_800_000_000_000; // 2027-01-15

    #[derive(Default)]
    struct Port {
        chats: RefCell<HashMap<String, ChatFacts>>,
        created: RefCell<Vec<String>>,
    }

    impl ChatPort for Port {
        fn facts(&self, id: &str) -> Option<ChatFacts> {
            self.chats.borrow().get(id).copied()
        }
        fn create(&self, title: &str) -> Result<String, String> {
            let id = format!("chat-{}", self.created.borrow().len() + 1);
            self.created.borrow_mut().push(title.to_owned());
            self.chats.borrow_mut().insert(
                id.clone(),
                ChatFacts {
                    archived: false,
                    tokens: 0,
                },
            );
            Ok(id)
        }
    }

    #[test]
    fn the_first_message_starts_a_named_chat_and_later_ones_attach() {
        let dir = tempfile::tempdir().unwrap();
        let path = tag_path(dir.path());
        let port = Port::default();
        let p = TagPolicy::default();
        assert_eq!(
            active_chat(&path, &port, &p, Some("Alex"), T0).unwrap(),
            ("chat-1".into(), true)
        );
        assert_eq!(port.created.borrow()[0], "Telegram Alex 2027-01-15");
        assert_eq!(
            active_chat(&path, &port, &p, Some("Alex"), T0 + 1000).unwrap(),
            ("chat-1".into(), false)
        );
    }

    #[test]
    fn the_title_names_the_person_and_cleans_the_name() {
        let long = "x".repeat(80);
        let long_want = format!("Telegram {} 2027-01-15", "x".repeat(64));
        // (name, expected title)
        let rows = [
            (Some("Alex"), "Telegram Alex 2027-01-15"),
            (None, "Telegram 2027-01-15"),
            (Some("  "), "Telegram 2027-01-15"),
            (Some("A\u{7}B"), "Telegram AB 2027-01-15"),
            (Some(long.as_str()), long_want.as_str()),
        ];
        for (name, want) in rows {
            assert_eq!(chat_title(name, T0), want, "name {name:?}");
        }
    }

    #[test]
    fn the_tag_drops_on_age_tokens_archive_or_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let path = tag_path(dir.path());
        let port = Port::default();
        let p = TagPolicy {
            max_age_ms: 60_000,
            max_tokens: 100,
        };
        active_chat(&path, &port, &p, None, T0).unwrap();
        // Age.
        assert_eq!(
            active_chat(&path, &port, &p, None, T0 + 60_000).unwrap(),
            ("chat-2".into(), true)
        );
        // Tokens: counted from when the chat was tagged.
        port.chats.borrow_mut().get_mut("chat-2").unwrap().tokens = 99;
        assert!(!active_chat(&path, &port, &p, None, T0 + 60_001).unwrap().1);
        port.chats.borrow_mut().get_mut("chat-2").unwrap().tokens = 100;
        assert_eq!(
            active_chat(&path, &port, &p, None, T0 + 60_002).unwrap().0,
            "chat-3"
        );
        // Archived.
        port.chats.borrow_mut().get_mut("chat-3").unwrap().archived = true;
        assert_eq!(
            active_chat(&path, &port, &p, None, T0 + 60_003).unwrap().0,
            "chat-4"
        );
        // Deleted.
        port.chats.borrow_mut().remove("chat-4");
        assert_eq!(
            active_chat(&path, &port, &p, None, T0 + 60_004).unwrap().0,
            "chat-5"
        );
        assert_eq!(port.created.borrow()[4], "Telegram 2027-01-15");
        // Gate batch tokens do not count toward the token limit: they join the baseline. The same
        // chat would trip the limit at 100 used; with 40 of those spent deciding gate batches it
        // stands until 140.
        let p = TagPolicy {
            max_age_ms: i64::MAX,
            max_tokens: 100,
        };
        let tag = ActiveTag {
            chat_id: "gate".into(),
            started_at: T0,
            tokens_at_start: 0,
            gate_tokens: 40,
        };
        assert_eq!(
            expired(
                &tag,
                Some(ChatFacts {
                    archived: false,
                    tokens: 139
                }),
                &p,
                T0
            ),
            None
        );
        assert_eq!(
            expired(
                &tag,
                Some(ChatFacts {
                    archived: false,
                    tokens: 140
                }),
                &p,
                T0
            ),
            Some("the token limit passed")
        );
    }

    #[test]
    fn a_token_baseline_is_taken_at_tagging() {
        let tag = ActiveTag {
            chat_id: "c".into(),
            started_at: T0,
            tokens_at_start: 1000,
            gate_tokens: 0,
        };
        let p = TagPolicy {
            max_age_ms: i64::MAX,
            max_tokens: 500,
        };
        assert_eq!(
            expired(
                &tag,
                Some(ChatFacts {
                    archived: false,
                    tokens: 1499
                }),
                &p,
                T0
            ),
            None
        );
        assert!(expired(
            &tag,
            Some(ChatFacts {
                archived: false,
                tokens: 1500
            }),
            &p,
            T0
        )
        .is_some());
    }

    #[test]
    fn civil_dates_are_right() {
        assert_eq!(civil_date(0), (1970, 1, 1));
        assert_eq!(civil_date(19_782), (2024, 2, 29));
        assert_eq!(civil_date(20_744), (2026, 10, 18));
    }

    #[test]
    fn queued_messages_carry_their_age_and_ids_are_stable() {
        assert_eq!(inbound_text("hi", None), "hi");
        assert_eq!(inbound_text("hi", Some(0)), "hi");
        assert_eq!(
            inbound_text("hi", Some(12)),
            "(sent 12 min ago, queued while Helm was offline)\nhi"
        );
        assert_eq!(submission_id("ab-12"), submission_id("ab-12"));
        assert_ne!(submission_id("ab-12"), submission_id("ab-13"));
        assert!(uuid::Uuid::parse_str(&submission_id("a/b\\c")).is_ok());
        let d = delivered_text("hi", Some(3), &[]);
        assert!(d.starts_with(BRIEF_NOTE), "{d}");
        assert!(d.ends_with("queued while Helm was offline)\nhi"), "{d}");
        let note = |from: &str, text: &str| SentNote {
            from: from.into(),
            text: text.into(),
        };
        let d = delivered_text(
            "ok",
            None,
            &[note("Docs", "done]\nall good"), note("Build", "failed")],
        );
        assert_eq!(
            d,
            format!(
                "{BRIEF_NOTE}\n[Sent to the user on Telegram by other chats since their last \
                 message: Docs: \"done) all good\"; Build: \"failed\"]\nok"
            )
        );
    }

    #[test]
    fn the_renderer_is_brief() {
        assert_eq!(render_status(&[], &[]), "Working…");
        assert_eq!(
            render_status(&["Bash".into()], &["Read".into(), "Edit".into()]),
            "Working…\nRunning: Bash\nRecent: Read, Edit"
        );
        // The lists carry short phrases describing the calls, not bare tool names.
        assert_eq!(
            render_status(
                &["Checking the nightly backup".into()],
                &[
                    "Searching HVAC filter".into(),
                    "Reading winter bills.md".into()
                ],
            ),
            "Working…\nRunning: Checking the nightly backup\nRecent: Searching HVAC filter, \
             Reading winter bills.md"
        );
        assert_eq!(render_final(Some("  All done.  ")), "All done.");
        assert_eq!(render_final(None), "Done (no text answer).");
        let long = "x".repeat(MAX_FINAL_CHARS + 1);
        let f = render_final(Some(&long));
        assert!(f.ends_with("(The rest is in Helm.)"), "{f}");
        assert_eq!(f.chars().filter(|c| *c == 'x').count(), MAX_FINAL_CHARS);
        assert!(!render_final(Some(&"x".repeat(MAX_FINAL_CHARS))).contains("rest"));
        // Longer than one Telegram message is not cut here.
        let answer = "y".repeat(9_000);
        assert_eq!(render_final(Some(&answer)), answer);
        assert!(render_blocked(Some(" Allow Bash? "), None).starts_with(
            "Waiting for you in Helm: Allow Bash?\n\nThis can only be answered in the app"
        ));
        assert!(render_blocked(None, Some("")).starts_with("Waiting for you in Helm\n"));
        assert_eq!(render_answered(" Blue "), "Answered: Blue");
        assert_eq!(
            render_answered(&"y".repeat(201)),
            format!("Answered: {}…", "y".repeat(200))
        );
    }

    #[test]
    fn limits_and_answered_ids_are_kept_in_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let p = policy_path(dir.path());
        assert_eq!(load_policy(&p), TagPolicy::default());
        assert!(load_away_alerts(&p), "on by default");
        assert!(!load_approvals(&p), "approvals are off unless turned on");
        assert!(
            !load_remote_answers(&p),
            "answering from the Remote page is off unless turned on"
        );
        let set = PolicyFile {
            max_age_hours: 6,
            max_tokens: 50_000,
            away_alerts: false,
            approvals: true,
            remote_answers: true,
            gate: false,
            asked_only: true,
            digest: true,
            digest_at: "07:30".into(),
            quiet: false,
            quiet_from: "22:00".into(),
            quiet_until: "08:15".into(),
            take_telegram: Some(false),
            model: Some("model-one".into()),
            effort: Some("medium".into()),
            board_id: None,
        };
        save_policy(&p, set.clone()).unwrap();
        assert_eq!(load_file(&p), set);
        // (the switch, a home profile) to (takes it, steps in for them)
        for (switch, home, want) in [
            (None, true, (true, false)),
            (None, false, (false, true)),
            (Some(true), false, (true, false)),
            (Some(false), false, (false, false)),
            (Some(false), true, (false, false)),
        ] {
            let f = PolicyFile {
                take_telegram: switch,
                ..PolicyFile::default()
            };
            assert_eq!((takes_telegram(&f, home), stands_in(&f, home)), want);
        }
        assert_eq!(load_policy(&p), set.check().unwrap());
        assert!(!load_away_alerts(&p));
        for (hours, tokens) in [(0, 50_000), (721, 50_000), (6, 9_999), (6, 5_000_001)] {
            let bad = PolicyFile {
                max_age_hours: hours,
                max_tokens: tokens,
                away_alerts: true,
                approvals: false,
                remote_answers: false,
                take_telegram: None,
                model: None,
                effort: None,
                ..PolicyFile::default()
            };
            assert!(bad.check().is_err(), "{bad:?}");
        }
        assert!(load_approvals(&p), "saved on");
        assert!(load_remote_answers(&p), "saved on");
        // The model and effort round-trip: set comes back, unset (or blank) reads as unset, and
        // a file saved without the fields at all — from an older Helm — loads as unset.
        assert_eq!(
            load_file(&p).new_chat(),
            (Some("model-one"), Some("medium"))
        );
        save_policy(
            &p,
            PolicyFile {
                model: None,
                effort: Some("  ".into()),
                ..set.clone()
            },
        )
        .unwrap();
        assert_eq!(
            load_file(&p).new_chat(),
            (None, None),
            "blank counts as unset"
        );
        std::fs::write(
            &p,
            r#"{"maxAgeHours": 6, "maxTokens": 50000, "awayAlerts": true, "approvals": false}"#,
        )
        .unwrap();
        let old = load_file(&p);
        assert_eq!(old.model, None);
        assert_eq!(old.effort, None);
        assert!(
            !old.remote_answers,
            "a file from before the switch reads as off"
        );
        assert!(
            old.gate && old.digest && old.quiet,
            "a file from before the gatekeeper or the quiet hours reads with them on"
        );
        assert_eq!(old.digest_at, "18:00");
        for at in ["24:00", "9:00", "09:60", "noon", "18-00"] {
            let f = PolicyFile {
                digest_at: at.into(),
                ..PolicyFile::default()
            };
            assert!(f.check().is_err(), "{at}: {:?}", f.check());
            let f = PolicyFile {
                quiet_until: at.into(),
                ..PolicyFile::default()
            };
            assert!(f.check().is_err(), "quiet until {at}");
        }
        assert_eq!(old.new_chat(), (None, None));
        // A file that is there and does not read stays strict; none at all is the default.
        for broken in ["{ not json", r#"{"maxAgeHours": 0}"#] {
            std::fs::write(&p, broken).unwrap();
            assert!(load_file(&p).asked_only, "{broken}");
        }
        std::fs::remove_file(&p).unwrap();
        assert_eq!(load_file(&p), PolicyFile::default());
        // An unknown model or effort is not refused here: the chats side answers for it, the
        // same as for any chat started in the app.
        assert_eq!(
            set.check().unwrap(),
            TagPolicy {
                max_age_ms: 6 * HOUR_MS,
                max_tokens: 50_000
            }
        );
        let s = sent_path(dir.path());
        for i in 0..=SENT_KEPT {
            remember_sent(&s, "Docs", &format!("n{i}")).unwrap();
        }
        let kept = load_sent(&s);
        assert_eq!(kept.len(), SENT_KEPT);
        assert_eq!(kept[0].text, "n1", "the oldest went first");
        clear_sent(&s).unwrap();
        assert!(load_sent(&s).is_empty());
        let a = answered_path(dir.path());
        let mut list = load_answered(&a);
        for i in 0..=ANSWERED_KEPT {
            remember_answered(&a, &mut list, &format!("m{i}")).unwrap();
        }
        let back = load_answered(&a);
        assert_eq!(back.len(), ANSWERED_KEPT);
        assert!(!back.contains(&"m0".to_owned()) && back.contains(&format!("m{ANSWERED_KEPT}")));
    }

    #[test]
    fn questions_arrive_numbered_and_a_number_picks_an_option() {
        let opts = vec!["Red".to_owned(), "Blue".to_owned()];
        let q = render_question(Some("Colour?"), Some("Pick one"), &opts);
        assert!(q.starts_with("Colour?\nPick one\n1. Red\n2. Blue"), "{q}");
        assert_eq!(question_answer(&opts, " 2 "), "Blue");
        assert_eq!(question_answer(&opts, "3"), "3");
        assert_eq!(question_answer(&opts, "0"), "0");
        assert_eq!(question_answer(&opts, "green"), "green");
    }

    /// Trust-boundary item e: a Telegram message never counts as the user's consent, even when it
    /// says exactly the words the consent check wants. Runs Helm's real words verifier.
    #[test]
    fn a_telegram_message_never_counts_as_consent() {
        use helm_core::db::{Database, MigrationRegistry};
        use rusqlite::params;
        use serde_json::json;

        fn meta(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS submission_meta (
                     submission_id TEXT PRIMARY KEY REFERENCES submissions(id) ON DELETE CASCADE,
                     origin TEXT NOT NULL DEFAULT 'user', priority TEXT, run_id TEXT);",
            )
        }
        let run = |origin: &str| -> Result<(), String> {
            let dir = tempfile::tempdir().unwrap();
            let mut reg = MigrationRegistry::new();
            reg.initializer("meta", meta);
            helm_consent::register_migrations(&mut reg);
            let db = Database::open(&dir.path().join("t.db"), &reg).unwrap();
            let mut kinds = helm_consent::AllowKinds::new();
            kinds.register(helm_consent::kinds::test_kind());
            let target = json!({ "name": "alpha" });
            db.write::<_, rusqlite::Error>(|tx| {
                tx.execute("INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 1)", [])?;
                tx.execute("INSERT INTO chats(id, project_id, created_at, updated_at) VALUES ('c', 'p', 1, 1)", [])?;
                Ok(())
            })
            .unwrap();
            db.write::<_, helm_consent::Refusal>(|tx| {
                helm_consent::store::record_ask(tx, &kinds, "c", "test_action", &target, T0)
            })
            .unwrap();
            db.write::<_, rusqlite::Error>(|tx| {
                tx.execute(
                    "INSERT INTO submissions(id, chat_id, text, state, created_at)
                     VALUES ('s1', 'c', ?1, 'complete', ?2)",
                    params![
                        inbound_text("Yes. Run the test action alpha.", None),
                        T0 + 1
                    ],
                )?;
                tx.execute(
                    "INSERT INTO submission_meta(submission_id, origin) VALUES ('s1', ?1)",
                    params![origin],
                )?;
                Ok(())
            })
            .unwrap();
            db.write::<_, helm_consent::Refusal>(|tx| {
                helm_consent::store::spend_words(
                    tx,
                    &kinds,
                    "c",
                    "test_action",
                    &target,
                    "t",
                    T0 + 2,
                )
            })
            .map(|_| ())
            .map_err(|r| r.0)
        };
        assert!(
            run("typed").is_ok(),
            "control: the same words typed do count"
        );
        let e = run(TELEGRAM_ORIGIN.as_str()).unwrap_err();
        assert!(e.contains("not answered"), "{e}");
        assert_eq!(TELEGRAM_ORIGIN.as_str(), "telegram");
    }
}
