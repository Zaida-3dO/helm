//! Alerts from other programs on the home network (a leak sensor, a list of reminders), as this
//! PC takes them. The hub's bot does the ringing; what comes here is the rest:
//!
//! - an alert that can wait, offered to Helm before the bot says anything. One that needs a look
//!   soon gets a line on the person's pinned list, one that is background is held for their
//!   digest. `Ok` means Helm has it; anything else and the bot sends it itself.
//! - a `message` from a program on the home network, offered the same way: it waits in the
//!   person's ledger like a chat's message, and their Telegram chat decides what becomes of it.
//! - word of a message the bot has sent, noted as being on the person's phone, so their Telegram
//!   chat answers or edits it instead of saying the same again.
//! - word that what one was about is over: its line comes off the pinned list.

use crate::client::{AlertLevel, LineHandle, SaidAlert, TelegramAlert};
use crate::sink::Ctx;
use crate::telegram::{self, SentNote};
use crate::tg_ledger::{self, Kind, State};
use crate::tg_sent::{self, SentKind};
use helm_chats::types::TelegramSent;

/// What the pinned list and the digest are called in the note that goes with the person's next
/// message.
const ON_LIST: &str = "Pinned list";

/// Take one alert (blocking). `line` is where the pinned list is put up.
pub(crate) fn take(
    c: &Ctx,
    line: Option<&LineHandle>,
    a: &TelegramAlert,
    now: i64,
) -> Result<(), String> {
    if a.level == AlertLevel::Over {
        return off_the_list(c, line.ok_or("there is no line to the hub")?, a, now);
    }
    if a.sent {
        return noted(c, a, now);
    }
    // A person who has turned the gate off wants nothing kept back from their phone.
    if !telegram::load_file(&c.policy_path).gate {
        return Err("this person's phone is not filtered".into());
    }
    match a.level {
        AlertLevel::Soon => on_the_list(c, line.ok_or("there is no line to the hub")?, a, now),
        AlertLevel::Note => for_the_digest(c, a, now),
        AlertLevel::Message => for_the_gate(c, a, now),
        AlertLevel::Wake | AlertLevel::Today => Err("that one rings now".into()),
        AlertLevel::Over => unreachable!("handled above"),
    }
}

/// The bot has sent it: note what the phone shows.
fn noted(c: &Ctx, a: &TelegramAlert, now: i64) -> Result<(), String> {
    let text = as_shown(&a.text, a.picture.as_deref());
    let urgent = matches!(a.level, AlertLevel::Wake | AlertLevel::Today);
    c.db.write(|tx| {
        let edited = match a.message_id {
            Some(n) => tg_sent::record_edit(tx, &c.profile_id, n, &text, now)?,
            None => false,
        };
        if !edited {
            tg_sent::record_sent(
                tx,
                &c.profile_id,
                a.message_id,
                SentKind::Message,
                &text,
                urgent,
                now,
            )?;
        }
        // Offered first and kept here, but the hub did not hear that and sent it: it has been
        // told, so the digest leaves it out.
        if let Some(row) = tg_ledger::by_ask_id(tx, &row_name(&a.id))? {
            tg_ledger::decide(tx, &row.id, State::Sent, Some(&text), None, None, now)?;
        }
        Ok::<_, rusqlite::Error>(())
    })
    .map_err(|_| "it could not be noted".to_owned())?;
    if let Some(tag) = telegram::load_tag(&c.tag_path) {
        // The whole text, as it reached the phone: the row shows the alert as the message it was.
        c.rt.add_telegram_row(
            &tag.chat_id,
            &format!("Sent to you on Telegram: {text}"),
            TelegramSent {
                from: "Helm".to_owned(),
                from_chat: None,
                text,
                file: None,
            },
        );
    }
    Ok(())
}

/// The ledger's name for the row an alert is held in.
fn row_name(id: &str) -> String {
    format!("{ROW_NAME}{id}")
}

const ROW_NAME: &str = "alert:";

/// Whether a ledger row is an alert the hub sent.
pub(crate) fn is_row_name(ask_id: &str) -> bool {
    ask_id.starts_with(ROW_NAME)
}

fn for_the_digest(c: &Ctx, a: &TelegramAlert, now: i64) -> Result<(), String> {
    let text = plain(&a.text);
    let from = match a.topic.as_deref() {
        Some(t) if t.starts_with("reminder:") => "a reminder",
        _ => "an alert",
    };
    c.db.write(|tx| {
        let id = tg_ledger::insert(
            tx,
            &tg_ledger::NewRow {
                profile_id: &c.profile_id,
                from_chat_id: "",
                from_title: from,
                kind: Kind::Alert,
                text: &text,
                options: &[],
                ask_id: Some(&row_name(&a.id)),
                asked: None,
            },
            now,
        )?;
        tg_ledger::decide(tx, &id, State::Held, None, None, None, now)?;
        Ok::<_, rusqlite::Error>(())
    })
    .map_err(|_| "it could not be kept".to_owned())
}

