//! What went wrong, in one table.
//!
//! A turn or a start that fails leaves an error text: Claude Code's, a local model server's, the
//! worker's or Helm's own. [`read`] says which [`Fault`] it is, and [`Fault::plan`] says what
//! Helm does about it: how often the same thing is tried again and after what waits, whether
//! another model may help, and how loudly the person hears of it when nothing did. Everything
//! that reacts to a failure asks here, so no two places read the same error differently.
//!
//! What Helm does about it is carried out by [`crate::recovery`].

/// What an error is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fault {
    /// The computer could not reach the service.
    Connection,
    /// The service answered with a failure of its own (overloaded, unavailable, a server error).
    Service,
    /// The local model server could not be reached, was still loading, or failed.
    LocalServer,
    /// A pay-as-you-go model was not asked, or not answered, over money: no key is saved, the
    /// monthly limit is reached, or the person's account with the service is empty.
    Paid,
    /// The service of a pay-as-you-go model answered with a failure of its own.
    PaidService,
    /// The worker or Claude Code went away in the middle of a turn.
    WorkerExit,
    /// The turn never began: the worker or Claude Code did not start, or did not take the message.
    Start,
    /// The plan's allowance is used up. Never tried again on a timer: a
    /// [`crate::seams::LimitClock`] says when it is open again.
    Limit,
    /// Claude is signed out.
    SignIn,
    /// The model has gone, or this account may not use it.
    ModelGone,
    /// The conversation does not fit the model.
    TooLong,
    /// The request itself was refused; the same one will be again.
    Refused,
    /// Nothing the table knows.
    Unknown,
}

/// How much the person needs to know once Helm has stopped trying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    /// Expected and shown elsewhere already: kept in the record, nothing raised.
    Known,
    /// The chat waits for the person.
    Normal,
    /// The chat waits for the person, and so does every other chat like it.
    High,
}

/// What Helm does about a fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The wait before each try, in milliseconds. Empty: the same thing again would not help.
    pub waits: &'static [i64],
    /// Another model may get through where this one did not.
    pub another_model: bool,
    pub weight: Weight,
    /// What the person can do about it, once Helm has stopped trying.
    pub advice: &'static str,
}

/// What a fault is read against: the thing the chat's model runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum On {
    Claude,
    /// A server on this PC: a refused connection or a server error is its own, not the internet's.
    Local,
    /// A pay-as-you-go service, asked through Helm's relay.
    Paid,
}

impl On {
    /// By the chat's stored `provider`.
    pub fn of(provider: &str) -> Self {
        if !crate::local::not_claude(provider) {
            Self::Claude
        } else if provider == crate::local::PAID_PROVIDER {
            Self::Paid
        } else {
            Self::Local
        }
    }
}

/// How the relay begins every answer that is about money, so it is read as [`Fault::Paid`].
pub const PAID_STOPPED: &str = "Pay as you go:";
/// How the end of a turn whose local model server kept failing begins.
pub(crate) const SERVER_KEPT_FAILING: &str = "The local model server kept failing for";
/// The worker's answer to a message that reached it while it was closing.
pub(crate) const WORKER_CLOSING: &str = "task is finishing";

const SEC: i64 = 1_000;
const MIN: i64 = 60 * SEC;
const SEND: &str = "Send a message when you want it to go on.";

impl Fault {
    pub const ALL: [Self; 13] = [
        Self::Connection,
        Self::Service,
        Self::LocalServer,
        Self::Paid,
        Self::PaidService,
        Self::WorkerExit,
        Self::Start,
        Self::Limit,
        Self::SignIn,
        Self::ModelGone,
        Self::TooLong,
        Self::Refused,
        Self::Unknown,
    ];

