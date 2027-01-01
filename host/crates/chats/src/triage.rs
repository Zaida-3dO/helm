//! Idle-chat triage.
//!
//! A chat that has been quiet for a while may be waiting on you without anything saying so: a
//! request left half done, a failure nobody saw, a question the last reply never got answered. A
//! quiet helper (`helpers/triage`, one short-lived process per job, the unmodified `claude` binary
//! with a small model) reads the end of the chat and says whether it needs you, with a short
//! reason. A yes shows as a flag on the chat's row and as an entry in Needs attention.
//!
//! - **On by default**, switched by the `taskTriage` preference (`{enabled, delayMinutes, prompt}`;
//!   `prompt` is the person's own wording for the decision, up to [`MAX_PROMPT_CHARS`] characters,
//!   0 to 1,440 minutes for the delay, default 15). A check costs a
//!   few hundred tokens of the small model, at most [`MAX_PER_HOUR`] an hour and [`MIN_GAP_MS`]
//!   apart, so the spend is small and bounded; the Needs attention dialog says so and holds the
//!   switch.
//! - **Which chats** ([`decide`], one table-driven test): idle, stopped or interrupted; not
//!   waiting on helpers of its own (a declared wait that is still open, or a chat it started that
//!   is working: it will carry on when they report); not archived, not on a local model (its words stay off Claude), not a side chat, not muted; not already listed by the host (a pending request, an
//!   unread result or mark); not set aside (addressed or snoozed since the last activity); has a
//!   message from you; quiet for at least the delay and no longer than [`WINDOW_MS`] (so turning
//!   it on never walks old history); and not yet checked for this stretch of quiet. The stretch
//!   is the chat's activity stamp: the later of its last update and its last worker output, so
//!   new activity ends the stretch and clears the flag.
//! - **Limits:** one check at a time, one chat per pass, a pass per maintenance tick.
//! - **The verdict** carries a priority (none, normal or high) and a next step beside the reason.
//!   The priority is its own column (`chat_triage.priority`, shown as a chip); the flag's line is
//!   the reason and the next step. A helper that gives neither (an older one) still works.
//! - **The kind** says what sort of quiet it is ([`Kind`], `chat_triage.kind`). A decision is a
//!   flag that leads with what the person must decide. A stall is listed with the stuck chats and
//!   offers Resume. A chat waiting on helpers of its own is never listed, and a flag or a stall is
//!   hidden the moment the chat gains an open wait or a working helper chat
//!   ([`helpers_working_sql`]). An older helper answer with no kind and a yes is a decision.
//! - **A check that gave up** (all [`MAX_TRIES`] ended without a verdict) is listed in the
//!   summary's `triage` rows as failed, with a Retry button: `triage_retry` ([`retry`]) resets its
//!   tries so the next pass checks it again.
//! - **A check** is claimed first (the row is written as failed), so a crash or a timeout never
//!   replays it; the verdict is written only if the chat's stamp is still the one it was made
//!   for and triage is still on. A helper failure leaves the claim and is retried
//!   once the chat has been quiet for [`RETRY_AFTER_MS`] more, at most [`MAX_TRIES`] times in all
//!   for one stretch; after that only new activity starts another.
//! - The conversation is data: triage never sends a prompt to a chat and never changes read state.

use crate::attention::{live_needs, Needs};
use crate::runtime::Shared;
use crate::types::*;
use rusqlite::{params, Transaction};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_DELAY_MINUTES: i64 = 15;
pub const MAX_DELAY_MINUTES: i64 = 1_440;
/// Chats quiet for longer than this are left alone.
pub const WINDOW_MS: i64 = 72 * 3_600_000;
pub const MAX_PER_HOUR: i64 = 12;
pub const MIN_GAP_MS: i64 = 30_000;
/// The helper makes up to two 50 s attempts; the host gives up a little after.
pub const HOST_TIMEOUT: Duration = Duration::from_secs(115);
/// The most of one turn that is sent (the end is kept; the helper trims the middle further).
pub const TURN_CHARS: usize = 6_000;
pub const MAX_REASON_CHARS: usize = 160;
pub const MAX_PROMPT_CHARS: usize = 2_000;
/// A failed check is tried again after this long, up to [`MAX_TRIES`] checks per quiet stretch.
pub const RETRY_AFTER_MS: i64 = 20 * 60_000;
pub const MAX_TRIES: i64 = 3;
/// A chat that says it waits on helpers of its own and has been quiet for more than this many
/// minutes has probably lost them: such a verdict is checked once more past it (the helper turns a
/// repeated wait into a stall). The helper keeps the same figure.
pub const STALL_MINUTES: i64 = 180;

/// One check at a time.
#[derive(Default)]
pub(crate) struct Gate {
    running: bool,
    /// When each check this session started, newest last (only the last hour is kept).
    starts: Vec<i64>,
}

