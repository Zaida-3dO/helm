//! Deciding what to do with a message: whether it is shown in Spanish at all, which kind of
//! rendering it gets, and what text goes to the translator. Pure: no database, no model.

use super::protect::{protect, Protected, SpanKind};
use super::types::EsMode;
use crate::learner::types::{Lang, LongReplies};
use crate::lexicon::tokenize;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// More prose than this (after code and links are taken out) makes a reply a summary.
pub const LONG_PROSE_CHARS: usize = 1_200;
/// This share of the text being code, paths and links makes a reply a summary.
pub const TECHNICAL_SHARE: f32 = 0.4;
/// This many code blocks make a reply a summary.
pub const CODE_BLOCKS_FOR_SUMMARY: usize = 2;
/// The share of code and links only counts for a text longer than this: a short sentence with
/// one command in it is still a sentence.
pub const TECHNICAL_MIN_CHARS: usize = 300;
/// A reply longer than this is only ever summarised.
pub const MAX_FULL_CHARS: usize = 36_000;
/// The longest text of the reader's own that is rendered.
pub const MAX_OWN_CHARS: usize = 12_000;
/// A text longer than this goes to the translator in pieces, cut at paragraphs.
pub const CHUNK_CHARS: usize = 1_800;
/// The most of a very long text a summary is made from (its start and its end).
pub const SUMMARY_SOURCE_CHARS: usize = 12_000;

/// Whose words these are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The agent's reply.
    Reply,
    /// The reader's own message.
    Own,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Reply => "reply",
            Kind::Own => "own",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "reply" => Some(Kind::Reply),
            "own" => Some(Kind::Own),
            _ => None,
        }
    }
}

/// What to do with one message.
#[derive(Clone, Debug)]
pub struct Plan {
    pub kind: Kind,
    pub mode: EsMode,
    /// The text the reader sees (notes for the agent taken off).
    pub text: String,
    pub sha: String,
    /// `text` with the pieces that must stay as written taken out.
    pub protected: Protected,
    pub lang: Lang,
}

/// The hash a text is cached under.
pub fn sha_of(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

// ---- Which rows, and what text of them ----

/// The line of a bracketed note at the start of `text` that begins with `prefix`: `[prefix…]\n`
/// with nothing but the closing bracket at the end of the line. Answers what follows it.
fn drop_note<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(prefix)?;
    let end = rest.find('\n')?;
    let line = &rest[..end];
    let close = line.find(']')?;
    (close + 1 == line.len()).then(|| &rest[end + 1..])
}

fn strip_telegram(text: &str) -> &str {
    let Some(rest) = drop_note(text, "[Sent from Telegram:") else {
        return text;
    };
    drop_note(rest, "[Sent to the user on Telegram by other chats").unwrap_or(rest)
}

fn strip_voice(text: &str) -> &str {
    let mut rest = text;
    if rest.starts_with("[Voice chat: you are") {
        const END: &str = "If not, answer exactly [quiet].]\n";
        if let Some(i) = rest.find(END) {
            rest = &rest[i + END.len()..];
        }
    }
    let Some(mut rest) = drop_note(rest, "[Voice · ") else {
        return text;
    };
    while let Some(next) = drop_note(rest, "[Not heard by the user:") {
        rest = next;
    }
    rest
}

fn strip_speaker(text: &str) -> &str {
    let Some(mut rest) = drop_note(text, "[Speaker · ") else {
        return text;
    };
    for prefix in [
        "[Previous conversation ended:",
        "[Said on the speaker just before:",
    ] {
        if let Some(next) = drop_note(rest, prefix) {
            rest = next;
        }
    }
    rest
}

fn strip_typed_on(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("[Typed on ") else {
        return text;
    };
    let Some(end) = rest.find("]\n") else {
        return text;
    };
    let name = &rest[..end];
    let ok = (1..=40).contains(&name.chars().count())
        && !name.chars().any(|c| c == '[' || c == ']' || c.is_control());
    if ok {
        &rest[end + 2..]
    } else {
        text
    }
}