    /// The word kept in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connection => "connection",
            Self::Service => "service",
            Self::LocalServer => "local-server",
            Self::Paid => "paid",
            Self::PaidService => "paid-service",
            Self::WorkerExit => "worker-exit",
            Self::Start => "start",
            Self::Limit => "limit",
            Self::SignIn => "sign-in",
            Self::ModelGone => "model-gone",
            Self::TooLong => "too-long",
            Self::Refused => "refused",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(word: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|f| f.as_str() == word)
            .unwrap_or(Self::Unknown)
    }

    #[rustfmt::skip]
    pub fn plan(self) -> Plan {
        let plan = |waits, another_model, weight, advice| Plan { waits, another_model, weight, advice };
        use Weight::{High, Known, Normal};
        match self {
            Self::Connection => plan(&[20 * SEC, MIN, 5 * MIN], false, Normal, SEND),
            Self::Service | Self::PaidService => plan(&[2 * MIN, 5 * MIN, 15 * MIN], true, Normal, SEND),
            Self::Paid => plan(&[], false, Normal, "Raise the limit or add credit in Settings > Pay as you go."),
            Self::LocalServer => plan(
                &[30 * SEC, 2 * MIN, 5 * MIN, 15 * MIN], true, Normal,
                "Check the server in Settings > Local models, or give the chat another model.",
            ),
            Self::WorkerExit | Self::Start => plan(&[30 * SEC, 2 * MIN, 10 * MIN], false, Normal, SEND),
            Self::Limit => plan(&[], false, Known, ""),
            Self::SignIn => plan(&[], false, High, "Sign in to Claude again."),
            Self::ModelGone => plan(&[], true, Normal, "Give the chat another model."),
            Self::TooLong => plan(&[], false, Normal, "Roll the chat over: the new one carries a summary."),
            Self::Refused => plan(&[], true, Normal, SEND),
            Self::Unknown => plan(&[MIN], true, Normal, SEND),
        }
    }

    /// Helm tries again by itself, on its own timer.
    pub fn is_retried(self) -> bool {
        !self.plan().waits.is_empty()
    }

    /// What went wrong, as a sentence begins ("The connection was lost").
    pub fn says(self) -> &'static str {
        match self {
            Self::Connection => "The connection was lost",
            Self::Service => "Claude's service failed",
            Self::LocalServer => "The local model did not answer",
            Self::Paid => "The pay-as-you-go model was not asked",
            Self::PaidService => "The model's service failed",
            Self::WorkerExit => "Claude Code stopped unexpectedly",
            Self::Start => "Claude Code did not start",
            Self::Limit => "Claude's plan allowance is used up",
            Self::SignIn => "Claude is signed out",
            Self::ModelGone => "The model is not available",
            Self::TooLong => "The conversation is too long for the model",
            Self::Refused => "Claude refused the request",
            Self::Unknown => "The turn failed",
        }
    }
}

