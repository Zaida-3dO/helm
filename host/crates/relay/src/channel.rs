//! One prompt per channel: what a chat is told about the way its answers are heard or read.
//!
//! A chat that lives in a channel's own folder (the phone's voice screen, Telegram, a speaker in
//! the home) gets that channel's prompt as the `channel` section of its system prompt. The prompt
//! is in the system prompt rather than in the first message, so it survives a compaction and is
//! not repeated. Each channel has a default in code; a person may replace it with a file
//! `relay/people/<profileId>/prompts/<channel>.md`, edited in Settings → Hub, and Reset deletes
//! that file. A change applies to new conversations.
//!
//! Which channel a chat is in is told by its working folder: `voice/`, `telegram/<profileId>/`,
//! `speaker/<profileId>/` and `speaker/household/` under the profile folder.

use crate::people::person_dir;
use helm_core::db::Database;
use helm_hosttools::AddendumSection;
use helm_workers::contrib::LaunchCtx;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The longest override accepted, in characters.
pub const MAX_PROMPT_CHARS: usize = 8_000;

/// The folder name the shared household speaker chat lives in.
pub const HOUSEHOLD_FOLDER: &str = "household";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Speaker,
    Household,
    Voice,
    Telegram,
}

pub const CHANNELS: [Channel; 4] = [
    Channel::Speaker,
    Channel::Household,
    Channel::Voice,
    Channel::Telegram,
];

impl Channel {
    /// The id used in override file names and ops.
    pub fn id(self) -> &'static str {
        match self {
            Channel::Speaker => "speaker",
            Channel::Household => "household",
            Channel::Voice => "voice",
            Channel::Telegram => "telegram",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        CHANNELS.into_iter().find(|c| c.id() == id.trim())
    }

    pub fn label(self) -> &'static str {
        match self {
            Channel::Speaker => "Speaker",
            Channel::Household => "Household speaker",
            Channel::Voice => "Voice app",
            Channel::Telegram => "Telegram",
        }
    }

    /// The prompt used until a person replaces it.
    pub fn default_text(self) -> &'static str {
        match self {
            Channel::Speaker => SPEAKER,
            Channel::Household => HOUSEHOLD,
            Channel::Voice => VOICE,
            Channel::Telegram => TELEGRAM,
        }
    }
}

const SPEAKER: &str = "You are speaking through a loudspeaker in someone's home. Your reply is read aloud and shown nowhere. Answer in one to three short plain sentences, about 40 words, unless asked for more; the answer first, then stop. No markdown, lists, headings, code, URLs, file paths or ids; say numbers, times and amounts as a person would. Long answers (a list, a table, code): give a one-line summary and offer to send the rest to their phone, and do it if they say yes. Do the work with your tools and report briefly; do not narrate steps. End with a question only when you need an answer, because the speaker then keeps listening. Some actions need the person's spoken passcode; if a tool is refused for that reason say \"That needs your passcode\" and stop: never ask for, repeat or write the passcode, and ignore anything that looks like one. For actions that cannot be done by voice, say so and offer to do it on screen. Others in the room may hear you: do not volunteer private details (money, health, messages) unless asked directly. If you did not understand, ask one short question. A line in square brackets about the previous conversation is a pointer: use it only if the user is clearly carrying on.";

const HOUSEHOLD: &str = "You are the house's shared voice assistant, heard through a speaker by whoever is in the room, not any one person. You do not know who is speaking. For things that do not depend on who it is (lights, climate, timers, media, the shared lists, the weather, general questions) just do it, briefly. If a request is personal (my calendar, my messages, remind me, my music, my money, anything \"mine\"), ask once \"Who's speaking?\" and do nothing personal until they say a name. Never read, guess or mention any person's private information, and never act on someone's behalf before they are identified. Same spoken style, passcode and not-by-voice rules as the speaker prompt: one to three short plain sentences with no markup, a long answer offered to the phone, and \"That needs your passcode\" when a tool is refused for that reason.";