impl Gate {
    /// Whether another check may start now: fewer than [`MAX_PER_HOUR`] in the last hour, and
    /// [`MIN_GAP_MS`] since the last one. Each check counts, however many times one chat is
    /// checked.
    fn may_start(&mut self, now: i64) -> bool {
        self.starts.retain(|t| now - t < 3_600_000 && *t <= now);
        self.starts.len() < MAX_PER_HOUR as usize
            && self.starts.last().is_none_or(|t| now - t >= MIN_GAP_MS)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub delay_ms: i64,
    /// The person's own wording for the decision; the helper's built-in one when none.
    pub prompt: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            delay_ms: DEFAULT_DELAY_MINUTES * 60_000,
            prompt: None,
        }
    }
}

/// How urgent the helper judged a chat that needs the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    None,
    Normal,
    High,
}

/// `chat_triage` gained the priority and kind columns after the first table was written; older
/// databases get them here.
pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    for column in ["priority", "kind"] {
        let has: bool = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('chat_triage') WHERE name = ?1",
            [column],
            |r| r.get::<_, i64>(0).map(|n| n > 0),
        )?;
        if !has {
            tx.execute(
                &format!("ALTER TABLE chat_triage ADD COLUMN {column} TEXT"),
                [],
            )?;
        }
    }
    Ok(())
}

/// Whether this database has the table of waits, which another crate makes.
pub(crate) fn has_waits(tx: &Transaction<'_>) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'agent_waits')",
        [],
        |r| r.get(0),
    )
}

/// The chats waiting on helpers of their own, as one set of chat ids: a chat they parented or
/// started that is working now, or a wait they declared that is still open. The waits table
/// belongs to another crate, so where it has not been made (a database without it) there are none.
///
/// The `IS NOT NULL` filters matter: one NULL in the set would make `NOT (c.id IN (...))`
/// unknown for every chat.
fn helpers_working_ids(tx: &Transaction<'_>) -> rusqlite::Result<String> {
    let waits = has_waits(tx)?;
    let mut sql = String::from(
        "SELECT k.parent_chat_id FROM chats k WHERE k.archived = 0 AND k.status IN ('starting', 'running', 'stopping') AND k.parent_chat_id IS NOT NULL UNION ALL SELECT k.created_by_chat FROM chats k WHERE k.archived = 0 AND k.status IN ('starting', 'running', 'stopping') AND k.created_by_chat IS NOT NULL UNION ALL SELECT a.chat_id FROM chat_activity a WHERE a.helpers > 0",
    );
    if waits {
        sql.push_str(
            " UNION ALL SELECT w.chat_id FROM agent_waits w WHERE w.state = 'open' AND w.chat_id IS NOT NULL",
        );
    }
    Ok(sql)
}

/// A SQL condition on the chat `c` (a row of `chats`): it is waiting on helpers of its own.
/// The condition is a plain set that does not mention `c`, so SQLite builds it once per
/// statement instead of searching the chats again for every row.
pub fn helpers_working_sql(tx: &Transaction<'_>) -> rusqlite::Result<String> {
    Ok(format!("(c.id IN ({}))", helpers_working_ids(tx)?))
}

/// The same rule asked of one named chat: does it have a working child of its own (parented
/// or started) or an open wait it declared? The wait watcher reads it the same way the
/// attention lists read [`helpers_working_sql`].
pub fn helpers_working(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 WHERE ?1 IN ({}))",
            helpers_working_ids(tx)?
        ),
        [chat_id],
        |r| r.get::<_, bool>(0),
    )
}

impl Priority {
    /// The stored and shown word; `None` has none (a chat that does not need you has no priority).
    pub fn as_str(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Normal => Some("normal"),
            Self::High => Some("high"),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "normal" => Some(Self::Normal),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// What sort of quiet a check found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Only the person can answer: a question, a choice, an approval or a credential.
    Decision,
    /// Work they asked for is not moving and nothing asks them anything.
    Stalled,
    /// The chat is waiting on helpers it started itself; it does not need the person.
    Waiting,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Stalled => "stalled",
            Self::Waiting => "waiting",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "decision" => Some(Self::Decision),
            "stalled" => Some(Self::Stalled),
            "waiting" => Some(Self::Waiting),
            _ => None,
        }
    }
}

/// What one check decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub needs: bool,
    pub reason: String,
    pub priority: Option<Priority>,
    pub next_step: String,
    /// `None` for an older helper's answer: a yes then is a decision.
    pub kind: Option<Kind>,
}

impl Verdict {
    /// The older helper answer: a yes or no and a reason.
    pub fn plain(needs: bool, reason: String) -> Self {
        Self {
            needs,
            reason,
            priority: None,
            next_step: String::new(),
            kind: None,
        }
    }
}