/// A `message`: a row the person's Telegram chat decides, like a message from a chat. Past the
/// hourly limit for the queue it is kept back for the digest, so a program that posts in a loop
/// does not reach the phone that way.
fn for_the_gate(c: &Ctx, a: &TelegramAlert, now: i64) -> Result<(), String> {
    let app = a.from.as_deref().unwrap_or("on the home network");
    let from = match &a.topic {
        Some(t) => format!("the app {app} ({t})"),
        None => format!("the app {app}"),
    };
    // Only a chat's quote is checked against what somebody really wrote, so say this one is not.
    let asked = a
        .asked
        .as_ref()
        .map(|w| format!("{w} (the app's word for it, not checked by Helm)"));
    let in_budget = crate::notify::INTAKE.take(&c.profile_id, now);
    c.db.write(|tx| {
        let id = tg_ledger::insert(
            tx,
            &tg_ledger::NewRow {
                profile_id: &c.profile_id,
                from_chat_id: "",
                from_title: &from,
                kind: Kind::Message,
                text: a.text.trim(),
                options: &[],
                ask_id: Some(&row_name(&a.id)),
                asked: asked.as_deref(),
            },
            now,
        )?;
        if !in_budget {
            let why = Some("the hourly limit for the queue is reached");
            tg_ledger::decide(tx, &id, State::Held, None, why, None, now)?;
        }
        Ok::<_, rusqlite::Error>(())
    })
    .map_err(|_| "it could not be kept".to_owned())
}

fn on_the_list(c: &Ctx, line: &LineHandle, a: &TelegramAlert, now: i64) -> Result<(), String> {
    let key = standing_key(a);
    let said = one_line(&plain(&a.text));
    let before =
        c.db.snapshot(|tx| tg_sent::standing_lines(tx, &c.profile_id))
            .map_err(|_| "the pinned list could not be read".to_owned())?
            .into_iter()
            .find(|(k, _)| *k == key)
            .map(|(_, l)| l);
    let put =
        c.db.write(|tx| tg_sent::standing_set(tx, &c.profile_id, &key, &said, now))
            .map_err(|_| "the line could not be saved".to_owned())?;
    if !put {
        return Err("the pinned list is full".into());
    }
    if let Err(e) = crate::tg_gate::refresh_standing(&c.db, line, &c.person, &c.profile_id, now) {
        // The bot sends it instead, so the list must not bring it up a second time.
        let undone = c.db.write(|tx| match &before {
            Some(old) => tg_sent::standing_set(tx, &c.profile_id, &key, old, now),
            None => tg_sent::standing_remove(tx, &c.profile_id, &key),
        });
        if undone.is_err() {
            log::warn!("relay: an alert's line could not be taken off the pinned list again");
        }
        return Err(e);
    }
    let from = match &a.topic {
        Some(t) => format!("{ON_LIST} ({t})"),
        None => ON_LIST.to_owned(),
    };
    if telegram::remember_sent(&c.sent_path, &from, &said).is_err() {
        log::warn!("relay: the note of an alert on the pinned list could not be saved");
    }
    Ok(())
}

/// What `a` was about is over, so its line goes.
fn off_the_list(c: &Ctx, line: &LineHandle, a: &TelegramAlert, now: i64) -> Result<(), String> {
    let key = standing_key(a);
    let before =
        c.db.snapshot(|tx| tg_sent::standing_lines(tx, &c.profile_id))
            .map_err(|_| "the pinned list could not be read".to_owned())?
            .into_iter()
            .find(|(k, _)| *k == key);
    let Some((_, old)) = before else {
        return Ok(());
    };
    c.db.write(|tx| tg_sent::standing_remove(tx, &c.profile_id, &key))
        .map_err(|_| "the line could not be removed".to_owned())?;
    if let Err(e) = crate::tg_gate::refresh_standing(&c.db, line, &c.person, &c.profile_id, now) {
        // The hub offers it again, so the line stays until the phone can be changed.
        let undone =
            c.db.write(|tx| tg_sent::standing_set(tx, &c.profile_id, &key, &old, now));
        if undone.is_err() {
            log::warn!("relay: a line could not be put back on the pinned list");
        }
        return Err(e);
    }
    Ok(())
}