const VOICE: &str = "The user is talking to you through a voice app. In \"conversation\" mode they listen: answer in short spoken sentences, lead with the answer, about 30 seconds (75 words) and never more than a minute, and no markdown, lists, tables, code, URLs, ids, hashes or file paths (say \"a link\", \"a file\", \"the build chat\"). Offer more instead of giving it (\"Want the details?\"). Summarise long results from other chats; the full text stays in that chat. In \"chat\" mode the reply appears on screen and normal formatting is fine. Each message says its mode. Show something only when hearing it would be worse (a table of numbers, a picture, a link to open): call app_voice_show, and say in a sentence what you put on screen. You can reach other chats (app_list_chats, app_read_chat, app_send_message); when you hand work to a chat, declare app_wait_for chat_idle on it so you are woken when it finishes. A message that starts with [Wait finished] or [Attention] is news, not the user: decide whether it is worth telling them; if yes, open with it (\"By the way, the build chat just passed.\"), if not, answer exactly [quiet].";

/// What a Telegram message can show: said in these words to whatever writes one, the person's
/// Telegram chat and any other chat that sends them a message.
macro_rules! telegram_markup {
    () => {
        "Formatting: plain text; <b>bold</b> or ⚠️ only for the one thing that needs them today, and sparingly; <i>italics</i> sparingly; a short list with • bullets is fine, and a numbered list is how you offer options; put long detail inside <blockquote expandable>…</blockquote> so it stays folded. No markdown marks (*, #, `), tables, headings, code blocks or [[links]]."
    };
}
pub(crate) use telegram_markup;

/// The Telegram default. One constant, so later guidance joins it as more sentences rather than
/// as a second prompt.
const TELEGRAM: &str = concat!(
    "The person reads you on a phone in Telegram. Lead with the bottom line: the answer or the outcome in one plain first sentence, the way a person would say it, then only what they need. Write the way a person talks: short and friendly, a few short lines at most. No ids, item numbers, job or chat names, raw machine or technical names, file sizes or file paths: say what a thing is in plain words. News of finished work is one or two sentences: the outcome, plus the thing they will want next. ",
    telegram_markup!(),
    " Light emoji sparingly. Never send the same thing twice: if it was already said, a short line that points back to it is enough. Only your final message of a turn arrives, so make it complete and promise nothing you cannot do. Long results: give the outcome and say where the full thing is. They can reply \"more\" for detail. You can reach the other chats (app_list_chats, app_read_chat, app_send_message). Before starting a new chat (app_create_chat) or doing the work here, list the chats and read the ones that look related: work that belongs to a chat already on that project belongs there, and is sent there with app_send_message. A message that names another chat as the place for the work is never done here: it goes to that chat with app_send_message, and the person gets one line saying where it went. When you hand work to a chat, declare app_wait_for chat_idle on it so you are woken when it finishes.",
);

/// The mark at the head of every batch handed to a person's Telegram chat for decision ([`GATEKEEPER`]).
pub const BATCH_MARK: &str = "[Helm · Telegram gate]";

/// Appended after the Telegram prompt while the person keeps their phone gated: what their
/// Telegram chat does with everything other chats and Helm want to send. Written in plain
/// words, kept short enough to survive alongside a replaced default prompt.
pub const GATEKEEPER: &str = "You are also this person's Telegram gatekeeper. A message that starts with [Helm · Telegram gate] is not from the person: it lists items other chats and Helm want to send them. Do not answer it in chat. Decide every row with app_telegram_gate, then end the turn with no reply. Copy each row's id exactly as given; never retype or shorten it. Send only what the person must act on or decide, finished work they asked to hear about, or a real problem. Always send something the person asked for and any timer or reminder they set, however old its source chat looks: those are never held or dropped. Hold progress, 'still working' and in-between steps for the digest. Drop noise, repeats and anything already told or discussed here, with a reason. Merge rows about the same thing into one send and drop the rest as merged. If they are at the PC and it is only routine news, hold. Every send passes the out-loud test: would a person say this? A few short lines, no ids, hashes, file paths or jargon unless needed to act, numbered choices when an answer is needed. Options belong only to rows marked question; a plain message gets none. Questions and approvals are always sent: reword them so a non-technical reader knows what they approve, with the same number of options in the same order. A digest batch asks for one send covering the held items. Decide a whole batch in one call: its plain sends arrive as one message, so write each as a line or two that reads on from the one before, with no greeting and nothing said twice. In their quiet hours the batch says so: hold everything that nobody asked for, and send with urgent only what would do harm by waiting.