/// The one line the flag shows: the reason, followed by the next step when there is one. The
/// priority is not in the line; it is stored beside it.
pub fn display_reason(v: &Verdict) -> String {
    let cut = |s: &str| -> String { s.chars().take(MAX_REASON_CHARS).collect() };
    let mut out = cut(&v.reason);
    let step = cut(v.next_step.trim());
    if !step.is_empty() {
        out.push_str(" Next: ");
        out.push_str(&step);
    }
    out
}

/// The stored setting, leniently: missing or malformed parts fall back to the defaults.
pub fn settings(tx: &Transaction<'_>) -> Settings {
    let mut s = Settings::default();
    if let Some(Value::Object(m)) = helm_core::prefs::read(tx, "taskTriage") {
        if let Some(Value::Bool(b)) = m.get("enabled") {
            s.enabled = *b;
        }
        if let Some(d) = m.get("delayMinutes").and_then(Value::as_f64) {
            s.delay_ms = (d.clamp(0.0, MAX_DELAY_MINUTES as f64) as i64) * 60_000;
        }
        if let Some(Value::String(p)) = m.get("prompt") {
            let p = p.trim();
            if !p.is_empty() {
                s.prompt = Some(p.chars().take(MAX_PROMPT_CHARS).collect());
            }
        }
    }
    s
}

/// What the decision needs to know about one chat.
#[derive(Clone, Debug)]
pub struct Cand {
    pub id: String,
    pub title: String,
    pub status: ChatStatus,
    pub archived: bool,
    pub side: bool,
    pub muted: bool,
    /// A pending approval, question or plan.
    pub waiting: bool,
    /// An unread completion or a manual unread mark.
    pub unread: bool,
    /// Addressed or snoozed since the last activity.
    pub quiet: bool,
    pub has_request: bool,
    /// The chat runs on a model that is not Claude. The check sends the end of the chat to
    /// Claude's small model, so a local chat's words never go there.
    pub local: bool,
    /// The later of the chat's last update and its last worker output.
    pub stamp: i64,
    /// The stamp of the last check.
    pub checked_stamp: Option<i64>,
    /// When the last check was claimed, and whether it ended without a verdict.
    pub checked_at: i64,
    pub failed: bool,
    /// Checks claimed for this stretch of quiet so far.
    pub tries: i64,
    /// A declared wait is still open, or a chat it started is working: it is waiting on helpers
    /// of its own.
    pub helpers: bool,
    /// The kind the last finished check gave.
    pub checked_kind: Option<Kind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Disabled,
    Archived,
    Local,
    Side,
    Busy,
    HelpersWorking,
    Muted,
    Waiting,
    Unread,
    SetAside,
    NoRequest,
    TooSoon,
    TooOld,
    AlreadyChecked,
}

/// Whether the chat should be checked now.
pub fn decide(c: &Cand, s: &Settings, now: i64) -> Result<(), Skip> {
    let age = now - c.stamp;
    if !s.enabled {
        Err(Skip::Disabled)
    } else if c.archived {
        Err(Skip::Archived)
    } else if c.local {
        Err(Skip::Local)
    } else if c.side {
        Err(Skip::Side)
    } else if c.status.is_busy() {
        Err(Skip::Busy)
    } else if c.helpers {
        Err(Skip::HelpersWorking)
    } else if c.muted {
        Err(Skip::Muted)
    } else if c.waiting {
        Err(Skip::Waiting)
    } else if c.unread {
        Err(Skip::Unread)
    } else if c.quiet {
        Err(Skip::SetAside)
    } else if !c.has_request {
        Err(Skip::NoRequest)
    } else if age < s.delay_ms {
        Err(Skip::TooSoon)
    } else if age > WINDOW_MS {
        Err(Skip::TooOld)
    } else if c.checked_stamp == Some(c.stamp)
        && !(c.failed && c.tries < MAX_TRIES && now - c.checked_at >= RETRY_AFTER_MS)
        && !wait_is_due_again(c, now)
    {
        Err(Skip::AlreadyChecked)
    } else {
        Ok(())
    }
}

/// A chat judged to be waiting on its own helpers is checked once more when it has been quiet for
/// more than [`STALL_MINUTES`] and the check that said so was made before that: if the helpers are
/// still not back, the helper reports a stall.
fn wait_is_due_again(c: &Cand, now: i64) -> bool {
    let quiet = |at: i64| (at - c.stamp) / 60_000;
    !c.failed
        && c.checked_kind == Some(Kind::Waiting)
        && quiet(now) > STALL_MINUTES
        && quiet(c.checked_at) <= STALL_MINUTES
}

