//! Speech-to-text: an OpenAI-compatible transcription server (Whisper on the PC), used by the
//! Telegram bot for voice notes and by the voice line for the phone's recordings.
//!
//! [`Stt`] sends the recording as a hand-built `multipart/form-data` body (`file`, `model`,
//! `language`, `response_format=text`; no auth) from the blocking pool, with a short connect timeout
//! and the configured time to answer, and reads at most 1 MB back. Anything but a transcript comes
//! back as [`SttError`]: a reason in plain words plus its [`SttFailure`] kind, so the caller can
//! tell passing trouble — which [`retry_transcribing`] tries once more — from a real failure.
//! [`spawn_health`] probes the server's own `/health` now and then, so a failure can say since when
//! the server has been down. One missed probe run is trouble on the hub's path to the server rather
//! than in the server itself: from the hub's probe alone an outage opens only once several runs in a
//! row have failed over at least nine minutes (see [`OUTAGE_PROBES`] and [`OUTAGE_SPAN_MS`]). The
//! machine that hosts the server can also say so itself: it sends a heartbeat about a minute apart
//! saying whether its own health check answers, and while one of those is fresh it outranks the
//! hub's probes in both directions — see [`SttHealth::note_beat`] and [`BEAT_FRESH_MS`].

use crate::telegram::cut;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A voice step's result; the error is a reason in plain words for the user.
pub type VoiceFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// A transcription's result; the error carries its kind as well as its plain words.
pub type SttFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, SttError>> + Send + 'a>>;

/// How long a connection may take to open.
pub const STT_CONNECT: Duration = Duration::from_secs(5);
/// How long the speech-to-text server may take to answer by default. It splits long recordings
/// into pieces and can take minutes on an hour of audio.
pub const STT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// A failed call whose failure looks passing is tried once more after this.
pub const STT_RETRY_AFTER: Duration = Duration::from_secs(3);
/// How often the speech server's own `/health` is probed.
pub const HEALTH_PROBE: Duration = Duration::from_secs(60);
/// How long one health probe may take.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
/// A failing health probe is confirmed with one more after this before it counts as a failed probe
/// run at all: the probe path (hub to PC) drops a single request now and then while the server is
/// fine, and one missed probe must not raise an alarm. Even a confirmed failed run has to repeat,
/// over far longer than the retry gap, before it opens an outage without a fresh heartbeat from the
/// machine that hosts the server (see [`OUTAGE_PROBES`] and [`OUTAGE_SPAN_MS`]).
pub const HEALTH_RETRY_AFTER: Duration = Duration::from_secs(10);
/// A real outage the hub decides on its own is failing to reach `/health` on this many confirmed
/// probe runs in a row: the hub's own path to the server drops requests in bursts while the server
/// is fine, and one or two bad runs on that path are not evidence the server is down.
pub const OUTAGE_PROBES: u32 = 3;
/// ...and those failing runs must span at least this long without a fresh heartbeat in between —
/// nine minutes of trouble seen by probe rounds that actually ran on time — before the hub's probe
/// alone opens an outage. A machine whose server was briefly unreachable, or a hub that was itself
/// too busy to probe, is not an outage.
pub const OUTAGE_SPAN_MS: i64 = 540_000;
/// How long a heartbeat from the machine that hosts the speech server counts as current: the last
/// one has to be younger than this for it to outrank the hub's own probes. Long enough to ride out
/// several minutes in which nothing at all arrives from that machine — its line dropping, a restart,
/// a network path bouncing — without reading that as silence.
pub const BEAT_FRESH_MS: i64 = 540_000;

/// What kind of failure the speech-to-text server gave, so the caller can tell one that is worth
/// trying again from one that is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SttFailure {
    /// The connection would not open (or the name would not resolve) in time.
    ConnectTimeout,
    /// Nothing answered on that address.
    Refused,
    /// The server answered, but with that HTTP status.
    Status(u16),
    /// The connection was open but no answer came in time.
    ReadTimeout,
    /// The server answered well, with no words in it: it heard nothing.
    NoText,
    /// Anything else.
    Other,
}

impl SttFailure {
    /// Whether trying once more right away has a real chance: a server that is restarting or
    /// briefly refusing answers the second time; a model that is not loaded or a call that simply
    /// ran out of time does not.
    pub fn is_transient(self) -> bool {
        matches!(
            self,
            SttFailure::ConnectTimeout
                | SttFailure::Refused
                | SttFailure::Status(502)
                | SttFailure::Status(503)
        )
    }
}

/// A transcription failure: the reason in plain words, with its kind attached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SttError {
    pub kind: SttFailure,
    pub why: String,
}

impl fmt::Display for SttError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.why.fmt(f)
    }
}

impl SttError {
    /// A failure whose kind is not known.
    pub fn plain(why: impl Into<String>) -> Self {
        SttError {
            kind: SttFailure::Other,
            why: why.into(),
        }
    }
}

/// One machine's latest word on the speech server's health: when that word arrived (a heartbeat is
/// always stamped with the moment it was processed, never its send time), whether the machine's own
/// loopback health check answers, and — for a down beat — why, in plain words.
#[derive(Debug)]
struct Beat {
    at_ms: i64,
    up: bool,
    detail: Option<String>,
}

/// What the fresh heartbeats say about the server, if they say anything.
enum Verdict {
    Up,
    Down { since: i64, detail: Option<String> },
}

/// What a down heartbeat says when the machine did not give a reason of its own.
const BEAT_DOWN_TEXT: &str =
    "the machine that runs it says it does not answer its own health check";