/// What the phone shows of an alert, in bare words.
fn as_shown(text: &str, picture: Option<&str>) -> String {
    let words = plain(text);
    match picture {
        None => words,
        Some(name) if words.is_empty() => format!("a picture ({name})"),
        Some(name) => format!("{words} (with a picture, {name})"),
    }
}

/// The pinned list's key for an alert: what it is about, so the next word on the same thing
/// replaces the line. With no topic, the alert it follows on from, else itself.
fn standing_key(a: &TelegramAlert) -> String {
    let mut key = String::new();
    for ch in a.topic.as_deref().unwrap_or("").chars() {
        if ch.is_ascii_alphanumeric() {
            key.push(ch.to_ascii_lowercase());
        } else if !key.is_empty() && !key.ends_with('-') {
            key.push('-');
        }
    }
    let key = key.trim_end_matches('-');
    if key.is_empty() {
        return format!("alert-{}", a.onto.as_deref().unwrap_or(&a.id))
            .chars()
            .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
            .take(tg_sent::MAX_STANDING_KEY)
            .collect();
    }
    if key.len() <= tg_sent::MAX_STANDING_KEY {
        return key.to_owned();
    }
    // Too long to fit: its start, and enough of a hash that two long names stay apart.
    use sha2::Digest;
    let hash = sha2::Sha256::digest(key.as_bytes());
    let tail: String = hash.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("{}-{tail}", &key[..tg_sent::MAX_STANDING_KEY - 9])
}

/// An alert's words without the marks Telegram reads.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text.trim();
    while let Some(at) = rest.find('<') {
        let (before, tag) = rest.split_at(at);
        out.push_str(before);
        let named = tag[1..]
            .trim_start_matches('/')
            .starts_with(|c: char| c.is_ascii_alphabetic());
        match tag.find('>').filter(|_| named) {
            Some(end) => rest = &tag[end + 1..],
            None => {
                out.push('<');
                rest = &tag[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The text as one line of the pinned list, cut to what a line holds.
fn one_line(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= tg_sent::MAX_STANDING_LINE {
        return flat;
    }
    let cut: String = flat.chars().take(tg_sent::MAX_STANDING_LINE - 1).collect();
    format!("{}…", cut.trim_end())
}

/// What the person was told by the bot since they last wrote, as notes for their Telegram chat:
/// the hub sends these with their message, so "done" is understood even if this PC was off.
pub(crate) fn said_notes(said: &[SaidAlert]) -> impl Iterator<Item = SentNote> + '_ {
    said.iter().map(|a| SentNote {
        from: match &a.topic {
            Some(t) => format!("Alert ({t})"),
            None => "Alert".to_owned(),
        },
        text: telegram::cut_chars(&as_shown(&a.text, a.picture.as_deref()), 600).0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_a_key_that_stays_the_same_and_plain_words() {
        let alert = |topic: Option<&str>, onto: Option<&str>| TelegramAlert {
            id: "7".into(),
            person: None,
            level: AlertLevel::Soon,
            text: String::new(),
            topic: topic.map(str::to_owned),
            picture: None,
            onto: onto.map(str::to_owned),
            sent_at: 0,
            sent: false,
            message_id: None,
            from: None,
            asked: None,
        };
        let long = "a very long name of a thing that goes on and on";
        for (topic, onto, want) in [
            (Some("reminder:AB12"), None, "reminder-ab12"),
            (Some("  Hall sensor! "), Some("3"), "hall-sensor"),
            (None, Some("3"), "alert-3"),
            (None, None, "alert-7"),
            (Some("!!"), None, "alert-7"),
        ] {
            assert_eq!(standing_key(&alert(topic, onto)), want, "{topic:?}");
        }
        let key = standing_key(&alert(Some(long), None));
        assert!(tg_sent::check_standing(&key, "x").is_ok(), "{key}");
        assert_ne!(
            key,
            standing_key(&alert(Some(&format!("{long} too")), None))
        );

        for (text, want) in [
            ("<b>Tap</b> left <i>on</i>", "Tap left on"),
            ("a < b and b > c", "a < b and b > c"),
            ("<blockquote expandable>more</blockquote> <3", "more <3"),
        ] {
            assert_eq!(plain(text), want);
        }
        assert_eq!(as_shown("", Some("a.jpg")), "a picture (a.jpg)");
        assert_eq!(
            as_shown("<b>Tea</b>", Some("a.jpg")),
            "Tea (with a picture, a.jpg)"
        );
        assert_eq!(one_line("two\n  lines "), "two lines");
        let line = one_line(&"word ".repeat(100));
        assert!(tg_sent::check_standing("k", &line).is_ok(), "{line}");
    }
}