/// The chats worth looking at: those active within the window, least recently checked first.
fn candidates(tx: &Transaction<'_>, needs: &Needs, now: i64) -> rusqlite::Result<Vec<Cand>> {
    let mut st = tx.prepare(&format!(
        concat!(
        "SELECT c.id, c.title, c.status, c.archived, c.side_source_id IS NOT NULL, \
                EXISTS(SELECT 1 FROM chat_mutes m WHERE m.chat_id = c.id), \
                EXISTS(SELECT 1 FROM unread_marks u WHERE u.chat_id = c.id) \
                  OR EXISTS(SELECT 1 FROM chat_completions k WHERE k.chat_id = c.id AND k.read = 0), ",
        crate::quiet_sql!(),
        ", EXISTS(SELECT 1 FROM messages x WHERE x.chat_id = c.id AND x.role = 'user' AND x.active = 1 AND x.text <> ''), \
           MAX(c.updated_at, COALESCE(a.last_activity_at, 0)), t.stamp, {not_claude}, \
           COALESCE(t.checked_at, 0), COALESCE(t.failed, 0), COALESCE(t.tries, 0), {helpers}, t.kind \
         FROM chats c LEFT JOIN chat_activity a ON a.chat_id = c.id \
                      LEFT JOIN chat_triage t ON t.chat_id = c.id \
         WHERE MAX(c.updated_at, COALESCE(a.last_activity_at, 0)) > ?1 - ?2 \
         ORDER BY COALESCE(t.checked_at, 0), MAX(c.updated_at, COALESCE(a.last_activity_at, 0)) DESC \
         LIMIT 200"
        ),
        not_claude = crate::local::not_claude_sql("c.provider"),
        helpers = helpers_working_sql(tx)?
    ))?;
    let rows = st.query_map(params![now, WINDOW_MS], |r| {
        let id: String = r.get(0)?;
        Ok(Cand {
            waiting: needs.contains_key(&id),
            id,
            title: r.get(1)?,
            status: ChatStatus::parse(&r.get::<_, String>(2)?),
            archived: r.get(3)?,
            side: r.get(4)?,
            muted: r.get(5)?,
            unread: r.get(6)?,
            quiet: r.get(7)?,
            has_request: r.get(8)?,
            stamp: r.get(9)?,
            checked_stamp: r.get(10)?,
            local: r.get(11)?,
            checked_at: r.get(12)?,
            failed: r.get(13)?,
            tries: r.get(14)?,
            helpers: r.get(15)?,
            checked_kind: r
                .get::<_, Option<String>>(16)?
                .as_deref()
                .and_then(Kind::parse),
        })
    })?;
    rows.collect()
}

fn tail_chars(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max {
        text.to_owned()
    } else {
        text.chars().skip(n - max).collect()
    }
}