/// The speech-to-text server's health: when it last answered `/health`, and when it last stopped
/// answering. The failed side matters too: the hub keeps the recording notes that failed while the
/// server was down, and tells the person's PC about a standing outage. The machine hosting the
/// server can outvote the hub's own probes in both directions with its heartbeats ([`SttHealth::note_beat`]).
#[derive(Debug, Default)]
pub struct SttHealth {
    /// `0`: never seen answering.
    last_ok_ms: AtomicI64,
    /// `0`: not currently seen down. The first failure of a run of them.
    down_since_ms: AtomicI64,
    /// Why the current run of failures looks the way it does, in plain words.
    down_detail: std::sync::Mutex<Option<String>>,
    /// The current run of failed probe rounds: when the first one failed (`0`: no run), and how
    /// many there have been. A success resets it; it decides when a run becomes an outage.
    fail_run: std::sync::Mutex<(i64, u32)>,
    /// The latest heartbeat of each machine that hosts the server, by client id. A heartbeat older
    /// than [`BEAT_FRESH_MS`] counts as nothing.
    beats: std::sync::Mutex<std::collections::HashMap<i64, Beat>>,
}

impl SttHealth {
    pub fn note_ok(&self, at_ms: i64) {
        self.last_ok_ms.store(at_ms.max(1), Ordering::Relaxed);
        if let Ok(mut r) = self.fail_run.lock() {
            *r = (0, 0);
        }
        // A machine whose own health check does not answer outranks a probe that got through: the
        // hub reaching the server from outside says nothing while the host itself cannot reach it.
        if matches!(self.verdict(at_ms), Some(Verdict::Down { .. })) {
            return;
        }
        self.down_since_ms.store(0, Ordering::Relaxed);
        if let Ok(mut d) = self.down_detail.lock() {
            *d = None;
        }
    }

    /// A confirmed failed probe round: it counts toward an outage. While a heartbeat from a hosting
    /// machine is fresh that heartbeat decides instead, this answers `false` and leaves the beat's
    /// reason standing; only when the probes decide does `detail` become the newest reason. Without one, the outage opens only once [`OUTAGE_PROBES`] rounds in a
    /// row have failed and they span at least [`OUTAGE_SPAN_MS`], starting at the run's first
    /// failure or — if heartbeats went stale mid-run — at the newest of them. Returns whether this
    /// very call opened one (later failures inside an open outage answer `false`).
    pub fn note_failed(&self, at_ms: i64, detail: &str) -> bool {
        let (first, count) = {
            let mut run = self.fail_run.lock().unwrap_or_else(|e| e.into_inner());
            if run.0 == 0 {
                run.0 = at_ms.max(1);
            }
            run.1 += 1;
            (run.0, run.1)
        };
        if self.verdict(at_ms).is_some() {
            // A fresh heartbeat already decides whether the server is up or down; a probe miss on
            // the hub's own path cannot overrule it — and must not replace the machine's own words.
            return false;
        }
        if let Ok(mut d) = self.down_detail.lock() {
            *d = Some(detail.to_owned());
        }
        if count >= OUTAGE_PROBES && at_ms - first >= OUTAGE_SPAN_MS {
            // Stale heartbeats mark when contact was last had: an outage that opens after them
            // starts no earlier than the newest one.
            let beats = self.beats.lock().unwrap_or_else(|e| e.into_inner());
            let start = beats
                .values()
                .map(|beat| beat.at_ms)
                .max()
                .map_or(first, |newest| first.max(newest));
            drop(beats);
            // note_down keeps an already-open outage's start, so only the run that opens one
            // answers true.
            let was_open = self.down_since_ms.load(Ordering::Relaxed) != 0;
            self.note_down(start, detail);
            return !was_open;
        }
        false
    }

    /// A heartbeat from a machine that hosts the speech server: whether its own loopback health
    /// check answers, `detail` being the machine's reason in plain words when it says down. The
    /// beat is stamped with `at_ms`, the moment it was processed — beats held up in a late batch
    /// count from when they are read, not from when they were sent. It replaces that machine's
    /// previous beat (beats older than an hour are dropped), and the newest beat of every machine
    /// then decides: any fresh up beat says up (an open outage closes), else any fresh down beat
    /// says down (an outage opens at once, at the earliest such beat), else this changes nothing.
    /// Returns whether this very call opened an outage.
    pub fn note_beat(&self, client: i64, at_ms: i64, up: bool, detail: Option<&str>) -> bool {
        {
            let mut beats = self.beats.lock().unwrap_or_else(|e| e.into_inner());
            beats.insert(
                client,
                Beat {
                    at_ms: at_ms.max(1),
                    up,
                    detail: detail.map(str::to_owned),
                },
            );
            beats.retain(|_, beat| at_ms - beat.at_ms < 3_600_000);
        }
        match self.verdict(at_ms) {
            Some(Verdict::Up) => {
                // The host itself says the server answers: that outranks the hub's probes, and an
                // open outage — whichever way it opened — is over. What the probes saw (the run of
                // misses, the last good answer) stays as the probe state it was.
                self.down_since_ms.store(0, Ordering::Relaxed);
                if let Ok(mut d) = self.down_detail.lock() {
                    *d = None;
                }
                false
            }
            Some(Verdict::Down { since, detail }) => {
                let was_open = self.down_since_ms.load(Ordering::Relaxed) != 0;
                self.note_down(since, detail.as_deref().unwrap_or(BEAT_DOWN_TEXT));
                !was_open
            }
            None => false,
        }
    }

    /// Whether this machine has sent a heartbeat the hub still remembers. The line that logs a
    /// machine's first beat uses it: an up beat otherwise says nothing, so a working heartbeat
    /// and a missing one look the same in the log.
    pub fn has_beat_from(&self, client: i64) -> bool {
        let beats = self.beats.lock().unwrap_or_else(|e| e.into_inner());
        beats.contains_key(&client)
    }

    /// Whether any hosting machine's heartbeat is still fresh: the hub's probe misses are then only
    /// a hint about its own path. For log lines; the deciding path is [`SttHealth::note_beat`].
    pub fn beat_fresh(&self, now_ms: i64) -> bool {
        let beats = self.beats.lock().unwrap_or_else(|e| e.into_inner());
        beats
            .values()
            .any(|beat| now_ms - beat.at_ms < BEAT_FRESH_MS)
    }