/// Which fault `error` is, for a chat that runs on `on`.
pub fn read(error: &str, on: On) -> Fault {
    let local = on == On::Local;
    // A notice Helm built keeps the raw error after its first line; the first line is the news.
    if error.starts_with(crate::outage::PLAN_LIMIT_HEAD) {
        return Fault::Limit;
    }
    let e = error.trim().to_ascii_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| e.contains(w));
    let api = e.contains("api error") || e.contains("request failed");
    let code = |codes: &[&str]| api && codes.iter().any(|c| has_number(&e, c));

    // The money, before anything else: the relay says so in words of its own.
    if on == On::Paid && e.contains(&PAID_STOPPED.to_ascii_lowercase()) {
        return Fault::Paid;
    }
    // The plan: "You've hit your session limit", "... weekly limit", "... monthly spend limit",
    // "usage limit reached". Only Claude has such a thing.
    let hit = any(&["hit your ", "reached your "]) && e.contains("limit");
    if on == On::Claude && (hit || any(&["usage limit reached", "out of extra usage"])) {
        return Fault::Limit;
    }
    if crate::model_refusal::refused_by_turn(error).is_some()
        || crate::model_refusal::refused_by_change(error).is_some()
    {
        return Fault::ModelGone;
    }
    if any(&[
        "prompt is too long",
        "input is too long",
        "exceeds the context",
        "exceed context",
        "context length exceeded",
        "maximum context length",
    ]) {
        return Fault::TooLong;
    }
    // What Helm says when it could not make a local model ready: a server or model that is not
    // there any more needs another pick; anything else may be over in a while.
    if local {
        if any(&[
            "is not set up any more",
            "is switched off in settings",
            "is serving (it serves",
            "'s list (it serves",
            "did not list its models",
        ]) {
            return Fault::ModelGone;
        }
        if any(&[
            "did not answer",
            "kept failing",
            "could not be started",
            "was not ready within",
            "can't load",
            "answered with an error",
            "local models are unloaded",
        ]) {
            return Fault::LocalServer;
        }
    }
    // A refresh that lost a race with another program is a moment's trouble; any other sign-in
    // failure is a real sign-out.
    let refresh = e.contains("failed to refresh oauth token");
    if refresh || is_sign_in(&e) {
        return match (on, refresh) {
            // No sign-in is used here: what reads like one is the way to the service failing.
            (On::Paid, _) => Fault::PaidService,
            (_, true) => Fault::Service,
            (_, false) => Fault::SignIn,
        };
    }
    if any(&[
        "claude exited unexpectedly",
        "claude code exited with code",
        "the worker stopped",
        "the worker process",
        "the worker sent a broken record",
        "ended by a kill or timeout command",
    ]) {
        return Fault::WorkerExit;
    }
    if any(&[
        "could not start the worker",
        "could not start claude code",
        "did not start within",
        "did not confirm the message",
        "did not confirm the model",
        "did not take the message",
        WORKER_CLOSING,
        "spawn e",
    ]) {
        return Fault::Start;
    }
    let server = any(&[
        "overloaded",
        "internal server error",
        "service unavailable",
        "bad gateway",
        "gateway timeout",
        "temporarily unavailable",
        "loading model",
        // Short of the plan's own words, this is the service asking for a pause.
        "rate limit",
        "rate_limit",
    ]) || code(&["429", "500", "502", "503", "504", "529"]);
    let line = any(&[
        "econnreset",
        "econnrefused",
        "enotfound",
        "etimedout",
        "eai_again",
        "enetunreach",
        "ehostunreach",
        "enetdown",
        "getaddrinfo",
        "socket hang up",
        "fetch failed",
        "network error",
        "network is unreachable",
        "connection error",
        "connection refused",
        "connection reset",
        "connection closed",
        "connection lost",
        "connection timed out",
        "unable to connect",
        "could not resolve",
        "request timed out",
        "stream idle timeout",
    ]);
    if server || line {
        return match (on, server) {
            (On::Local, _) => Fault::LocalServer,
            (On::Claude, true) => Fault::Service,
            // The relay itself is on this PC: the line it reports lost is the internet's.
            (On::Paid, _) if line => Fault::Connection,
            (On::Paid, _) => Fault::PaidService,
            (On::Claude, false) => Fault::Connection,
        };
    }
    if code(&["400", "403", "404", "413", "422"]) || e.contains("invalid_request") {
        return Fault::Refused;
    }
    Fault::Unknown
}

/// Whether the error text reads as a failed sign-in or token refresh (an expired or rejected
/// login). Text only.
pub fn is_sign_in_error(error: &str) -> bool {
    let e = error.to_ascii_lowercase();
    e.contains("failed to refresh oauth token") || is_sign_in(&e)
}

fn is_sign_in(lower: &str) -> bool {
    [
        "/login",
        "failed to authenticate",
        "oauth session expired",
        "token has expired",
        "invalid authentication credentials",
        "not logged in",
    ]
    .iter()
    .any(|w| lower.contains(w))
}

