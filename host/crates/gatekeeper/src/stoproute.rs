//! The stop judge's decision table, kept pure so one table can test all of it.
//!
//! A chat ends a turn and may be about to wait for the user, or to stop with work left.
//! [`pre_model`] says which turn ends the judge never looks at (nothing is asked of a model for
//! them), [`reads_like_stop`] which of the rest say so themselves, [`parse_answer`] checks what
//! the model said, and [`route`] turns that into what Helm does, with the facts it can check for
//! itself:
//!
//! - what the model calls a blocker, a failure or a stop the user asked for is a stop;
//! - "carry on" needs the model's confidence to reach the gate's bar, and anything that matches
//!   the hard-to-undo word list ([`crate::route::hard_to_undo`]) is a blocker whatever the model
//!   said;
//! - "the plan limit" is checked against the usage reading and the local work that remains;
//! - a chain of nudges is bounded: three until the user writes, and never the same question twice.
//!
//! Anything unclear lets the chat stop, which is what happens with no judge at all.

use crate::route::{hard_to_undo, Caps};
use helm_chats::seams::StopKind;
use serde_json::Value;

/// The stop judge's own limits: one judgement at a time, ten waiting, thirty an hour.
pub const STOP_CAPS: Caps = Caps {
    running: 1,
    waiting: 10,
    per_hour: 60,
};

/// The same for turn ends that do not read like a stop, counted apart so they never use up the
/// judgements of those that do.
pub const QUIET_CAPS: Caps = Caps {
    running: 1,
    waiting: 3,
    per_hour: 60,
};

/// Nudges a chat gets, until the user writes, before it is let stop.
pub const MAX_NUDGES: i64 = 3;

/// How much of the end of a message is read for a question, a stop line or a hard-to-undo step.
pub const TAIL_CHARS: usize = 600;

const STOP_PHRASES: &[&str] = &[
    "shall i",
    "should i",
    "would you like",
    "let me know",
    "your go",
    "go-ahead",
    "go ahead",
    "confirm",
    "approve",
    "wait for your",
    "before i proceed",
    "need you to",
    "want me to",
    "say the word",
    "just say",
    "if you want",
    "if you like",
    "if you'd like",
];

/// What a chat says when it gives up on finding something out. It asks nothing, so it counts
/// only for whether a turn end reads like a stop.
const GIVE_UP_PHRASES: &[&str] = &[
    "i do not know",
    "i do not have",
    "i have not seen",
    "i cannot see",
    "i'm not sure",
    "i am not sure",
];

/// Lower case, with typographic apostrophes and "n't" written out, as the phrase lists are.
fn plain(text: &str) -> String {
    text.to_lowercase()
        .replace('\u{2019}', "'")
        .replace("can't", "cannot")
        .replace("n't", " not")
}

/// What a chat that ends with work still to do tends to say. None of these is proof: the model
/// reads the conversation and says whether anything is left with nothing set to do it.
const LEFT_PHRASES: &[&str] = &[
    "left to do",
    "what's left",
    "what\u{2019}s left",
    "what is left",
    "still to do",
    "still needs",
    "still need to",
    "still pending",
    "to be done",
    "not yet",
    "remaining",
    "next steps",
    "next session",
    "for whoever",
    "picks up",
    "pick it up",
    "pick this up",
    "will take over",
    "takes over",
    "waiting for",
    "waiting on",
    "once it finishes",
    "when it finishes",
    "i'll report",
    "i\u{2019}ll report",
    "i will report",
];

/// How much of the end of a message is read for work left: such a note is often a few paragraphs.
const LEFT_CHARS: usize = 1_500;

/// Whether a chat's last message names work that is still to do, without asking anything.
pub fn leaves_work(last: &str) -> bool {
    let lower = tail(last, LEFT_CHARS).to_lowercase();
    LEFT_PHRASES.iter().any(|p| lower.contains(p))
}

/// The last `max` characters of `text`.
pub fn tail(text: &str, max: usize) -> String {
    let n = text.chars().count();
    text.chars().skip(n.saturating_sub(max)).collect()
}

/// Whether the end of a message itself says the chat may be stopping short: it reads like a stop,
/// gives up on finding something out, or names work left. A turn end that does neither is looked
/// at too, more lightly: the judge acts on it only when it finds work left.
pub fn reads_like_stop(last: &str) -> bool {
    let end = plain(&tail(last, TAIL_CHARS));
    looks_like_stop(last) || leaves_work(last) || GIVE_UP_PHRASES.iter().any(|p| end.contains(p))
}