    /// The hub itself was too busy to run its health check on time: a probe round started long after
    /// the last one leaves a stretch where nothing was measured, and an unmeasured stretch is not
    /// evidence of anything. That gap does not count toward an outage: a running run of misses keeps
    /// its count but starts its span again from here, so only probe rounds that actually ran on time
    /// add to the trouble's length.
    fn note_unmeasured_gap(&self, at_ms: i64) {
        if let Ok(mut run) = self.fail_run.lock() {
            if run.0 != 0 {
                run.0 = at_ms.max(1);
            }
        }
    }

    /// What the heartbeats younger than [`BEAT_FRESH_MS`] say: any up beat wins outright; else the
    /// earliest down beat names when that trouble began and the newest one gives the reason; with
    /// nothing fresh, `None`.
    fn verdict(&self, now_ms: i64) -> Option<Verdict> {
        let beats = self.beats.lock().unwrap_or_else(|e| e.into_inner());
        let mut earliest_down = i64::MAX;
        let mut newest_detail: Option<&str> = None;
        let mut newest_down_at = 0;
        for beat in beats.values() {
            if now_ms - beat.at_ms >= BEAT_FRESH_MS {
                continue;
            }
            if beat.up {
                return Some(Verdict::Up);
            }
            earliest_down = earliest_down.min(beat.at_ms);
            if beat.at_ms >= newest_down_at {
                newest_down_at = beat.at_ms;
                newest_detail = beat.detail.as_deref();
            }
        }
        if earliest_down == i64::MAX {
            return None;
        }
        Some(Verdict::Down {
            since: earliest_down,
            detail: newest_detail.map(str::to_owned),
        })
    }

    /// A health probe failed: the first failure of a run opens the outage at `at_ms`.
    pub fn note_down(&self, at_ms: i64, detail: &str) {
        self.down_since_ms
            .compare_exchange(0, at_ms.max(1), Ordering::Relaxed, Ordering::Relaxed)
            .ok();
        if let Ok(mut d) = self.down_detail.lock() {
            *d = Some(detail.to_owned());
        }
    }

    pub fn last_ok_ms(&self) -> Option<i64> {
        match self.last_ok_ms.load(Ordering::Relaxed) {
            0 => None,
            ms => Some(ms),
        }
    }

    pub fn is_down(&self) -> bool {
        self.down_since_ms.load(Ordering::Relaxed) != 0
    }

    /// When the current outage began, if one is running.
    pub fn down_since_ms(&self) -> Option<i64> {
        match self.down_since_ms.load(Ordering::Relaxed) {
            0 => None,
            ms => Some(ms),
        }
    }

    pub fn down_detail(&self) -> Option<String> {
        self.down_detail.lock().ok().and_then(|d| d.clone())
    }

    /// "unreachable since HH:MM" when the last good health answer is older than one probe; the
    /// server is reachable, or not heard of, when it is `None`. The clock is the person's wall
    /// clock (the container's `TZ`), the same one searches use.
    pub fn since_text(&self, now_ms: i64) -> Option<String> {
        let ok = self.last_ok_ms()?;
        if now_ms - ok < HEALTH_PROBE.as_millis() as i64 {
            return None;
        }
        Some(format!("unreachable since {}", clock_text(ok)))
    }
}

/// An instant as the person's wall clock, "HH:MM" (the container's `TZ`; only UTC and the house
/// zone are known, anything else reads as UTC).
pub fn clock_text(ms: i64) -> String {
    let off = crate::rank::utc_offset_minutes(&std::env::var("TZ").unwrap_or_default(), ms);
    let t = ms + i64::from(off) * 60_000;
    let (hh, mm) = ((t / 3_600_000).rem_euclid(24), (t / 60_000).rem_euclid(60));
    format!("{hh:02}:{mm:02}")
}

/// What a bridge does when the speech server's health says something changed: retry what it held
/// during the outage, and finish off what has waited too long to be worth holding.
pub trait SttHealed: Send + Sync {
    /// The server answers `/health` again (or the hour is up): retry the notes still under the
    /// hour and end the ones past it.
    fn stt_back(&self, at: i64);
    /// End what has been held past its hour. The watch calls it on every look.
    fn stt_expire(&self, _at: i64) {}
    /// The server looks fine but a note may still be held (a transcription failed between two
    /// probes): try again the ones that have waited a while since their last try.
    fn stt_retry_stale(&self, _at: i64) {}
}

/// Whether an HTTP answer from the health address means the server is up. A server with no
/// `/health` route answers 404 (or 405 to a GET): it was reached, which is all that is left to
/// ask of it, so it counts as up.
fn health_answer_ok(status: u16) -> bool {
    status < 400 || matches!(status, 404 | 405)
}

/// The server's own health address: the scheme and host of the transcriptions endpoint, with
/// `/health` on it.
pub fn health_url(stt_url: &str) -> Option<String> {
    let scheme = stt_url.find("://")?;
    let host = stt_url[scheme + 3..]
        .split('/')
        .next()
        .filter(|h| !h.is_empty())?;
    Some(format!("{}://{}/health", &stt_url[..scheme], host))
}