/// `code` appears in `text` as a whole number (not inside a longer one).
fn has_number(text: &str, code: &str) -> bool {
    let bytes = text.as_bytes();
    text.match_indices(code).any(|(i, _)| {
        let before = i.checked_sub(1).and_then(|j| bytes.get(j));
        let after = bytes.get(i + code.len());
        !before.is_some_and(u8::is_ascii_digit) && !after.is_some_and(u8::is_ascii_digit)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Fault as F;

    #[test]
    #[rustfmt::skip]
    fn every_error_has_one_reading() {
        // (the error, on Claude, on a local server); the pay-as-you-go readings are below.
        let rows = [
            ("You've hit your session limit · resets 1:40am (Europe/Paris)", F::Limit, F::Unknown),
            ("You've hit your 5-hour limit · resets 1am", F::Limit, F::Unknown),
            ("You've hit your monthly spend limit · raise it in settings", F::Limit, F::Unknown),
            ("Claude usage limit reached", F::Limit, F::Unknown),
            ("Plan limit reached, resets at 01:13\n\nFailed to refresh OAuth token: busy", F::Limit, F::Limit),
            ("Failed to refresh OAuth token: another process is refreshing it", F::Service, F::Service),
            ("Failed to authenticate: OAuth session expired and could not be refreshed", F::SignIn, F::SignIn),
            ("Please run /login", F::SignIn, F::SignIn),
            ("API Error: 529 {\"type\":\"overloaded_error\"}", F::Service, F::LocalServer),
            ("API Error: 503 Loading model", F::Service, F::LocalServer),
            ("API Error: 429 rate_limit_error", F::Service, F::LocalServer),
            ("API Error: Connection error.", F::Connection, F::LocalServer),
            ("fetch failed", F::Connection, F::LocalServer),
            ("connect ECONNREFUSED 127.0.0.1:8080", F::Connection, F::LocalServer),
            ("getaddrinfo ENOTFOUND api.example.com", F::Connection, F::LocalServer),
            ("API Error: Request timed out", F::Connection, F::LocalServer),
            ("API Error: 400 invalid_request_error: messages.1: bad", F::Refused, F::Refused),
            ("Prompt is too long", F::TooLong, F::TooLong),
            ("There's an issue with the selected model (claude-nova-1). It may not exist.", F::ModelGone, F::ModelGone),
            ("Model 'claude-nova-1' not found", F::ModelGone, F::ModelGone),
            ("claude exited unexpectedly (code 143)", F::WorkerExit, F::WorkerExit),
            ("The worker process was ended from outside Helm (exit code 1).", F::WorkerExit, F::WorkerExit),
            ("Claude Code was ended by a kill or timeout command in a Git Bash shell (exit code 143).", F::WorkerExit, F::WorkerExit),
            ("Helm could not start the worker: The directory name is invalid.", F::Start, F::Start),
            ("spawn ENAMETOOLONG", F::Start, F::Start),
            (crate::actor::ACK_TIMEOUT_ERROR, F::Start, F::Start),
            (crate::actor::MODEL_ACK_ERROR, F::Start, F::Start),
            ("Desk server did not answer at http://127.0.0.1:8080. Is it running?", F::Unknown, F::LocalServer),
            ("The local model server kept failing for 3 minutes.", F::Unknown, F::LocalServer),
            ("Nova can't load while Orion is answering in Notes. Send again when it finishes.", F::Unknown, F::LocalServer),
            ("Desk server is switched off in Settings > Local models.", F::Unknown, F::ModelGone),
            // A bare number is a status code only when the text says it came from the API.
            ("it took 500 steps", F::Unknown, F::Unknown),
            ("API Error: 15003 tokens", F::Unknown, F::Unknown),
            ("The task ended without completing.", F::Unknown, F::Unknown),
        ];
        for (error, claude, local) in rows {
            assert_eq!(read(error, On::Claude), claude, "{error}");
            assert_eq!(read(error, On::Local), local, "local: {error}");
            // Money aside, a pay-as-you-go service fails as Claude's does, under its own name, and
            // has no plan to use up and nobody to sign in.
            let paid = match claude {
                F::Service | F::SignIn => F::PaidService,
                F::Limit if !error.starts_with(crate::outage::PLAN_LIMIT_HEAD) => F::Unknown,
                same => same,
            };
            assert_eq!(read(error, On::Paid), paid, "paid: {error}");
        }
        for (error, paid) in [
            ("API Error: 400 Pay as you go: the monthly limit of $25 is reached.", F::Paid),
            ("Pay as you go: no OpenRouter key is saved.", F::Paid),
            ("API Error: 502 Connection error: OpenRouter could not be reached.", F::Connection),
        ] {
            assert_eq!(read(error, On::Paid), paid, "{error}");
        }
        for (provider, on) in [
            ("", On::Claude),
            ("ollama", On::Local),
            ("image", On::Local),
            ("openrouter", On::Paid),
        ] {
            assert_eq!(On::of(provider), on, "{provider}");
        }
        for f in Fault::ALL {
            assert_eq!(Fault::parse(f.as_str()), f);
            // What Helm leaves says what to do next; what is only noted says nothing.
            let p = f.plan();
            assert_eq!(p.advice.is_empty(), p.weight == Weight::Known, "{f:?}");
        }
        assert!(!F::Limit.is_retried(), "a limit waits for its clock, never a timer");
    }
}