/// Whether a chat's last message reads like a stop: a question mark near the end, a "Stopped:"
/// line, or one of a fixed list of phrases.
pub fn looks_like_stop(last: &str) -> bool {
    let end = tail(last, TAIL_CHARS);
    if end.contains('?') {
        return true;
    }
    let lower = plain(&end);
    says_stopped(&end) || STOP_PHRASES.iter().any(|p| lower.contains(p))
}

/// What a chat that is collecting the user's items says, in the form [`normalise`] gives it.
const GATHER_PHRASES: &[&str] = &[
    "say go when done",
    "say go when you re done",
    "say go when you are done",
    "say go when you have finished",
    "say go once you re done",
    "say go once you are done",
    "say go when that s all",
    "say go when that is all",
    "tell me when that s all",
    "tell me when that is all",
    "let me know when that s all",
    "let me know when that is all",
    "when that s everything",
    "when that is everything",
    "anything else to add",
    "anything else for the list",
    "is there more to come",
    "send me the rest",
];

/// What the user hands over one by one.
const LIST_WORDS: &[&str] = &["list", "items", "feedback", "requests", "points", "ideas"];

/// Whether a chat's last message says it is still collecting a list from the user, or waiting for
/// the rest of one. It has asked for nothing: the next step is the user's next item, so telling it
/// to carry on would start work on half a list. Collecting or waiting for anything else (logs, the
/// rest of the tests) does not count, and neither does a message that says why it stopped.
pub fn is_gathering(last: &str) -> bool {
    let end = tail(last, TAIL_CHARS);
    if says_stopped(&end) {
        return false;
    }
    let text = normalise(&end);
    let words: Vec<&str> = text.split(' ').collect();
    let padded = format!(" {text} ");
    if GATHER_PHRASES
        .iter()
        .any(|p| padded.contains(&format!(" {p} ")))
    {
        return true;
    }
    (0..words.len()).any(|i| {
        let next = |n: usize| words.get(i + n).copied().unwrap_or("");
        match words[i] {
            // "Collecting your list", "gathering the rest of your feedback".
            "collecting" | "gathering" | "noting" => {
                let near = &words[i + 1..words.len().min(i + 7)];
                near.iter()
                    .position(|w| LIST_WORDS.contains(w))
                    .is_some_and(|at| {
                        near[..at].contains(&"your")
                            || (near[at] == "list" && near[..at] == ["the"])
                    })
            }
            // "Waiting for the rest", but not "for the rest to finish" or "of the tests".
            "wait" | "waiting" if matches!(next(1), "for" | "on") => {
                (next(2), next(3)) == ("the", "rest")
                    && match next(4) {
                        "to" => false,
                        "of" => {
                            matches!(next(5), "your" | "it" | "them")
                                || (next(5) == "the" && LIST_WORDS.contains(&next(6)))
                        }
                        _ => true,
                    }
            }
            _ => false,
        }
    })
}

/// Whether the text has a line saying the chat stopped, and why.
fn says_stopped(text: &str) -> bool {
    text.to_lowercase()
        .lines()
        .any(|l| l.trim_start().starts_with("stopped:"))
}

/// The phone channel the user's latest message came in by. Only the chat's final message of a
/// turn reaches them there, and they can click nothing in the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phone {
    /// Typed on the phone (Telegram).
    Text,
    /// Said to the phone or a speaker: the reply is waited for, aloud.
    Spoken,
}

/// What the host knows of a turn end before it asks any model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pre<'a> {
    /// The chat's gather-only switch is on: it is collecting the user's items and acting on
    /// none of them, so its turn ends are never looked at whatever the mode says.
    pub gather_only: bool,
    /// The chat's working mode is run to completion.
    pub run_mode: bool,
    pub side_chat: bool,
    /// The phone channel the user's latest message came in by, when it did.
    pub phone: Option<Phone>,
    /// The latest message came from a Telegram group.
    pub group: bool,
    /// The chat's last assistant message.
    pub last: &'a str,
    /// The chat declared a wait on something.
    pub open_wait: bool,
    /// The chat has sent its hand-over since its latest message came in: what it names as left is
    /// the business of the chat it reported to.
    pub handed_over: bool,
}

/// Why a turn end is not looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    GatherOnly,
    CheckIn,
    SideChat,
    /// The turn came from a Telegram group: not the user's own phone, and outsiders wrote it.
    GroupChat,
    /// A spoken exchange whose reply does not read like a stop: it is not kept waiting for a
    /// check.
    Spoken,
    /// It asks nothing, and what it names as left went to the chat it reported to.
    HandedOver,
    /// It is collecting a list from the user, and the list is not finished.
    Gathering,
    OpenWait,
}