/// The port [`health_url`] lands on: the one spelled out in the address, else 80 for http and 443
/// for https. It names no host or login on purpose — a machine that hosts the server itself can
/// check `127.0.0.1` on this port without being told where the hub reaches it.
pub fn health_port(stt_url: &str) -> Option<u16> {
    let scheme_sep = stt_url.find("://")?;
    let authority = stt_url[scheme_sep + 3..].split('/').next()?;
    if authority.is_empty() {
        return None;
    }
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if let Some((_, p)) = hostport.rsplit_once(':') {
        // A spelled-out port is all digits; a bare bracketed address's last colon is not.
        if !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()) {
            return p.parse().ok();
        }
    }
    match &stt_url[..scheme_sep] {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

/// Probe the speech server's `/health` every [`HEALTH_PROBE`] and keep the last answer in
/// `health`. Call it from inside the tokio runtime; the bridges hold the same handle. The hub can
/// itself be too busy to run this loop on time; a round that starts minutes after the last one (by
/// the monotonic clock, so a wall clock correction reads the same way) reports that gap to
/// [`SttHealth`] instead of letting it count toward an outage — nothing was measured across it.
pub fn spawn_health(stt_url: &str, health: Arc<SttHealth>) {
    let Some(url) = health_url(stt_url) else {
        eprintln!("stt: the speech server's health address is not known from {stt_url}");
        return;
    };
    let (h, agent) = (health, agent_with(HEALTH_TIMEOUT));
    tokio::spawn(async move {
        let mut was_ok = true;
        // Failed probe rounds counted in the current run, for the log line only: SttHealth keeps
        // its own count that decides the outage.
        let mut misses: u32 = 0;
        // When the previous round started (monotonic): a round starting far beyond the probe period
        // after the last means the hub was stalled, not that anything answered late.
        let mut prev_start: Option<Instant> = None;
        loop {
            let started = Instant::now();
            if prev_start.is_some_and(|p| p.elapsed() > HEALTH_PROBE * 3) {
                h.note_unmeasured_gap(crate::telegram::now_ms());
                eprintln!(
                    "stt: the hub was too busy to run its health check on time; that gap is not counted toward an outage"
                );
            }
            prev_start = Some(started);
            let probe = || {
                let agent = agent.clone();
                let url = url.clone();
                blocking_typed(
                    move || match agent.get(&url).call() {
                        Ok(r) => Ok(r.status().as_u16()),
                        Err(e) => Err(stt_failed(e, 1)),
                    },
                    SttError::plain,
                )
            };
            let (answer, missed_once) = probe_health(probe, HEALTH_RETRY_AFTER).await;
            let ok = matches!(answer, Ok(s) if health_answer_ok(s));
            if ok {
                h.note_ok(crate::telegram::now_ms());
                misses = 0;
                if !was_ok {
                    eprintln!("stt: the speech server answers /health again");
                } else if missed_once {
                    eprintln!("stt: one /health probe missed but the confirming one answered");
                }
            } else {
                let now = crate::telegram::now_ms();
                let detail = match answer {
                    Ok(s) => format!("its health address answered HTTP {s}"),
                    Err(e) => match e.kind {
                        SttFailure::ReadTimeout => {
                            "its health address does not answer in time".into()
                        }
                        _ => "its health address does not answer".to_owned(),
                    },
                };
                misses += 1;
                // This round itself ran late: nothing it measured spans the stall, so as in the
                // check above it starts the counted stretch afresh instead of lengthening it.
                if started.elapsed() > HEALTH_PROBE * 3 {
                    h.note_unmeasured_gap(now);
                }
                // One failed run is not an outage yet: the hub's path to the server drops
                // requests in bursts while the server itself is fine.
                if h.note_failed(now, &detail) {
                    eprintln!(
                        "stt: the speech server's /health did not answer for {misses} probes; outage opened"
                    );
                } else if h.beat_fresh(now) {
                    // The host itself says the server answers: this miss is about the hub's path,
                    // not the server, and only the first of a run gets its own line.
                    if misses == 1 {
                        eprintln!(
                            "stt: /health missed but the PC that runs the server says it is up; a path hint only"
                        );
                    }
                } else if !h.is_down() {
                    eprintln!("stt: /health missed {misses} probe(s) in a row; not an outage yet");
                }
            }
            was_ok = ok;
            tokio::time::sleep(HEALTH_PROBE).await;
        }
    });
}

/// One health probe run, confirmed if it fails: a second probe goes out after `retry_after` and
/// only the second answer counts as the server's state. A lone miss on the probe path is a blip,
/// not an outage. `Ok` answer, and whether the first probe missed (the blip, worth a log line).
pub(crate) async fn probe_health<F, Fut>(mut probe: F, retry_after: Duration) -> (Fut::Output, bool)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<u16, SttError>>,
{
    let first = probe().await;
    if matches!(first, Ok(s) if health_answer_ok(s)) {
        return (first, false);
    }
    tokio::time::sleep(retry_after).await;
    (probe().await, true)
}

/// The OpenAI-compatible speech-to-text server recordings go to.
#[derive(Debug, Clone, PartialEq)]
pub struct SttConfig {
    /// The transcriptions endpoint, e.g. `http://<host>:<port>/v1/audio/transcriptions`.
    pub url: String,
    pub model: String,
    pub language: String,
    /// How long one transcription may take.
    pub timeout: Duration,
}

/// Turning a recording into text. The real one is [`Stt`]; tests use a fake.
pub trait Transcribe: Send + Sync {
    /// The transcript of `audio`, uploaded as the file `name` of type `mime`.
    fn transcribe<'a>(
        &'a self,
        audio: Vec<u8>,
        name: &'a str,
        mime: &'a str,
    ) -> SttFuture<'a, String>;
    /// [`Transcribe::transcribe`] for someone who waits for the words: the call itself ends after
    /// `limit` (or the server's own time to answer, when that is shorter), so one nobody waits for
    /// any more does not run on. A transcriber with no clock of its own ignores the limit.
    fn transcribe_within<'a>(
        &'a self,
        audio: Vec<u8>,
        name: &'a str,
        mime: &'a str,
        _limit: Duration,
    ) -> SttFuture<'a, String> {
        self.transcribe(audio, name, mime)
    }
    /// The transcript with the server's detailed answer beside it (OpenAI's `verbose_json`: the
    /// time of each word, or of each sentence), or `None` from a server that gives no times.
    fn transcribe_timed<'a>(
        &'a self,
        audio: Vec<u8>,
        name: &'a str,
        mime: &'a str,
    ) -> SttFuture<'a, (String, Option<serde_json::Value>)> {
        Box::pin(async move { Ok((self.transcribe(audio, name, mime).await?, None)) })
    }
    /// Where the calls go, for the log line. `""` when there is no real server.
    fn endpoint(&self) -> &str {
        ""
    }
}