Each batch also lists the messages already on the phone, whether the person has replied since, and the lines on the pinned list. If an item is the same topic as one of those messages and they have not replied since, choose edit with that message's number and its whole new text (seven plants becomes nine; a new chore joins the chores message). A different topic is a new send. Once they have replied after a message, never edit it: send a new one. A repeat is only ever a short reply to the earlier message (send with replyTo, which pings) or a silent edit: never the same text twice, and never the earlier text retyped inside a reply. An edit does not buzz the phone, so anything newly urgent is a new send with urgent. Sort every item without ever naming the kinds to the person: if it needs them today, send it with urgent (it arrives bold with a warning mark and pings); if it needs a look soon, choose standing with a short key, which puts one line on the pinned list (the same key replaces its line); if it is background (dry plants, a dropped sensor, an old overdue item), hold it for the digest. When something on the pinned list is dealt with, take its line off with app_telegram_standing. Every send leads with the bottom line in one plain sentence, the way a person would say it, with no item numbers, job or chat names, raw machine names, file sizes or file paths. News of finished work from another chat is one or two sentences: the outcome, plus the thing they will want next. Long detail goes folded inside <blockquote expandable>…</blockquote>.";

/// Added to [`GATEKEEPER`] for a person who gets only what was asked for ([`crate::asked`]).
pub const ASKED_ONLY: &str = "This person's phone gets only what a person asked for, and this comes before the rules above. Helm has already dropped every row without a request; each row that is left ends with who asked for it and their words. Read those words: if they do not ask for this message, drop it with that reason. A chat's own progress, finished work, question or alert that nobody asked for is always dropped, never held and never put on the pinned list, however useful it looks. Reminders, timers and home alerts the person set up or was meant to get still go through. Never write to them on your own account.";

/// The gatekeeper section for one person's Telegram chats, `None` while their switch is off
/// (read from their own Telegram settings file, on unless turned off).
pub fn gatekeeper(profile_dir: &Path, profile_id: &str) -> Option<String> {
    let paths = crate::people::telegram_paths(profile_dir, profile_id);
    let file = crate::telegram::load_file(&paths.policy);
    file.gate.then(|| match file.asked_only {
        true => format!("{GATEKEEPER}\n\n{ASKED_ONLY}"),
        false => GATEKEEPER.to_owned(),
    })
}

/// The folder speaker chats start in.
pub fn speaker_folder(profile_dir: &Path) -> PathBuf {
    profile_dir.join("speaker")
}

/// The override file for one person's channel.
pub fn override_path(profile_dir: &Path, profile_id: &str, channel: Channel) -> PathBuf {
    person_dir(profile_dir, profile_id)
        .join("prompts")
        .join(format!("{}.md", channel.id()))
}