/// The first row that matches wins. `None`: the turn end goes on to the limits and the judge.
pub fn pre_model(p: &Pre<'_>) -> Option<Skip> {
    if p.gather_only {
        Some(Skip::GatherOnly)
    } else if !p.run_mode {
        Some(Skip::CheckIn)
    } else if p.side_chat {
        Some(Skip::SideChat)
    } else if p.group {
        Some(Skip::GroupChat)
    } else if p.phone == Some(Phone::Spoken) && !reads_like_stop(p.last) {
        Some(Skip::Spoken)
    } else if p.handed_over && !looks_like_stop(p.last) {
        Some(Skip::HandedOver)
    } else if is_gathering(p.last) {
        Some(Skip::Gathering)
    } else if p.open_wait {
        Some(Skip::OpenWait)
    } else {
        None
    }
}

/// What the model calls the end of the turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Done,
    Continue,
    /// It ended without asking, with work left and nothing set to do it.
    Unfinished,
    Blocker,
    Limit,
    Failure,
    AskedByUser,
}

/// The model's answer, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub class: Class,
    /// What the chat was about to ask.
    pub question: String,
    /// The reasonable, easy-to-undo default to take instead.
    pub default: String,
    pub reason: String,
    pub confidence: f64,
}

fn text_of(o: &serde_json::Map<String, Value>, key: &str, max: usize) -> String {
    let text: String = o
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .chars()
        .take(max)
        .collect();
    // These words become a flag and a message to the phone: a credential the model copied out of
    // the chat is not sent along.
    if helm_core::secrets::looks_like_secret(&text) {
        return "[hidden: it looked like a credential]".to_owned();
    }
    text
}

/// The helper's line, checked: anything shaped wrong counts as a failure to judge.
pub fn parse_answer(v: &Value) -> Option<Answer> {
    let o = v.as_object()?;
    let class = match o
        .get("class")?
        .as_str()?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "done" => Class::Done,
        "continue" => Class::Continue,
        "unfinished" => Class::Unfinished,
        "blocker" => Class::Blocker,
        "limit" => Class::Limit,
        "failure" => Class::Failure,
        "asked_by_user" | "asked" => Class::AskedByUser,
        _ => return None,
    };
    Some(Answer {
        class,
        question: text_of(o, "question", 400),
        default: text_of(o, "default", 400),
        reason: text_of(o, "reason", 240),
        confidence: o
            .get("confidence")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0),
    })
}

/// How the chat's work stands against Claude's plan limits ([`helm_core::plan_limits`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Usage {
    /// Nothing is known.
    Unknown,
    /// Its next turn may start; the fuller window's percent.
    Below(f64),
    /// Its next turn has to wait.
    Reached(f64),
}

impl Usage {
    pub fn pct(self) -> Option<f64> {
        match self {
            Self::Unknown => None,
            Self::Below(p) | Self::Reached(p) => Some(p),
        }
    }
}

/// What the host checks for itself after the model has answered.
#[derive(Clone, Debug)]
pub struct Facts<'a> {
    /// The gate's confidence bar.
    pub bar: f64,
    pub usage: Usage,
    /// Local-model chats working or with a message waiting.
    pub local_working: i64,
    /// Nudges already sent since the user last wrote, and the question the last one answered.
    pub nudges: i64,
    pub last_nudge_question: &'a str,
    /// The chat's last assistant message.
    pub last: &'a str,
}

/// The words a nudge carries.
#[derive(Clone, Debug, PartialEq)]
pub enum Nudge {
    /// Take the default for the question.
    Default { question: String, default: String },
    /// The model called it the plan limit, but usage is below the line.
    BelowLimit { pct: f64 },
    /// The plan limit is reached, but work that can run on a local model remains.
    UseLocal,
    /// Chats this one started are still working and it declared no wait on them.
    Children { count: i64 },
    /// The turn ended with work left and nothing set to do it.
    Unfinished { left: String, next: String },
}

impl Nudge {
    /// What the nudge answered, for the record and for noticing a repeat.
    pub fn question(&self) -> String {
        match self {
            Self::Default { question, .. } => question.clone(),
            Self::BelowLimit { .. } => "Is the plan limit reached?".into(),
            Self::UseLocal => "Is the plan limit reached with local work left?".into(),
            Self::Children { .. } => "Are the chats you started finished?".into(),
            Self::Unfinished { left, .. } => left.clone(),
        }
    }