/// One transcription, tried once more after `retry_after` (normally [`STT_RETRY_AFTER`]) when the
/// first try failed the way a restarting or briefly busy server fails. Each attempt is logged with
/// its address, kind and how long it took.
pub async fn retry_transcribing<T, Fut>(
    endpoint: &str,
    retry_after: Duration,
    mut attempt: impl FnMut() -> Fut,
) -> Result<T, SttError>
where
    Fut: Future<Output = Result<T, SttError>>,
{
    let first = log_attempt(endpoint, 1, &mut attempt).await;
    if let Err(e) = &first {
        if e.kind.is_transient() {
            tokio::time::sleep(retry_after).await;
            return log_attempt(endpoint, 2, &mut attempt).await;
        }
    }
    first
}

async fn log_attempt<T, Fut>(
    endpoint: &str,
    n: u8,
    attempt: &mut impl FnMut() -> Fut,
) -> Result<T, SttError>
where
    Fut: Future<Output = Result<T, SttError>>,
{
    let started = Instant::now();
    let r = attempt().await;
    let took = started.elapsed().as_millis();
    // The moment the attempt ended, as a wall clock; the container logs are otherwise bare.
    let ms = crate::telegram::now_ms();
    let at = format!(
        "{:02}:{:02}:{:02}",
        ms / 3_600_000 % 24,
        ms / 60_000 % 60,
        ms / 1000 % 60
    );
    // The address may carry a key in its query or a login before the host: log the host only.
    let endpoint = log_host(endpoint);
    match &r {
        Ok(_) => eprintln!("stt {at}: {endpoint} answered in {took} ms (try {n})"),
        Err(e) => eprintln!(
            "stt {at}: {endpoint} failed in {took} ms (try {n}): {:?} — {}",
            e.kind, e.why
        ),
    }
    r
}

/// `host:port` of an address, with no scheme, login, path or query: what is safe to log.
fn log_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
        .to_owned()
}

/// The speech-to-text server over HTTP.
pub struct Stt {
    cfg: SttConfig,
    /// With the server's own, longer timeout.
    agent: ureq::Agent,
    /// Sent on every request, e.g. `X-Priority: interactive` so a spoken word is taken ahead of
    /// queued bulk work at a server that understands it.
    headers: Vec<(&'static str, String)>,
}

impl Stt {
    pub fn new(cfg: &SttConfig) -> Self {
        Stt {
            cfg: cfg.clone(),
            agent: agent_with(cfg.timeout),
            headers: Vec::new(),
        }
    }

    /// A copy that sends these extra headers on every request.
    pub fn with_headers(mut self, headers: &[(&'static str, &str)]) -> Self {
        self.headers = headers.iter().map(|(k, v)| (*k, (*v).to_owned())).collect();
        self
    }

    pub fn url(&self) -> &str {
        &self.cfg.url
    }
}

/// An HTTP agent that answers an error status as a response and gives up after `timeout`.
pub(crate) fn agent_with(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(STT_CONNECT))
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

/// Run a blocking HTTP exchange on the blocking pool.
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| Err(format!("the call did not finish: {e}")))
}

/// [`blocking`] for a typed error: a join failure becomes one too.
async fn blocking_typed<T: Send + 'static, E: Send + 'static>(
    f: impl FnOnce() -> Result<T, E> + Send + 'static,
    on_join: impl FnOnce(String) -> E + Send + 'static,
) -> Result<T, E> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| Err(on_join(format!("the call did not finish: {e}"))))
}

/// A `multipart/form-data` body: the file part, then the plain fields.
fn multipart(boundary: &str, file: (&str, &str, &[u8]), fields: &[(&str, &str)]) -> Vec<u8> {
    let (name, mime, bytes) = file;
    let name = name.replace(['"', '\\', '\r', '\n'], "_");
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
         Content-Type: {mime}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    for (k, v) in fields {
        body.extend_from_slice(
            format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}")
                .as_bytes(),
        );
    }
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// Why the speech-to-text call went wrong, with its kind: out of time is said as such, and a
/// refused or unreachable address gets the kind that is worth trying again.
fn stt_failed(e: ureq::Error, minutes: u64) -> SttError {
    let unit = if minutes == 1 { "minute" } else { "minutes" };
    match e {
        ureq::Error::Timeout(ureq::Timeout::Connect | ureq::Timeout::Resolve) => SttError {
            kind: SttFailure::ConnectTimeout,
            why: format!("the speech-to-text server could not be reached: {e}"),
        },
        ureq::Error::Timeout(_) => SttError {
            kind: SttFailure::ReadTimeout,
            why: format!("the speech-to-text server did not finish within {minutes} {unit}"),
        },
        ureq::Error::Io(ref io) if io.kind() == std::io::ErrorKind::ConnectionRefused => SttError {
            kind: SttFailure::Refused,
            why: format!("the speech-to-text server could not be reached: {e}"),
        },
        ureq::Error::ConnectionFailed => SttError {
            kind: SttFailure::Refused,
            why: format!("the speech-to-text server could not be reached: {e}"),
        },
        e => SttError {
            kind: SttFailure::Other,
            why: format!("the speech-to-text server could not be reached: {e}"),
        },
    }
}

/// The speech-to-text server's answer as a transcript, or why it is not one. The transcript is
/// passed on as the server wrote it, with any markers it puts in (a gap it skipped, a cut).
fn stt_reply(status: u16, body: &str) -> Result<String, SttError> {
    let body = body.trim();
    let server = "the speech-to-text server";
    if status != 200 {
        return Err(SttError {
            kind: SttFailure::Status(status),
            why: match body {
                "" => format!("{server} answered HTTP {status}"),
                b => format!("{server} answered HTTP {status}: {}", cut(b, 300)),
            },
        });
    }
    if body.starts_with('{') {
        if body.contains("\"error\"") {
            return Err(SttError::plain(format!(
                "{server} reported an error: {}",
                cut(body, 300)
            )));
        }
        // A server that ignored `response_format=text` answers JSON with the text in it.
        if let Some(t) = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v.get("text")?.as_str().map(str::to_owned))
        {
            return Ok(t.trim().to_owned());
        }
    }
    match body {
        "" => Err(SttError {
            kind: SttFailure::NoText,
            why: format!("{server} returned no text"),
        }),
        b => Ok(b.to_owned()),
    }
}