/// The text of a chat row as it is shown in Spanish, or `None` when the row is not shown that
/// way: only the reader's own plain messages (the notes the transcript hides are taken off) and
/// the agent's finished replies. Agent notes, messages from other chats, pages and Helm's own
/// notes, tool results, thinking and context rows are never rendered.
pub fn own_text(role: &str, status: &str, text: &str, details: &Value) -> Option<(Kind, String)> {
    match role {
        "assistant" => {
            let t = text.trim();
            let quiet: String = t.split_whitespace().collect::<String>().to_lowercase();
            (status == "complete" && !t.is_empty() && quiet != "[quiet]")
                .then(|| (Kind::Reply, text.trim_end().to_owned()))
        }
        "user" => {
            if details.get("kind").is_some_and(|k| !k.is_null()) {
                return None;
            }
            let shown = match details.get("origin").and_then(Value::as_str) {
                None | Some("typed") => text,
                Some("telegram") => strip_telegram(text),
                Some("voice") => strip_voice(text),
                Some("speaker") => strip_speaker(text),
                Some("remote") => strip_typed_on(text),
                Some(_) => return None,
            };
            let shown = shown.trim();
            (!shown.is_empty()).then(|| (Kind::Own, shown.to_owned()))
        }
        _ => None,
    }
}

// ---- The plan ----

/// Words of the text, not counting placeholders.
pub fn word_count(text: &str) -> usize {
    tokenize(text).len()
}

/// Decide what a text gets. `None` when there is nothing to put into Spanish (no words outside
/// code and links, or too long to be worth it for the reader's own message).
pub fn plan(
    kind: Kind,
    text: &str,
    lang: Lang,
    long_replies: LongReplies,
    translate_all: bool,
) -> Option<Plan> {
    let protected = protect(text);
    if word_count(&protected.text) == 0 {
        return None;
    }
    let mode = match kind {
        Kind::Own => {
            if text.chars().count() > MAX_OWN_CHARS {
                return None;
            }
            if lang == Lang::Spanish {
                EsMode::OwnSpanish
            } else {
                EsMode::Own
            }
        }
        Kind::Reply => {
            let heavy = protected.prose_chars() > LONG_PROSE_CHARS
                || (text.len() > TECHNICAL_MIN_CHARS
                    && protected.protected_share(text.len()) >= TECHNICAL_SHARE)
                || protected.count(SpanKind::Fence) >= CODE_BLOCKS_FOR_SUMMARY
                || protected.count(SpanKind::Table) >= 1;
            let too_long = text.chars().count() > MAX_FULL_CHARS;
            if too_long || (!translate_all && heavy && long_replies == LongReplies::Summary) {
                EsMode::Summary
            } else {
                EsMode::Full
            }
        }
    };
    Some(Plan {
        kind,
        mode,
        sha: sha_of(text),
        text: text.to_owned(),
        protected,
        lang,
    })
}

/// A text cut into pieces of about `max` characters at paragraph breaks (then line breaks, then
/// spaces when one line is longer than that). Joining the pieces with a blank line gives the
/// text back, apart from the breaks. A placeholder is never cut: it holds no space.
pub fn chunks(text: &str, max: usize) -> Vec<String> {
    fn push_piece(piece: &str, out: &mut Vec<String>, cur: &mut String, max: usize) {
        if !cur.is_empty() && cur.chars().count() + piece.chars().count() + 2 > max {
            out.push(std::mem::take(cur));
        }
        if !cur.is_empty() {
            cur.push_str("\n\n");
        }
        cur.push_str(piece);
    }
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for para in text.split("\n\n") {
        let para = para.trim_matches('\n');
        if para.is_empty() {
            continue;
        }
        if para.chars().count() <= max {
            push_piece(para, &mut out, &mut cur, max);
            continue;
        }
        // One paragraph longer than a piece: by lines, then by words.
        for line in para.split('\n') {
            if line.chars().count() <= max {
                push_piece(line, &mut out, &mut cur, max);
                continue;
            }
            let mut part = String::new();
            for word in line.split(' ') {
                if !part.is_empty() && part.chars().count() + word.chars().count() + 1 > max {
                    push_piece(&part, &mut out, &mut cur, max);
                    part.clear();
                }
                if !part.is_empty() {
                    part.push(' ');
                }
                part.push_str(word);
            }
            if !part.is_empty() {
                push_piece(&part, &mut out, &mut cur, max);
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// A very long text cut down to its start and its end, at blanks.
pub fn clip(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_owned();
    }
    let head_len = max * 3 / 4;
    let tail_len = max - head_len;
    let head: String = chars[..head_len].iter().collect();
    let tail: String = chars[chars.len() - tail_len..].iter().collect();
    // Cut at blanks, so a placeholder is never cut in two.
    let head = head
        .rfind(char::is_whitespace)
        .map_or(head.as_str(), |i| &head[..i]);
    let tail = tail
        .find(char::is_whitespace)
        .map_or(tail.as_str(), |i| &tail[i..]);
    format!("{}\n\n…\n\n{}", head.trim_end(), tail.trim_start())
}