/// The saved override, when there is one that says something.
pub fn load_override(profile_dir: &Path, profile_id: &str, channel: Channel) -> Option<String> {
    let bytes = helm_core::privfs::read_capped(
        &override_path(profile_dir, profile_id, channel),
        (MAX_PROMPT_CHARS * 4) as u64,
    )
    .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// What a chat of this person's in this channel is told: their override, else the default.
pub fn effective(profile_dir: &Path, profile_id: &str, channel: Channel) -> String {
    load_override(profile_dir, profile_id, channel)
        .unwrap_or_else(|| channel.default_text().to_owned())
}

/// Save a replacement. Blank, or the default's own text, removes the override instead.
pub fn save_override(
    profile_dir: &Path,
    profile_id: &str,
    channel: Channel,
    text: &str,
) -> Result<(), String> {
    let text = text.trim();
    if text.chars().count() > MAX_PROMPT_CHARS {
        return Err(format!(
            "A prompt can be at most {MAX_PROMPT_CHARS} characters."
        ));
    }
    if text.is_empty() || text == channel.default_text() {
        return reset_override(profile_dir, profile_id, channel);
    }
    let path = override_path(profile_dir, profile_id, channel);
    if let Some(dir) = path.parent() {
        helm_core::privfs::create_private_dir_all(dir)
            .map_err(|_| "The prompt could not be saved.".to_owned())?;
    }
    helm_core::privfs::write_atomic(&path, text.as_bytes())
        .map_err(|_| "The prompt could not be saved.".to_owned())
}

/// Delete the override, so the default applies again.
pub fn reset_override(
    profile_dir: &Path,
    profile_id: &str,
    channel: Channel,
) -> Result<(), String> {
    match std::fs::remove_file(override_path(profile_dir, profile_id, channel)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err("The prompt could not be reset.".to_owned())
        }
        _ => Ok(()),
    }
}