/// The last four user and four assistant messages with text, oldest first. The question gate
/// builds its job on the same reader. A user turn also says where it came from (`from`: the
/// submission's origin, `typed`, `answer`, `remote`, `app`, `other_chat`, and so on), so a reader
/// can tell the user's own words from a message another chat or Helm sent. A user row with no
/// recorded origin reads as `typed`.
pub fn recent_turns(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<Vec<Value>> {
    let mut all: Vec<(i64, i64, &'static str, String, Option<String>)> = Vec::new();
    for role in ["user", "assistant"] {
        let mut st = tx.prepare(
            "SELECT m.timestamp, m.id, m.text, s.origin
             FROM messages m
             LEFT JOIN submission_meta s ON m.source_key = 'u:' || s.submission_id
             WHERE m.chat_id = ?1 AND m.role = ?2 AND m.active = 1 AND m.text <> ''
             ORDER BY m.timestamp DESC, m.id DESC LIMIT 4",
        )?;
        let rows = st.query_map(params![chat_id, role], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (t, i, text, origin) = row?;
            all.push((
                t,
                i,
                if role == "user" { "user" } else { "assistant" },
                text,
                origin,
            ));
        }
    }
    all.sort_by_key(|(t, i, _, _, _)| (*t, *i));
    Ok(all
        .into_iter()
        .map(|(_, _, role, text, origin)| {
            let text = tail_chars(&text, TURN_CHARS);
            if role == "user" {
                json!({"role": role, "from": origin.unwrap_or_else(|| "typed".into()), "text": text})
            } else {
                json!({"role": role, "text": text})
            }
        })
        .collect())
}

/// One maintenance-tick pass: claim the next chat that is due, if any, and check it in the
/// background.
pub(crate) fn pass(sh: &Arc<Shared>) {
    let now = helm_core::now_ms();
    {
        let mut g = sh.triage.lock().unwrap_or_else(|p| p.into_inner());
        if g.running || !g.may_start(now) {
            return;
        }
    }
    // The check asks Claude: it waits for the reset, and the chats that are due wait with it.
    if helm_core::plan_limits::claude_shut(&sh.db, now).is_some() {
        return;
    }
    let needs = live_needs(sh);
    let claimed = sh.db.write(|tx| {
        let s = settings(tx);
        if !s.enabled {
            return Ok(None);
        }
        let Some(c) = candidates(tx, &needs, now)?
            .into_iter()
            .find(|c| decide(c, &s, now).is_ok())
        else {
            return Ok(None);
        };
        tx.execute(
            "INSERT INTO chat_triage(chat_id, stamp, checked_at, needs, reason, failed, tries) VALUES (?1, ?2, ?3, 0, '', 1, 1)
             ON CONFLICT(chat_id) DO UPDATE SET tries = CASE WHEN stamp = ?2 THEN tries + 1 ELSE 1 END,
                 stamp = ?2, checked_at = ?3, needs = 0, reason = '', priority = NULL, kind = NULL, failed = 1",
            params![c.id, c.stamp, now],
        )?;
        let mut job = json!({
            "title": c.title,
            "status": c.status.as_str(),
            "idleMinutes": (now - c.stamp) / 60_000,
            "turns": recent_turns(tx, &c.id)?,
        });
        if let Some(p) = &s.prompt {
            job["customPrompt"] = json!(p);
        }
        Ok::<_, rusqlite::Error>(Some((c.id, c.stamp, job)))
    });
    let Ok(Some((chat, stamp, job))) = claimed else {
        return;
    };
    {
        let mut g = sh.triage.lock().unwrap_or_else(|p| p.into_inner());
        g.running = true;
        g.starts.push(now);
    }
    let sh = sh.clone();
    sh.handle.clone().spawn(async move {
        let spawner = sh.spawner.clone();
        let out = tokio::time::timeout(
            HOST_TIMEOUT,
            tokio::task::spawn_blocking(move || spawner.run_triage_verdict(&job)),
        )
        .await;
        match out {
            Ok(Ok(Ok(verdict))) => finish(&sh, &chat, stamp, &verdict),
            other => {
                log::warn!(
                    "chat {chat}: the idle check did not finish ({})",
                    match other {
                        Ok(Ok(Err(e))) => e,
                        Err(_) => "timed out".into(),
                        _ => "the helper did not run".into(),
                    }
                );
                gave_up(&sh, &chat, stamp);
            }
        }
        sh.triage.lock().unwrap_or_else(|p| p.into_inner()).running = false;
    });
}

/// What a verdict is stored as: whether it needs the person, and its kind. A yes with no kind is a
/// decision. A chat waiting on helpers of its own is not waiting on the person, whatever else was
/// said, and neither is one the helper gave a priority of none. A chat that needs nobody has no
/// kind, except a wait, which keeps it so the check can look again once the wait has run long.
fn stored(v: &Verdict) -> (bool, Option<&'static str>) {
    let kind = v.kind.unwrap_or(Kind::Decision);
    let needs = v.needs && v.priority != Some(Priority::None) && kind != Kind::Waiting;
    (
        needs,
        (needs || kind == Kind::Waiting).then(|| kind.as_str()),
    )
}

/// Write a verdict, unless the chat has moved on since the check was claimed or triage was
/// switched off meanwhile.
fn finish(sh: &Arc<Shared>, chat_id: &str, stamp: i64, verdict: &Verdict) {
    let reason = display_reason(verdict);
    let (needs, kind) = stored(verdict);
    let wrote = sh
        .db
        .write(|tx| {
            if !settings(tx).enabled {
                return Ok(false);
            }
            let n = tx.execute(
                "UPDATE chat_triage SET needs = ?1, reason = ?2, priority = ?5, kind = ?6, failed = 0
                 WHERE chat_id = ?3 AND stamp = ?4
                   AND (SELECT archived FROM chats WHERE id = ?3) = 0
                   AND stamp = (SELECT MAX(c.updated_at, COALESCE(a.last_activity_at, 0)) FROM chats c
                                LEFT JOIN chat_activity a ON a.chat_id = c.id WHERE c.id = ?3)",
                params![
                    needs && !reason.is_empty(),
                    reason,
                    chat_id,
                    stamp,
                    verdict.priority.and_then(Priority::as_str),
                    kind
                ],
            )?;
            Ok::<_, rusqlite::Error>(n > 0)
        })
        .unwrap_or(false);
    if wrote {
        crate::attention::publish(sh);
    }
}

/// What a check that gave up says in its row, so the summary can list it with a Retry button.
pub(crate) const GAVE_UP: &str = "The idle check could not finish for this chat.";

/// A check ended without a verdict: note it on the claimed row (its `failed` flag is already set),
/// unless the chat has moved on and the claim is no longer for its current stretch.
fn gave_up(sh: &Arc<Shared>, chat_id: &str, stamp: i64) {
    let wrote = sh
        .db
        .write(|tx| {
            tx.execute(
                "UPDATE chat_triage SET reason = ?1 WHERE chat_id = ?2 AND stamp = ?3 AND failed = 1",
                params![GAVE_UP, chat_id, stamp],
            )
        })
        .is_ok_and(|n| n > 0);
    if wrote {
        crate::attention::publish(sh);
    }
}

/// `triage_retry`: queue a check that gave up. Its tries are reset, so the next pass checks the
/// chat again; false when the chat has no failed check.
pub fn retry(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<bool> {
    Ok(tx.execute(
        "UPDATE chat_triage SET tries = 0, checked_at = 0, reason = '' WHERE chat_id = ?1 AND failed = 1",
        [chat_id],
    )? > 0)
}

/// The summary's `triage` rows: chats listed because of the idle check, with the check's priority,
/// and chats whose check gave up (all [`MAX_TRIES`] without a verdict, for the quiet stretch they
/// are in). Chats that are archived, muted, side chats, set aside or waiting on helpers of their
/// own are left out.
pub fn rows(tx: &Transaction<'_>, now: i64) -> rusqlite::Result<Vec<TriageRow>> {
    let mut st = tx.prepare(&format!(
        concat!(
        "SELECT c.id, c.title, COALESCE(p.name, ''), t.priority, t.failed, t.kind \
         FROM chat_triage t JOIN chats c ON c.id = t.chat_id JOIN projects p ON p.id = c.project_id \
         WHERE c.archived = 0 AND c.side_source_id IS NULL \
           AND NOT EXISTS(SELECT 1 FROM chat_mutes m WHERE m.chat_id = c.id) \
           AND NOT ",
        crate::quiet_sql!(),
        " AND NOT {helpers} \
           AND t.stamp = MAX(c.updated_at, COALESCE((SELECT a.last_activity_at FROM chat_activity a WHERE a.chat_id = c.id), 0)) \
           AND ((t.needs = 1 AND t.failed = 0) OR (t.failed = 1 AND t.reason <> '' AND t.tries >= ?2)) \
         ORDER BY c.updated_at DESC, c.id"
        ),
        helpers = helpers_working_sql(tx)?
    ))?;
    let out = st
        .query_map(params![now, MAX_TRIES], |r| {
            let title: String = r.get(1)?;
            Ok(TriageRow {
                chat_id: r.get(0)?,
                title: if title.trim().is_empty() {
                    "Untitled".into()
                } else {
                    title
                },
                project: r.get(2)?,
                priority: r.get(3)?,
                failed: r.get(4)?,
                kind: r.get(5)?,
            })
        })?
        .collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    fn cand() -> Cand {
        Cand {
            id: "c".into(),
            title: "t".into(),
            status: ChatStatus::Idle,
            archived: false,
            side: false,
            muted: false,
            waiting: false,
            unread: false,
            quiet: false,
            has_request: true,
            local: false,
            stamp: 1_000_000_000,
            checked_stamp: None,
            checked_at: 0,
            failed: false,
            tries: 0,
            helpers: false,
            checked_kind: None,
        }
    }

    /// The one-chat form answers the same question the attention lists ask of every row, and
    /// ignores finished helpers, archived ones and settled waits the same way.
    #[test]
    fn the_helpers_rule_reads_one_named_chat() {
        let (_d, db) = crate::schema::tests::temp_db();
        db.write(|tx| {
            tx.execute_batch(
                "INSERT INTO projects(id, name, created_at) VALUES ('p', 'P', 1);
                 INSERT INTO chats(id, project_id, status, created_at, updated_at)
                     VALUES ('boss', 'p', 'idle', 1, 1);
                 INSERT INTO chats(id, project_id, status, parent_chat_id, created_at, updated_at)
                     VALUES ('kid', 'p', 'running', 'boss', 1, 1);
                 INSERT INTO chats(id, project_id, status, created_by_chat, created_at, updated_at)
                     VALUES ('made', 'p', 'starting', 'kid', 1, 1);
                 INSERT INTO chats(id, project_id, status, created_at, updated_at)
                     VALUES ('plain', 'p', 'idle', 1, 1);
                 INSERT INTO chats(id, project_id, status, archived, parent_chat_id, created_at, updated_at)
                     VALUES ('zombie', 'p', 'running', 1, 'plain', 1, 1);",
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
        let helpers = |id: &str| db.snapshot(|tx| helpers_working(tx, id)).unwrap();
        assert!(helpers("boss"), "its child is running");
        assert!(helpers("kid"), "the chat it started is starting");
        assert!(!helpers("made"), "it started nothing itself");
        assert!(!helpers("plain"), "its only helper chat is archived");
        // The set form the lists use reads the same rule for the same row.
        let set = db
            .snapshot(|tx| {
                let sql = helpers_working_sql(tx)?;
                tx.query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM chats c WHERE c.id = 'boss' AND {sql})"),
                    [],
                    |r| r.get::<_, bool>(0),
                )
            })
            .unwrap();
        assert!(set);
        // A helper that stops working stops counting; an open wait the chat declared counts,
        // a settled one does not.
        db.write(|tx| {
            tx.execute(
                "UPDATE chats SET status = 'idle' WHERE id IN ('kid', 'made')",
                [],
            )?;
            tx.execute_batch(
                "CREATE TABLE agent_waits(id TEXT PRIMARY KEY, chat_id TEXT, state TEXT);
                 INSERT INTO agent_waits VALUES ('w1', 'boss', 'open');",
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
        assert!(helpers("boss"), "its own wait is open");
        assert!(!helpers("plain"));
        db.write(|tx| {
            tx.execute("UPDATE agent_waits SET state = 'fired' WHERE id = 'w1'", [])?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
        assert!(!helpers("boss"), "the wait has settled");
    }

    #[test]
    fn the_idle_pass_decision() {
        // (The setting's custom prompt is read with the others in `settings`.)
        let s = Settings::default();
        let now = cand().stamp + 20 * MIN;
        type Edit = fn(&mut Cand);
        let cases: Vec<(&str, Edit, Result<(), Skip>)> = vec![
            ("idle for 20 minutes", |_| {}, Ok(())),
            ("stopped counts", |c| c.status = ChatStatus::Stopped, Ok(())),
            (
                "interrupted counts",
                |c| c.status = ChatStatus::Interrupted,
                Ok(()),
            ),
            (
                "running",
                |c| c.status = ChatStatus::Running,
                Err(Skip::Busy),
            ),
            (
                "starting",
                |c| c.status = ChatStatus::Starting,
                Err(Skip::Busy),
            ),
            (
                "waiting on helpers it started: a declared wait or a working helper chat",
                |c| c.helpers = true,
                Err(Skip::HelpersWorking),
            ),
            (
                "busy beats helpers",
                |c| {
                    c.helpers = true;
                    c.status = ChatStatus::Running
                },
                Err(Skip::Busy),
            ),
            ("archived", |c| c.archived = true, Err(Skip::Archived)),
            (
                "a local chat stays off Claude",
                |c| c.local = true,
                Err(Skip::Local),
            ),
            ("side chat", |c| c.side = true, Err(Skip::Side)),
            ("muted", |c| c.muted = true, Err(Skip::Muted)),
            (
                "a pending request is already listed",
                |c| c.waiting = true,
                Err(Skip::Waiting),
            ),
            (
                "an unread result is already listed",
                |c| c.unread = true,
                Err(Skip::Unread),
            ),
            (
                "addressed or snoozed",
                |c| c.quiet = true,
                Err(Skip::SetAside),
            ),
            (
                "nothing was ever asked",
                |c| c.has_request = false,
                Err(Skip::NoRequest),
            ),
            (
                "quiet for 14 minutes",
                |c| c.stamp += 6 * MIN,
                Err(Skip::TooSoon),
            ),
            (
                "quiet for exactly the delay",
                |c| c.stamp += 5 * MIN,
                Ok(()),
            ),
            (
                "quiet for four days",
                |c| c.stamp -= 4 * 24 * 60 * MIN,
                Err(Skip::TooOld),
            ),
            (
                "already checked for this stretch",
                |c| c.checked_stamp = Some(c.stamp),
                Err(Skip::AlreadyChecked),
            ),
            (
                "a failed check is not retried at once",
                |c| {
                    c.checked_stamp = Some(c.stamp);
                    c.failed = true;
                    c.tries = 1;
                    c.checked_at = c.stamp + 15 * MIN;
                },
                Err(Skip::AlreadyChecked),
            ),
            (
                "a failed check is retried after the wait",
                |c| {
                    c.checked_stamp = Some(c.stamp);
                    c.failed = true;
                    c.tries = 1;
                    c.checked_at = c.stamp;
                },
                Ok(()),
            ),
            (
                "a check that failed three times stays failed",
                |c| {
                    c.checked_stamp = Some(c.stamp);
                    c.failed = true;
                    c.tries = MAX_TRIES;
                },
                Err(Skip::AlreadyChecked),
            ),
            (
                "waiting on helpers when checked: not looked at again while it is quiet",
                |c| {
                    c.checked_stamp = Some(c.stamp);
                    c.checked_kind = Some(Kind::Waiting);
                    c.checked_at = c.stamp + 15 * MIN;
                },
                Err(Skip::AlreadyChecked),
            ),
            (
                "waiting on helpers, checked early, now quiet past three hours: checked once more",
                |c| {
                    c.stamp -= 3 * 60 * MIN + MIN;
                    c.checked_stamp = Some(c.stamp);
                    c.checked_kind = Some(Kind::Waiting);
                    c.checked_at = c.stamp + 15 * MIN;
                },
                Ok(()),
            ),
            (
                "waiting on helpers, quiet past three hours, already checked after that",
                |c| {
                    c.stamp -= 3 * 60 * MIN + MIN;
                    c.checked_stamp = Some(c.stamp);
                    c.checked_kind = Some(Kind::Waiting);
                    c.checked_at = c.stamp + 3 * 60 * MIN + 2 * MIN;
                },
                Err(Skip::AlreadyChecked),
            ),
            (
                "waiting on helpers, quiet for exactly three hours: not yet",
                |c| {
                    c.stamp -= 3 * 60 * MIN - 20 * MIN;
                    c.checked_stamp = Some(c.stamp);
                    c.checked_kind = Some(Kind::Waiting);
                    c.checked_at = c.stamp + 15 * MIN;
                },
                Err(Skip::AlreadyChecked),
            ),
            (
                "a decision is not looked at again past three hours",
                |c| {
                    c.stamp -= 3 * 60 * MIN + MIN;
                    c.checked_stamp = Some(c.stamp);
                    c.checked_kind = Some(Kind::Decision);
                    c.checked_at = c.stamp + 15 * MIN;
                },
                Err(Skip::AlreadyChecked),
            ),
            (
                "checked before the last activity",
                |c| c.checked_stamp = Some(c.stamp - MIN),
                Ok(()),
            ),
        ];
        for (name, edit, want) in cases {
            let mut c = cand();
            edit(&mut c);
            assert_eq!(decide(&c, &s, now), want, "{name}");
        }
        let c = cand();
        assert_eq!(
            decide(
                &c,
                &Settings {
                    enabled: false,
                    ..s.clone()
                },
                now
            ),
            Err(Skip::Disabled)
        );
        let mut gate = Gate::default();
        assert!(gate.may_start(1_000_000));
        gate.starts.push(1_000_000);
        assert!(
            !gate.may_start(1_000_000 + MIN_GAP_MS - 1),
            "too soon after the last check"
        );
        assert!(gate.may_start(1_000_000 + MIN_GAP_MS));
        gate.starts = (0..MAX_PER_HOUR)
            .map(|i| 1_000_000 + i * MIN_GAP_MS)
            .collect();
        let full = 1_000_000 + MAX_PER_HOUR * MIN_GAP_MS;
        assert!(
            !gate.may_start(full),
            "a dozen checks in the hour, however few chats there are"
        );
        assert!(
            gate.may_start(1_000_000 + 3_600_000 + 1),
            "the oldest has aged out"
        );
        let verdict = |needs, priority, kind| Verdict {
            needs,
            reason: "r".into(),
            priority,
            next_step: String::new(),
            kind,
        };
        for (name, v, want) in [
            (
                "a yes with no kind is a decision",
                verdict(true, None, None),
                (true, Some("decision")),
            ),
            (
                "a stall",
                verdict(true, None, Some(Kind::Stalled)),
                (true, Some("stalled")),
            ),
            (
                "a decision",
                verdict(true, Some(Priority::High), Some(Kind::Decision)),
                (true, Some("decision")),
            ),
            (
                "a wait never needs the person",
                verdict(true, None, Some(Kind::Waiting)),
                (false, Some("waiting")),
            ),
            (
                "a priority of none needs nobody",
                verdict(true, Some(Priority::None), Some(Kind::Decision)),
                (false, None),
            ),
            (
                "a no with no kind",
                verdict(false, None, None),
                (false, None),
            ),
            (
                "a no that was a stall",
                verdict(false, None, Some(Kind::Stalled)),
                (false, None),
            ),
        ] {
            assert_eq!(stored(&v), want, "{name}");
        }
        let eager = Settings { delay_ms: 0, ..s };
        let said = |p, r: &str, n: &str| {
            display_reason(&Verdict {
                needs: true,
                reason: r.into(),
                priority: p,
                next_step: n.into(),
                kind: None,
            })
        };
        assert_eq!(said(None, "It failed.", ""), "It failed.");
        assert_eq!(
            said(Some(Priority::High), "It failed.", " Rerun the test. "),
            "It failed. Next: Rerun the test.",
            "the priority is its own field, not part of the line"
        );
        assert_eq!(
            (
                Priority::High.as_str(),
                Priority::Normal.as_str(),
                Priority::None.as_str()
            ),
            (Some("high"), Some("normal"), None)
        );
        assert_eq!(said(Some(Priority::Normal), "Ask.", ""), "Ask.");
        assert_eq!(Priority::parse(" High "), Some(Priority::High));
        assert_eq!(Priority::parse("urgent"), None);
        assert_eq!(
            [" Stalled ", "waiting", "decision", "other"].map(|k| Kind::parse(k).map(Kind::as_str)),
            [Some("stalled"), Some("waiting"), Some("decision"), None]
        );
        assert_eq!(
            decide(&c, &eager, c.stamp),
            Ok(()),
            "a zero delay checks at once"
        );
    }
}