impl Stt {
    /// One request to the server, with these fields beside the model, the language and the file.
    /// It may take `limit` in all, never more than the configured time. Answers its status and its
    /// body.
    fn ask(
        &self,
        audio: &[u8],
        name: &str,
        mime: &str,
        fields: &[(&str, &str)],
        limit: Duration,
    ) -> SttFuture<'static, (u16, String)> {
        let boundary = format!("helm-hub-{}", uuid::Uuid::new_v4().simple());
        let mut all = vec![
            ("model", self.cfg.model.as_str()),
            ("language", self.cfg.language.as_str()),
        ];
        all.extend_from_slice(fields);
        let body = multipart(&boundary, (name, mime, audio), &all);
        let (agent, url, headers) = (
            self.agent.clone(),
            self.cfg.url.clone(),
            self.headers.clone(),
        );
        let limit = limit.min(self.cfg.timeout);
        let minutes = limit.as_secs().div_ceil(60);
        Box::pin(blocking_typed(
            move || {
                let mut req = agent
                    .post(&url)
                    .config()
                    .timeout_global(Some(limit))
                    .build()
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary={boundary}"),
                    );
                for (k, v) in &headers {
                    req = req.header(*k, v.as_str());
                }
                let mut resp = req.send(&body[..]).map_err(|e| stt_failed(e, minutes))?;
                let status = resp.status().as_u16();
                let text = resp
                    .body_mut()
                    .with_config()
                    .limit(1024 * 1024)
                    .lossy_utf8(true)
                    .read_to_string()
                    .map_err(|e| match e {
                        e @ ureq::Error::Timeout(_) => stt_failed(e, minutes),
                        e => SttError::plain(format!(
                            "the speech-to-text server's answer was unreadable: {e}"
                        )),
                    })?;
                Ok((status, text))
            },
            SttError::plain,
        ))
    }
}