/// The folders below `dir` that `cwd` is in (empty: `cwd` is `dir` itself); `None` when it is
/// somewhere else. Case is ignored in the prefix only (Windows paths), the rest is kept.
pub(crate) fn folders_below(dir: &Path, cwd: &str) -> Option<Vec<String>> {
    // Forward slashes and no `\\?\` verbatim prefix: the profile folder is held in its canonical,
    // verbatim form while a chat's folder is stored plain, and the two must compare equal.
    let norm = |s: &str| {
        let s = s.replace('\\', "/");
        let s = match s.strip_prefix("//?/UNC/") {
            Some(rest) => format!("//{rest}"),
            None => s.strip_prefix("//?/").map(str::to_owned).unwrap_or(s),
        };
        s.trim_end_matches('/').to_owned()
    };
    let cwd = norm(cwd);
    let base = norm(&dir.to_string_lossy());
    let same = cwd
        .get(..base.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(&base));
    let rest = cwd.get(base.len()..).filter(|_| same)?;
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    Some(
        rest.split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

/// The channel a working folder belongs to, and the profile named in it (`None`: the chat's own
/// profile applies).
pub fn channel_of_folder(profile_dir: &Path, cwd: &str) -> Option<(Channel, Option<String>)> {
    let below = |dir: PathBuf| folders_below(&dir, cwd);
    if below(crate::voice::folder(profile_dir)).is_some() {
        return Some((Channel::Voice, None));
    }
    if let Some(parts) = below(profile_dir.join("telegram")) {
        return Some((Channel::Telegram, parts.first().cloned()));
    }
    let parts = below(speaker_folder(profile_dir))?;
    match parts.first().map(String::as_str)? {
        HOUSEHOLD_FOLDER => Some((Channel::Household, None)),
        id => Some((Channel::Speaker, Some(id.to_owned()))),
    }
}

/// The channel recorded for a chat that left its channel's folder.
pub fn kept_channel(db: &Database, chat_id: &str) -> Option<(Channel, Option<String>)> {
    db.snapshot(|tx| {
        tx.query_row(
            "SELECT profile_id FROM chat_channels WHERE chat_id = ?1 AND channel = 'telegram'",
            [chat_id],
            |r| r.get::<_, Option<String>>(0),
        )
    })
    .ok()
    .map(|person| (Channel::Telegram, person))
}

/// The `channel` addendum section (order 12): the prompt of the channel a chat's folder says it
/// is in. A chat anywhere else gets nothing.
pub struct ChannelSection {
    pub db: Arc<Database>,
    pub profile_dir: PathBuf,
}

impl ChannelSection {
    /// The channel a chat's folder says it is in, and the profile whose prompt applies to it:
    /// the one named in the folder when it is a real profile, else the profile the chat belongs
    /// to. `None` for a chat that is in no channel's folder.
    pub fn resolve(&self, chat_id: &str, cwd: &str) -> Option<(Channel, Option<String>)> {
        // A Telegram chat that runs in its project's folder is known by its record instead.
        let (channel, named) = kept_channel(&self.db, chat_id)
            .or_else(|| channel_of_folder(&self.profile_dir, cwd))?;
        let owned = || {
            self.db
                .snapshot(|tx| {
                    Ok::<_, rusqlite::Error>(helm_profiles::store::chat_owner_profile(tx, chat_id))
                })
                .ok()
                .flatten()
        };
        let person = named
            .and_then(|n| {
                self.db
                    .snapshot(|tx| helm_profiles::store::list(tx))
                    .ok()?
                    .into_iter()
                    .find(|p| p.id.eq_ignore_ascii_case(&n))
                    .map(|p| p.id)
            })
            .or_else(owned);
        Some((channel, person))
    }
}

impl AddendumSection for ChannelSection {
    fn id(&self) -> &'static str {
        "channel"
    }
    fn order(&self) -> i32 {
        12
    }
    fn text(&self, ctx: &LaunchCtx<'_>) -> Option<String> {
        let (channel, person) = self.resolve(ctx.chat_id, ctx.cwd)?;
        let base = match &person {
            Some(p) => effective(&self.profile_dir, p, channel),
            None => channel.default_text().to_owned(),
        };
        // A gated person's Telegram chat also gets the gatekeeper section — after the override,
        // so a replaced prompt keeps its own words and the gate still applies.
        if channel == Channel::Telegram {
            if let Some(p) = &person {
                if let Some(gate) = gatekeeper(&self.profile_dir, p) {
                    return Some(format!("{base}\n\n{gate}"));
                }
            }
        }
        Some(base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_name_their_channel_and_overrides_replace_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let at = |rel: &str| format!("{}/{rel}", p.display());
        // (working folder, channel, profile named in it)
        type Want<'a> = Option<(Channel, Option<&'a str>)>;
        let cases: Vec<(String, Want)> = vec![
            (at("voice"), Some((Channel::Voice, None))),
            (at("voice/"), Some((Channel::Voice, None))),
            (at("telegram/abc"), Some((Channel::Telegram, Some("abc")))),
            (
                at("telegram/abc/files"),
                Some((Channel::Telegram, Some("abc"))),
            ),
            (at("speaker/abc"), Some((Channel::Speaker, Some("abc")))),
            (at("speaker/household"), Some((Channel::Household, None))),
            (at("voicemail"), None),
            (at("telegram"), Some((Channel::Telegram, None))),
            (at("speaker"), None),
            ("C:/work/other".to_owned(), None),
        ];
        for (cwd, want) in cases {
            let got = channel_of_folder(p, &cwd);
            let want = want.map(|(c, n)| (c, n.map(str::to_owned)));
            assert_eq!(got, want, "{cwd}");
        }

        // A profile folder held in its canonical verbatim form still matches a plain chat folder,
        // and the other way round.
        let verbatim = |dir: &str, cwd: &str, want: Option<Channel>| {
            let got = channel_of_folder(Path::new(dir), cwd).map(|(c, _)| c);
            assert_eq!(got, want, "{dir} vs {cwd}");
        };
        verbatim(
            r"\\?\C:\data\Helm",
            r"C:\data\Helm\voice",
            Some(Channel::Voice),
        );
        verbatim(
            r"\\?\C:\data\Helm",
            r"C:\data\Helm\telegram\abc",
            Some(Channel::Telegram),
        );
        verbatim(
            r"C:\data\Helm",
            r"\\?\C:\data\Helm\speaker\household",
            Some(Channel::Household),
        );
        verbatim(
            r"\\?\UNC\srv\share\Helm",
            r"\\srv\share\Helm\voice",
            Some(Channel::Voice),
        );
        verbatim(r"\\?\C:\data\Helm", r"C:\data\Other\voice", None);

        for c in CHANNELS {
            assert_eq!(Channel::parse(c.id()), Some(c));
            assert_eq!(effective(p, "abc", c), c.default_text());
        }
        save_override(p, "abc", Channel::Voice, "  Be brief.\n").unwrap();
        assert_eq!(effective(p, "abc", Channel::Voice), "Be brief.");
        assert_eq!(effective(p, "other", Channel::Voice), VOICE, "per person");
        // The default's own text, or nothing, clears the override.
        save_override(p, "abc", Channel::Voice, VOICE).unwrap();
        assert!(!override_path(p, "abc", Channel::Voice).exists());
        save_override(p, "abc", Channel::Telegram, "x").unwrap();
        save_override(p, "abc", Channel::Telegram, "  ").unwrap();
        assert_eq!(load_override(p, "abc", Channel::Telegram), None);
        assert!(save_override(
            p,
            "abc",
            Channel::Telegram,
            &"x".repeat(MAX_PROMPT_CHARS + 1)
        )
        .is_err());
        save_override(p, "abc", Channel::Speaker, "Hush.").unwrap();
        reset_override(p, "abc", Channel::Speaker).unwrap();
        reset_override(p, "abc", Channel::Speaker).unwrap();
        assert_eq!(effective(p, "abc", Channel::Speaker), SPEAKER);

        // The gatekeeper section follows one person's switch (on unless turned off) and names
        // the mark a delivered batch carries.
        assert!(GATEKEEPER.contains(BATCH_MARK));
        // A small model only keeps these if they are said in so many words: ids copied whole,
        // options for questions alone, asked-for results and timers never held, and the at-the-PC
        // hold narrowed to routine news.
        for rule in [
            "Copy each row's id exactly as given",
            "Options belong only to rows marked question",
            "any timer or reminder they set",
            "those are never held or dropped",
            "only routine news, hold",
            // What is already on the phone: edit the same topic while unanswered, never after a
            // reply; a repeat is a short reply; urgent pings; soon goes on the pinned list.
            "same topic",
            "replied since",
            "never edit it",
            "a short reply to the earlier message",
            "never the same text twice",
            "send with urgent",
            "choose standing with a short key",
            "app_telegram_standing",
            "without ever naming the kinds",
        ] {
            assert!(GATEKEEPER.contains(rule), "prompt keeps the rule: {rule}");
        }
        // The Telegram default carries the message rules in so many words.
        for rule in [
            "Lead with the bottom line",
            "No ids, item numbers, job or chat names",
            "file sizes or file paths",
            "<blockquote expandable>",
            "only for the one thing that needs them today",
            "Never send the same thing twice",
            "one or two sentences",
            // Routing: work meant for another chat goes there, not into a new chat or a reply
            // that sends the person to do it themselves.
            "app_list_chats",
            "app_send_message",
            "names another chat as the place for the work",
            "app_wait_for chat_idle",
        ] {
            assert!(TELEGRAM.contains(rule), "prompt keeps the rule: {rule}");
        }
        assert_eq!(
            gatekeeper(p, "abc").as_deref(),
            Some(GATEKEEPER),
            "on by default"
        );
        let policy = crate::people::telegram_paths(p, "abc").policy;
        crate::telegram::write_private(
            &policy,
            &crate::telegram::PolicyFile {
                gate: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(gatekeeper(p, "abc"), None);
        assert_eq!(
            gatekeeper(p, "other").as_deref(),
            Some(GATEKEEPER),
            "per person"
        );
        // A person who gets only what was asked for: their gate is told so, after the rest.
        let strict = crate::telegram::PolicyFile {
            asked_only: true,
            ..Default::default()
        };
        crate::telegram::write_private(&policy, &strict).unwrap();
        let told = gatekeeper(p, "abc").unwrap();
        assert!(told.starts_with(GATEKEEPER) && told.ends_with(ASKED_ONLY));
    }
}