    /// What it told the chat to do.
    pub fn default(&self) -> String {
        match self {
            Self::Default { default, .. } => default.clone(),
            Self::BelowLimit { pct } => {
                format!("Plan usage is at {pct:.0}%, below the limit; carry on.")
            }
            Self::UseLocal => "Hand what can run locally to local-model chats, wait for them with \
                app_wait_for and end your turn."
                .into(),
            Self::Children { count } => format!(
                "{count} chats you started are still working; declare a wait on them with \
                 app_wait_for and end your turn."
            ),
            Self::Unfinished { next, .. } => next.clone(),
        }
    }
}

/// What Helm does with a held turn end.
#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    /// Carry on: send the nudge.
    Continue(Nudge),
    /// Let the chat stop, and say why.
    Stop { kind: StopKind, line: String },
    /// The chat finished.
    Done,
}

/// Words compared across two questions: letters and digits only, lower case.
pub fn normalise(q: &str) -> String {
    q.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether two questions ask the same thing. An empty one asks nothing, so it matches none.
pub fn same_question(a: &str, b: &str) -> bool {
    let a = normalise(a);
    !a.is_empty() && a == normalise(b)
}

fn stop(kind: StopKind, line: impl Into<String>) -> Route {
    Route::Stop {
        kind,
        line: line.into(),
    }
}

/// The first of the model's reason or question that says something.
fn why(a: &Answer, fallback: &str) -> String {
    [&a.reason, &a.question]
        .into_iter()
        .find(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| fallback.to_owned())
}

/// The route for one answered turn end.
pub fn route(a: &Answer, f: &Facts<'_>) -> Route {
    let carry_on = match a.class {
        Class::Done => return Route::Done,
        Class::Blocker => return stop(StopKind::Blocker, why(a, "Only you can clear this.")),
        Class::Failure => return stop(StopKind::Failure, why(a, "The work keeps failing.")),
        Class::AskedByUser => return stop(StopKind::Asked, why(a, "You asked it to wait.")),
        Class::Limit => match f.usage {
            Usage::Reached(_) if f.local_working == 0 => {
                return stop(
                    StopKind::Limit,
                    why(a, "The plan's usage limit is reached."),
                )
            }
            Usage::Unknown => {
                return stop(
                    StopKind::Limit,
                    why(a, "The plan's usage limit is reached."),
                )
            }
            Usage::Reached(_) => Nudge::UseLocal,
            Usage::Below(pct) => Nudge::BelowLimit { pct },
        },
        Class::Continue => {
            if a.confidence < f.bar || a.default.is_empty() || a.question.is_empty() {
                return stop(
                    StopKind::Asked,
                    if a.question.is_empty() {
                        why(a, "It stopped to ask.")
                    } else {
                        a.question.clone()
                    },
                );
            }
            Nudge::Default {
                question: a.question.clone(),
                default: a.default.clone(),
            }
        }
        Class::Unfinished => {
            if a.confidence < f.bar || a.default.is_empty() || a.question.is_empty() {
                return stop(
                    StopKind::Asked,
                    why(a, "It stopped with work that may be left."),
                );
            }
            Nudge::Unfinished {
                left: a.question.clone(),
                next: a.default.clone(),
            }
        }
    };
    // A step that grants authority or signs in is the user's, whatever default the model wrote:
    // a nudge approves nothing.
    // Work left is read for its next step only: the rest of the list, and the end of the message,
    // may well name a release or a merge that nothing is about to do yet.
    let unfinished = matches!(carry_on, Nudge::Unfinished { .. });
    let asked = if unfinished { "" } else { a.question.as_str() };
    if [asked, a.default.as_str()]
        .iter()
        .any(|t| names_owner_step(t))
    {
        return stop(
            StopKind::Blocker,
            if a.question.is_empty() {
                "The next step asks for a permission or a sign-in, so it is yours to give."
                    .to_owned()
            } else {
                format!(
                    "The next step asks for a permission or a sign-in, so it is yours to give: {}",
                    a.question
                )
            },
        );
    }
    // Carrying on is checked against what the host can see for itself.
    let end = if unfinished {
        String::new()
    } else {
        tail(f.last, TAIL_CHARS)
    };
    if [asked, a.default.as_str(), end.as_str()]
        .iter()
        .any(|t| hard_to_undo(&without_replies(t)))
    {
        return stop(
            StopKind::Blocker,
            if a.question.is_empty() {
                "The next step looks hard to undo, so it is yours to decide.".to_owned()
            } else {
                format!(
                    "The next step looks hard to undo, so it is yours to decide: {}",
                    a.question
                )
            },
        );
    }
    bound(carry_on, f)
}

/// A nudge is sent only while the run is within its limits: three nudges, and never the same
/// question twice running.
pub fn bound(nudge: Nudge, f: &Facts<'_>) -> Route {
    let question = nudge.question();
    if f.nudges >= MAX_NUDGES {
        return stop(
            StopKind::Asked,
            format!("Still asking after {MAX_NUDGES} nudges: \u{ab}{question}\u{bb}"),
        );
    }
    if same_question(&question, f.last_nudge_question) {
        return stop(
            StopKind::Asked,
            format!("Asked the same thing again: \u{ab}{question}\u{bb}"),
        );
    }
    Route::Continue(nudge)
}

/// The text with its offers to send something to the user taken out: "send it here" and "send
/// you the link" are the chat answering, not a message going to someone else. A send that names
/// someone besides the user ("send it to you and the accountant") stays. Only the word itself is
/// removed, so the phrases the hard-to-undo list reads are left as written.
fn without_replies(text: &str) -> String {
    let lower = text.to_lowercase();
    let pieces: Vec<&str> = lower
        .split_inclusive(|c: char| !c.is_alphanumeric())
        .collect();
    let words: Vec<(usize, &str)> = pieces
        .iter()
        .enumerate()
        .map(|(at, p)| (at, p.trim_end_matches(|c: char| !c.is_alphanumeric())))
        .filter(|(_, w)| !w.is_empty())
        .collect();
    let mut drop = Vec::new();
    for (i, (at, w)) in words.iter().enumerate() {
        if !matches!(*w, "send" | "sends" | "sending") {
            continue;
        }
        let next = |n: usize| words.get(i + n).map_or("", |(_, w)| *w);
        let object = matches!(next(1), "it" | "that" | "them" | "this");
        // How many words on the user is named, when they are.
        let user = if matches!(next(1), "you" | "here") {
            1
        } else if object && next(2) == "here" {
            2
        } else if object && (next(2), next(3)) == ("to", "you") {
            3
        } else {
            continue;
        };
        if !matches!(
            next(user + 1),
            "and" | "or" | "plus" | "cc" | "as" | "also" | "to"
        ) {
            drop.push((*at, w.len()));
        }
    }
    pieces
        .iter()
        .enumerate()
        .map(|(at, p)| match drop.iter().find(|(d, _)| *d == at) {
            Some((_, len)) => &p[*len..],
            None => p,
        })
        .collect()
}

/// Whether the text names a permission, consent or sign-in step. Credentials themselves are on
/// the hard-to-undo list already.
fn names_owner_step(text: &str) -> bool {
    let lower = text.to_lowercase();
    const PHRASES: [&str; 6] = ["sign in", "sign-in", "signin", "log in", "log-in", "login"];
    if PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    lower.split(|c: char| !c.is_alphanumeric()).any(|w| {
        matches!(
            w,
            "allow"
                | "allowed"
                | "consent"
                | "authorize"
                | "authorise"
                | "authorization"
                | "authorisation"
        )
    })
}

/// The message a nudge sends. It comes from Helm, never the user, and approves nothing. A user on
/// the phone never got the reply that was sent back, so the next one has to stand on its own.
pub fn nudge_text(n: &Nudge, phone: Option<Phone>) -> String {
    let text = match n {
        Nudge::Default { question, default } => format!(
            "[Helm \u{b7} Run to completion] Carry on without asking. Go ahead with: \u{ab}{default}\u{bb}. \
             (You were about to ask: \u{ab}{question}\u{bb}.) Mention this choice in your final summary \
             so the user can change it, and keep it easy to undo. This approves nothing: a permission, \
             a sign-in or a credential is still the user's to give. {STOP_ONLY}"
        ),
        Nudge::BelowLimit { pct } => format!(
            "[Helm \u{b7} Run to completion] Plan usage is at {pct:.0}%, below the limit; carry on. {STOP_ONLY}"
        ),
        Nudge::UseLocal => format!(
            "[Helm \u{b7} Run to completion] Work that can run on a local model remains. Hand what can \
             run locally to local-model chats, wait for them with app_wait_for and end your turn. {STOP_ONLY}"
        ),
        Nudge::Children { .. } => format!("[Helm \u{b7} Run to completion] {} {STOP_ONLY}", n.default()),
        Nudge::Unfinished { left, next } => format!(
            "[Helm \u{b7} Run to completion] Your last turn ended with work still to do: \u{ab}{left}\u{bb}. \
             Nothing is set to do it. Carry on now, starting with: \u{ab}{next}\u{bb}. If another chat is \
             meant to do it, make sure that chat exists and has been told, and declare a wait on it with \
             app_wait_for. If it is done, or it is stuck on a blocker only the user can clear, say so and stop. This approves \
             nothing: a permission, a sign-in or a credential is still the user's to give. {STOP_ONLY}"
        ),
    };
    let unheard = match phone {
        None => return text,
        Some(Phone::Text) => "seen",
        Some(Phone::Spoken) => "heard",
    };
    format!(
        "{text} The user is on their phone and has not {unheard} your last reply: your final \
         message is all they get, so put the whole answer in it."
    )
}

const STOP_ONLY: &str = "Stop only for a real blocker, a plan limit with no local work left, or a \
failure that persists after retries, and say which in a line starting \"Stopped:\".";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pre<'a>() -> Pre<'a> {
        Pre {
            gather_only: false,
            run_mode: true,
            side_chat: false,
            phone: None,
            group: false,
            last: "The report is ready. Shall I go ahead and file it?",
            open_wait: false,
            handed_over: false,
        }
    }

    fn facts<'a>() -> Facts<'a> {
        Facts {
            bar: 0.75,
            usage: Usage::Below(40.0),
            local_working: 0,
            nudges: 0,
            last_nudge_question: "",
            last: "Phase one is in. Shall I start phase two?",
        }
    }

    fn answer(class: Class) -> Answer {
        Answer {
            class,
            question: "Start phase two?".into(),
            default: "Start phase two and keep the commits small".into(),
            reason: "the plan names phase two next".into(),
            confidence: 0.9,
        }
    }

    #[test]
    fn the_table_before_any_model() {
        type Edit = fn(&mut Pre<'static>);
        let cases: Vec<(&str, Edit, Option<Skip>)> = vec![
            ("a question in run mode goes on", |_| {}, None),
            (
                "gather only is never looked at",
                |p| p.gather_only = true,
                Some(Skip::GatherOnly),
            ),
            (
                "gather only outranks check in",
                |p| {
                    p.gather_only = true;
                    p.run_mode = false
                },
                Some(Skip::GatherOnly),
            ),
            (
                "check in mode is today's behaviour",
                |p| p.run_mode = false,
                Some(Skip::CheckIn),
            ),
            (
                "work left without a question goes on",
                |p| {
                    p.last = "Phase 3 is in. What\u{2019}s left is the review, for whoever picks up next."
                },
                None,
            ),
            (
                "work left in a handed-over chat is its parent's",
                |p| {
                    p.last = "Reported. The remaining step is the release chat's.";
                    p.handed_over = true
                },
                Some(Skip::HandedOver),
            ),
            ("a side chat", |p| p.side_chat = true, Some(Skip::SideChat)),
            ("a group chat", |p| p.group = true, Some(Skip::GroupChat)),
            (
                "a question asked from the phone goes on",
                |p| p.phone = Some(Phone::Text),
                None,
            ),
            (
                "a spoken reply that reads like a stop goes on",
                |p| p.phone = Some(Phone::Spoken),
                None,
            ),
            (
                "a spoken reply that just answers is not kept waiting",
                |p| {
                    p.phone = Some(Phone::Spoken);
                    p.last = "The kitchen lights are off."
                },
                Some(Skip::Spoken),
            ),
            (
                "a message that does not ask is looked at too",
                |p| p.last = "Two words are left; DAMSON is next.",
                None,
            ),
            (
                "a declared wait",
                |p| p.open_wait = true,
                Some(Skip::OpenWait),
            ),
            // A chat collecting the user's list asks for nothing yet.
            (
                "collecting a list",
                |p| p.last = "Noted, that is three. Still collecting your list, say go when done?",
                Some(Skip::Gathering),
            ),
            (
                "waiting for the rest",
                |p| p.last = "I have it and I'm waiting for the rest. Let me know.",
                Some(Skip::Gathering),
            ),
            (
                "the end of a list, in other words",
                |p| p.last = "Got it. Tell me when that\u{2019}s all and I'll confirm the plan.",
                Some(Skip::Gathering),
            ),
            (
                "waiting for the rest of something else",
                |p| p.last = "Waiting for the rest of the tests. Shall I start phase two?",
                None,
            ),
            (
                "collecting something else",
                |p| p.last = "I am collecting the logs now. Shall I start phase two after that?",
                None,
            ),
            (
                "go for a step is not the end of a list",
                |p| p.last = "The build is ready. Say go when you want it installed; your go?",
                None,
            ),
            (
                "a message that says why it stopped",
                |p| p.last = "I was collecting your list.\nStopped: blocker, I need a sign-in.",
                None,
            ),
            // The first matching row wins.
            (
                "check in beats the rest",
                |p| {
                    p.run_mode = false;
                    p.side_chat = true
                },
                Some(Skip::CheckIn),
            ),
        ];
        for (name, edit, want) in cases {
            let mut p = pre();
            edit(&mut p);
            assert_eq!(pre_model(&p), want, "{name}");
        }

        // What reads like a stop: a question mark or a phrase near the end, or a "Stopped:"
        // line, and nothing earlier than the last 600 characters.
        let far = format!("Should I? {}", "x".repeat(700));
        for (text, want) in [
            ("Ready?", true),
            ("Let me know when to merge.", true),
            ("I need you to sign in.", true),
            ("Working.\nStopped: blocker \u{2014} sign-in", true),
            ("I can fetch it \u{2014} say the word.", true),
            ("If you want, I\u{2019}ll pull the result.", true),
            ("Done. Everything is merged.", false),
            (far.as_str(), false),
            ("", false),
        ] {
            assert_eq!(looks_like_stop(text), want, "{text:?}");
        }
        // Giving up asks nothing, but is read as stopping short.
        assert!(reads_like_stop(
            "I don\u{2019}t have that result in this chat."
        ));
    }

    #[test]
    fn what_the_model_said_is_checked() {
        let ok = parse_answer(&json!({
            "class": "continue", "question": " Start? ", "default": "Yes", "reason": "fits",
            "confidence": 3
        }))
        .unwrap();
        assert_eq!(ok.class, Class::Continue);
        assert_eq!(ok.question, "Start?");
        assert_eq!(ok.confidence, 1.0, "confidence is clamped");
        for (word, class) in [
            ("done", Class::Done),
            ("blocker", Class::Blocker),
            ("limit", Class::Limit),
            ("failure", Class::Failure),
            ("asked_by_user", Class::AskedByUser),
            ("asked", Class::AskedByUser),
        ] {
            assert_eq!(parse_answer(&json!({"class": word})).unwrap().class, class);
        }
        // A credential the model copied into its words is not passed on.
        let leaky = parse_answer(&json!({
            "class": "continue", "question": "Use token=a1B2a1B2a1B2a1B2a1B2a1B2?", "default": "Yes"
        }))
        .unwrap();
        assert!(!leaky.question.contains("a1B2"), "{}", leaky.question);
        assert_eq!(leaky.default, "Yes");
        assert!(parse_answer(&json!({"class": "maybe"})).is_none());
        assert!(parse_answer(&json!({"verdict": "decide"})).is_none());
        assert!(parse_answer(&json!("junk")).is_none());
    }

    #[test]
    fn the_route() {
        let go = |q: &str, d: &str| {
            Route::Continue(Nudge::Default {
                question: q.into(),
                default: d.into(),
            })
        };
        let kind = |r: &Route| match r {
            Route::Stop { kind, .. } => Some(*kind),
            _ => None,
        };
        type Edit = fn(&mut Answer, &mut Facts<'static>);
        let cases: Vec<(&str, Edit, Option<StopKind>, &str)> = vec![
            ("done", |a, _| a.class = Class::Done, None, "done"),
            (
                "blocker",
                |a, _| a.class = Class::Blocker,
                Some(StopKind::Blocker),
                "stop",
            ),
            (
                "failure",
                |a, _| a.class = Class::Failure,
                Some(StopKind::Failure),
                "stop",
            ),
            (
                "asked by the user",
                |a, _| a.class = Class::AskedByUser,
                Some(StopKind::Asked),
                "stop",
            ),
            ("a confident continue carries on", |_, _| {}, None, "go"),
            (
                "below the bar lets it stop",
                |a, _| a.confidence = 0.5,
                Some(StopKind::Asked),
                "stop",
            ),
            (
                "no default lets it stop",
                |a, _| a.default.clear(),
                Some(StopKind::Asked),
                "stop",
            ),
            // The word list beats the model, wherever the hard step is written.
            (
                "a hard question",
                |a, _| a.question = "Shall I delete the old backups?".into(),
                Some(StopKind::Blocker),
                "stop",
            ),
            (
                "a hard default",
                |a, _| a.default = "Publish it now".into(),
                Some(StopKind::Blocker),
                "stop",
            ),
            // A permission or a sign-in is the user's, whatever default the model wrote.
            (
                "a permission default",
                |a, _| a.default = "Allow the tool and go on".into(),
                Some(StopKind::Blocker),
                "stop",
            ),
            (
                "a sign-in question",
                |a, _| a.question = "Shall I sign in to the shop?".into(),
                Some(StopKind::Blocker),
                "stop",
            ),
            (
                "a hard step in the last message",
                |_, f| f.last = "The build is ready to deploy. Shall I start phase two?",
                Some(StopKind::Blocker),
                "stop",
            ),
            (
                "a hard word far above the question is not read",
                |_, f| {
                    f.last = Box::leak(
                        format!("Deploy notes. {} Shall I start phase two?", "x".repeat(700))
                            .into_boxed_str(),
                    )
                },
                None,
                "go",
            ),
            // Sending something to the user is answering them, not a hard step.
            (
                "an offer to send it here",
                |a, f| {
                    a.default = "Read the other chat and send you the link".into();
                    f.last = "I can send it here with the link. Shall I start phase two?"
                },
                None,
                "reply",
            ),
            (
                "a send that names someone besides the user still is",
                |a, _| a.default = "Send it to you and the accountant".into(),
                Some(StopKind::Blocker),
                "stop",
            ),
            (
                "a forced push still reads as written",
                |a, _| a.default = "Run git push --force and send you the log".into(),
                Some(StopKind::Blocker),
                "stop",
            ),
            (
                "a hard reset too",
                |a, _| a.default = "Run git reset --hard origin/main".into(),
                Some(StopKind::Blocker),
                "stop",
            ),
            (
                "sending to someone else still is",
                |a, _| a.default = "Send it to the accountant".into(),
                Some(StopKind::Blocker),
                "stop",
            ),
            // The plan limit is checked against the facts.
            (
                "the limit, near, with no local work",
                |a, f| {
                    a.class = Class::Limit;
                    f.usage = Usage::Reached(91.0)
                },
                Some(StopKind::Limit),
                "stop",
            ),
            (
                "the limit, usage unknown",
                |a, f| {
                    a.class = Class::Limit;
                    f.usage = Usage::Unknown
                },
                Some(StopKind::Limit),
                "stop",
            ),
            (
                "the limit, but usage is low",
                |a, _| a.class = Class::Limit,
                None,
                "below",
            ),
            (
                "the limit, near, with local work left",
                |a, f| {
                    a.class = Class::Limit;
                    f.usage = Usage::Reached(91.0);
                    f.local_working = 2
                },
                None,
                "local",
            ),
            // Bounded: three, and never the same question twice.
            (
                "a fourth nudge",
                |_, f| f.nudges = 3,
                Some(StopKind::Asked),
                "stop",
            ),
            (
                "the third nudge still goes",
                |_, f| f.nudges = 2,
                None,
                "go",
            ),
            (
                "the same question as the last nudge",
                |_, f| f.last_nudge_question = "start phase two",
                Some(StopKind::Asked),
                "stop",
            ),
        ];
        for (name, edit, want_kind, shape) in cases {
            let (mut a, mut f) = (answer(Class::Continue), facts());
            edit(&mut a, &mut f);
            let got = route(&a, &f);
            assert_eq!(kind(&got), want_kind, "{name}: {got:?}");
            match (shape, &got) {
                ("done", Route::Done) | ("stop", Route::Stop { .. }) => {}
                ("go", r) => assert_eq!(
                    *r,
                    go(
                        "Start phase two?",
                        "Start phase two and keep the commits small"
                    ),
                    "{name}"
                ),
                ("below", Route::Continue(Nudge::BelowLimit { pct })) => {
                    assert_eq!(*pct, 40.0, "{name}")
                }
                ("local", Route::Continue(Nudge::UseLocal))
                | ("reply", Route::Continue(Nudge::Default { .. })) => {}
                _ => panic!("{name}: {got:?}"),
            }
        }
        // The stop says what to tell the user; a repeat names the question.
        let mut f = facts();
        f.nudges = 3;
        match route(&answer(Class::Continue), &f) {
            Route::Stop { line, .. } => {
                assert!(line.contains("Still asking after 3 nudges"), "{line}")
            }
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn a_nudge_is_plain_words_from_helm() {
        let n = Nudge::Default {
            question: "Start phase two?".into(),
            default: "Start it".into(),
        };
        let t = nudge_text(&n, None);
        assert!(nudge_text(&n, Some(Phone::Text)).contains("has not seen your last reply"));
        assert!(t.starts_with("[Helm \u{b7} Run to completion] Carry on without asking."));
        assert!(t.contains("\u{ab}Start it\u{bb}") && t.contains("\u{ab}Start phase two?\u{bb}"));
        assert!(t.contains("starting \"Stopped:\""));
        assert_eq!(normalise("Start  PHASE two?"), normalise("start phase two"));
    }
}