impl Transcribe for Stt {
    fn transcribe<'a>(
        &'a self,
        audio: Vec<u8>,
        name: &'a str,
        mime: &'a str,
    ) -> SttFuture<'a, String> {
        self.transcribe_within(audio, name, mime, self.cfg.timeout)
    }

    fn transcribe_within<'a>(
        &'a self,
        audio: Vec<u8>,
        name: &'a str,
        mime: &'a str,
        limit: Duration,
    ) -> SttFuture<'a, String> {
        let asked = self.ask(&audio, name, mime, &[("response_format", "text")], limit);
        Box::pin(async move {
            let (status, body) = asked.await?;
            stt_reply(status, &body)
        })
    }

    fn transcribe_timed<'a>(
        &'a self,
        audio: Vec<u8>,
        name: &'a str,
        mime: &'a str,
    ) -> SttFuture<'a, (String, Option<serde_json::Value>)> {
        let asked = self.ask(
            &audio,
            name,
            mime,
            &[
                ("response_format", "verbose_json"),
                ("timestamp_granularities[]", "word"),
                ("timestamp_granularities[]", "segment"),
            ],
            self.cfg.timeout,
        );
        Box::pin(async move {
            let (status, body) = asked.await?;
            // A server that does not know the detailed answer is asked for the plain one.
            if (400..500).contains(&status) {
                return Ok((self.transcribe(audio, name, mime).await?, None));
            }
            let text = stt_reply(status, &body)?;
            let details = serde_json::from_str(&body).ok();
            Ok((text, details.filter(serde_json::Value::is_object)))
        })
    }

    fn endpoint(&self) -> &str {
        &self.cfg.url
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct Counting {
        tries: AtomicUsize,
        fail: Option<SttFailure>,
    }

    impl Transcribe for Counting {
        fn transcribe<'a>(
            &'a self,
            _audio: Vec<u8>,
            _name: &'a str,
            _mime: &'a str,
        ) -> SttFuture<'a, String> {
            let n = self.tries.fetch_add(1, Ordering::SeqCst);
            match self.fail {
                Some(kind) => Box::pin(async move {
                    Err(SttError {
                        kind,
                        why: format!("try {}", n + 1),
                    })
                }),
                None => Box::pin(async move { Ok("words".to_owned()) }),
            }
        }
    }

    #[tokio::test]
    async fn passing_trouble_is_retried_once_other_failures_are_not() {
        // (kind of the first failure, attempts a caller should see)
        for (kind, tries) in [
            (SttFailure::ConnectTimeout, 2),
            (SttFailure::Refused, 2),
            (SttFailure::Status(502), 2),
            (SttFailure::Status(503), 2),
            (SttFailure::Status(500), 1),
            (SttFailure::ReadTimeout, 1),
            (SttFailure::Other, 1),
        ] {
            let c = Counting {
                tries: AtomicUsize::new(0),
                fail: Some(kind),
            };
            let r = retry_transcribing(
                "http://speech/v1/audio/transcriptions",
                Duration::from_millis(1),
                || c.transcribe(vec![1], "a.ogg", "audio/ogg"),
            )
            .await;
            assert_eq!(r.unwrap_err().why, format!("try {tries}"), "{kind:?}");
            assert_eq!(
                c.tries.load(Ordering::SeqCst),
                tries,
                "{kind:?} retried wrong"
            );
        }
        // A first try that answers never costs a second one.
        let c = Counting {
            tries: AtomicUsize::new(0),
            fail: None,
        };
        let r = retry_transcribing("http://speech", Duration::from_millis(1), || {
            c.transcribe(vec![1], "a.ogg", "audio/ogg")
        })
        .await;
        assert_eq!(r.as_deref(), Ok("words"));
        assert_eq!(c.tries.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn ureq_failures_get_the_kind_that_fits() {
        let minutes = 10;
        let refused = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "nope");
        let cases = [
            (
                ureq::Error::Timeout(ureq::Timeout::Connect),
                SttFailure::ConnectTimeout,
            ),
            (
                ureq::Error::Timeout(ureq::Timeout::Resolve),
                SttFailure::ConnectTimeout,
            ),
            (
                ureq::Error::Timeout(ureq::Timeout::RecvResponse),
                SttFailure::ReadTimeout,
            ),
            (
                ureq::Error::Timeout(ureq::Timeout::Global),
                SttFailure::ReadTimeout,
            ),
            (ureq::Error::Io(refused), SttFailure::Refused),
            (ureq::Error::ConnectionFailed, SttFailure::Refused),
            (ureq::Error::HostNotFound, SttFailure::Other),
        ];
        for (e, kind) in cases {
            let e = stt_failed(e, minutes);
            assert_eq!(e.kind, kind);
            assert!(e.why.starts_with("the speech-to-text server"));
        }
        // The plain words for the two time-outs stay the ones the user reads.
        let t = stt_failed(ureq::Error::Timeout(ureq::Timeout::RecvResponse), 10);
        assert_eq!(
            t.why,
            "the speech-to-text server did not finish within 10 minutes"
        );
    }

    #[tokio::test]
    async fn a_lone_failed_probe_is_confirmed_before_it_counts() {
        // First probe misses, the confirming one answers: a blip on the probe path, not an outage.
        let n = AtomicUsize::new(0);
        let (answer, missed_once) = probe_health(
            || {
                let ok = n.fetch_add(1, Ordering::SeqCst) > 0;
                async move {
                    if ok {
                        Ok(200)
                    } else {
                        Err(SttError {
                            kind: SttFailure::ReadTimeout,
                            why: "slow".into(),
                        })
                    }
                }
            },
            Duration::from_millis(1),
        )
        .await;
        assert_eq!(answer, Ok(200), "the confirming probe decides");
        assert!(missed_once, "the blip is worth a log line");
        // Both miss: the outage stands, and it carries the second failure.
        let (answer, missed_once) = probe_health(
            || async { Err(SttError::plain("still nothing")) },
            Duration::from_millis(1),
        )
        .await;
        assert!(missed_once);
        assert_eq!(answer.unwrap_err().why, "still nothing");
        // A first probe that answers costs no confirming one.
        let n2 = AtomicUsize::new(0);
        let (answer, missed_once) = probe_health(
            || {
                n2.fetch_add(1, Ordering::SeqCst);
                async { Ok(404) }
            },
            Duration::from_millis(1),
        )
        .await;
        assert_eq!(answer, Ok(404));
        assert!(!missed_once);
        assert_eq!(n2.load(Ordering::SeqCst), 1, "a good probe is not repeated");
    }

    #[test]
    fn a_running_outage_keeps_its_start_and_its_reason() {
        let h = SttHealth::default();
        assert!(!h.is_down(), "an unprobed server is not a known outage");
        let base = 1_763_000_000_000;
        h.note_down(base, "its health address does not answer");
        h.note_down(base + 60_000, "its health address answered HTTP 503");
        assert!(h.is_down());
        // The outage keeps the moment it opened; the reason keeps the newest answer.
        assert_eq!(h.down_since_ms(), Some(base));
        assert_eq!(
            h.down_detail().as_deref(),
            Some("its health address answered HTTP 503")
        );
        h.note_ok(base + 120_000);
        assert!(!h.is_down());
        assert_eq!(h.down_since_ms(), None);
        assert_eq!(h.down_detail(), None);
    }

    /// One step of a synthetic timeline, all times in seconds from a fixed base. `Stalled` stands
    /// for the hub itself being too busy to run its probe round on time: the round after a stall
    /// starts with an unmeasured gap behind it.
    #[derive(Clone, Copy, Debug)]
    enum Ev {
        Fail(i64),
        Ok(i64),
        Beat(i64, i64, bool), // client id, at, up?
        Stalled(i64),
    }

    #[test]
    fn an_outage_needs_nine_minutes_of_probe_misses_or_a_down_beat() {
        use Ev::*;
        // (events in order, whether an outage stands at the end, and the offset in seconds it
        // starts at when one does)
        for (events, open_at_end, since_s) in [
            // Three failed probe rounds spanning nine minutes: an outage from the first miss.
            (&[Fail(0), Fail(270), Fail(540)][..], true, Some(0)),
            // Misses only spanning three minutes: the old two-minute bar is gone, this never opens.
            (&[Fail(0), Fail(80), Fail(160)][..], false, None),
            // The hosting machine keeps saying up: probe misses over nine and a half minutes are
            // path hints forever and never an outage.
            (
                &[
                    Beat(1, 0, true),
                    Fail(60),
                    Fail(120),
                    Fail(180),
                    Fail(240),
                    Fail(300),
                    Fail(360),
                    Fail(420),
                    Fail(480),
                    Fail(540),
                ][..],
                false,
                None,
            ),
            // The same beats go stale at nine minutes: the run then spans nine and opens, no earlier
            // than the last heartbeat seen.
            (
                &[
                    Beat(1, 0, true),
                    Fail(60),
                    Fail(120),
                    Fail(180),
                    Fail(240),
                    Fail(300),
                    Fail(360),
                    Fail(420),
                    Fail(480),
                    Fail(540),
                    Fail(600),
                ][..],
                true,
                Some(60),
            ),
            // A down heartbeat opens an outage at once; a probe that gets through does not end it
            // while the beat is fresh; an up beat ends it.
            (
                &[Beat(1, 0, false), Ok(30), Beat(1, 60, true)][..],
                false,
                None,
            ),
            // Any fresh up beat wins over a down one from another machine.
            (&[Beat(1, 0, false), Beat(2, 0, true)][..], false, None),
            // A lone down beat ends once it is stale: the probe decides again and closes it.
            (&[Beat(1, 0, false), Ok(600)][..], false, None),
            // After a recovery a new run counts from zero: it opens at its own first miss.
            (
                &[
                    Fail(0),
                    Fail(270),
                    Fail(540),
                    Ok(600),
                    Fail(660),
                    Fail(930),
                    Fail(1200),
                ][..],
                true,
                Some(660),
            ),
            // The hub was too busy to run on time: a round starting eleven minutes late does not
            // stretch the run across what was never measured — nothing opens.
            (
                &[Fail(0), Fail(60), Stalled(720), Fail(720), Fail(780)][..],
                false,
                None,
            ),
            // After such a stall real silence still counts: rounds that ran on time spanning nine
            // minutes open an outage from where measuring resumed.
            (
                &[
                    Fail(0),
                    Fail(60),
                    Stalled(720),
                    Fail(720),
                    Fail(780),
                    Fail(840),
                    Fail(900),
                    Fail(960),
                    Fail(1020),
                    Fail(1080),
                    Fail(1140),
                    Fail(1200),
                    Fail(1260),
                ][..],
                true,
                Some(720),
            ),
        ] {
            let h = SttHealth::default();
            let base = 1_763_000_000_000;
            for ev in events {
                let at = |sec: i64| base + sec * 1_000;
                match *ev {
                    Fail(sec) => {
                        h.note_failed(at(sec), "its health address does not answer");
                    }
                    Ok(sec) => h.note_ok(at(sec)),
                    Beat(client, sec, up) => {
                        h.note_beat(client, at(sec), up, None);
                    }
                    Stalled(sec) => h.note_unmeasured_gap(at(sec)),
                }
            }
            assert_eq!(h.is_down(), open_at_end, "{events:?}");
            assert_eq!(
                h.down_since_ms().map(|ms| (ms - base) / 1_000),
                since_s,
                "{events:?}"
            );
        }
        // note_failed answers true only on the call that opens the outage.
        let h = SttHealth::default();
        let base = 1_763_000_000_000;
        assert!(
            !h.note_failed(base, "d") && !h.note_failed(base + 270_000, "d"),
            "below the threshold is not an opening"
        );
        assert!(
            h.note_failed(base + 540_000, "d"),
            "the third miss spanning nine minutes opens it"
        );
        assert!(
            !h.note_failed(base + 600_000, "d"),
            "already open: no second opening"
        );
        // A down heartbeat opens an outage at once and keeps its start through a fresh beat's run;
        // the probe reaching the server does not end it while that beat stands.
        let h = SttHealth::default();
        let base = 1_763_000_000_000;
        assert!(!h.has_beat_from(1), "no beat heard yet");
        assert!(
            h.note_beat(1, base, false, Some("nothing answers on the port any more")),
            "a down heartbeat opens an outage at once"
        );
        assert!(
            h.has_beat_from(1) && !h.has_beat_from(2),
            "the beat is remembered per machine"
        );
        assert_eq!(h.down_since_ms(), Some(base));
        assert_eq!(
            h.down_detail().as_deref(),
            Some("nothing answers on the port any more")
        );
        assert!(
            !h.note_failed(base + 60_000, "d"),
            "the fresh down heartbeat has already decided"
        );
        h.note_ok(base + 60_000);
        assert!(
            h.is_down(),
            "the host still says down: reaching the server from outside does not end it"
        );
        assert!(
            !h.note_beat(1, base + 120_000, true, None),
            "an up heartbeat closes it without opening anything"
        );
        assert!(!h.is_down());
    }

    #[test]
    fn an_error_answer_carries_its_status_as_kind() {
        let e = stt_reply(503, "model not loaded").unwrap_err();
        assert_eq!(e.kind, SttFailure::Status(503));
        assert_eq!(
            e.why,
            "the speech-to-text server answered HTTP 503: model not loaded"
        );
        assert!(stt_reply(200, " hello ").unwrap() == "hello");
    }

    #[test]
    fn the_health_address_is_the_speech_servers_own() {
        assert_eq!(
            health_url("http://192.168.1.9:1079/v1/audio/transcriptions").as_deref(),
            Some("http://192.168.1.9:1079/health")
        );
        assert_eq!(
            health_url("https://speech.example/v1/audio/transcriptions").as_deref(),
            Some("https://speech.example/health")
        );
        assert_eq!(health_url("not a url"), None);
        // The port that health address lands on, for the PC that hosts the server itself.
        assert_eq!(
            health_port("http://speech.example:1079/v1/audio/transcriptions"),
            Some(1079)
        );
        assert_eq!(health_port("https://speech.example/"), Some(443));
        assert_eq!(health_port("http://speech.example/"), Some(80));
        assert_eq!(health_port("not a url"), None);
        // A server with no health route is reached, so it is up; a refusal or an error is not.
        assert!(
            health_answer_ok(200) && health_answer_ok(404) && health_answer_ok(405),
            "an answer, even \"no such route\", shows the server is there"
        );
        assert!(!health_answer_ok(500) && !health_answer_ok(503) && !health_answer_ok(401));
        // What is logged of an address never carries a login, path or query (it may hold a key).
        for (url, host) in [
            (
                "http://u:k3y@192.168.1.9:1079/v1/audio?key=abc",
                "192.168.1.9:1079",
            ),
            (
                "https://speech.example/v1/audio/transcriptions",
                "speech.example",
            ),
            ("", ""),
        ] {
            assert_eq!(log_host(url), host, "{url}");
        }
    }

    #[test]
    fn a_long_standing_outage_names_its_start() {
        let h = SttHealth::default();
        // 15:40 UTC on a fixed day; a probe that passed 40 minutes later.
        let base = 1_763_000_000_000;
        assert_eq!(
            h.since_text(base),
            None,
            "never seen answering says nothing"
        );
        h.note_ok(base);
        assert_eq!(
            h.since_text(base + 30_000),
            None,
            "a fresh outage is not yet a standing one"
        );
        let text = h.since_text(base + 300_000).expect("five minutes on");
        assert!(
            text.starts_with("unreachable since ")
                && text[18..].chars().all(|c| c.is_ascii_digit() || c == ':'),
            "{text}"
        );
    }
}
