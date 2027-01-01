//! The send paths: chat sends, host sends for automated prompts, the in-flight actions, model
//! changes and the restart continuation. Every send starts a turn or joins one at once.
//!
//! These run on the blocking pool (most under `maintenance`), write the database, then hand the
//! actor a command. The draft is never touched by a refused send.

use crate::actor::Cmd;
use crate::runtime::ChatRuntime;
use crate::send_behavior;
use crate::session_log::{self, RowWrite};
use crate::store;
use crate::types::*;
use helm_ipc::ApiError;
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::json;

/// The fixed restart-continuation prompt, in Helm's own words.
pub const CONTINUATION_TEXT: &str = "Helm was restarted while you were working on this task, so \
your last turn was cut short, and any helper you had running has ended. Before you carry on, check \
the current state (files, branches, running processes and any command or helper you had started) and do not repeat an action that may already \
have completed. Then continue the task.";

/// The continuation for a chat that was working when Helm updated itself: the generic guidance,
/// naming the versions so the chat knows what changed under it.
pub fn update_continuation_text(from: &str, now: &str) -> String {
    format!(
        "Helm was updated from {from} to {now} and restarted while you were working, so your last \
         turn was cut short, and any helper you had running has ended. Before you carry on, check \
         the current state (files, branches, running processes and any command or helper you had started) and do not repeat an action that may \
         already have completed. Then continue the task."
    )
}

/// The note for the chat that started the update. Its turn ended with the app, so it is told what
/// happened, and whether the update took (the running version is still `from` when it did not).
pub fn update_caller_text(from: &str, to: &str, now: &str) -> String {
    if now != from {
        format!(
            "You started a Helm update. Helm has restarted: it was {from} and now runs {now}. Run \
             app_update check to confirm the version, then carry on with your task. Check the \
             current state first, and do not run the install again."
        )
    } else {
        format!(
            "You started a Helm update to {to}, but Helm restarted on {now}, so the update did not \
             take. Run app_update check and tell the person what it reports; do not run the \
             install again in this turn."
        )
    }
}

/// The transcript line beside an update note: `caller` for the chat that started the update.
pub fn update_context_text(from: &str, now: &str, caller: bool) -> String {
    if caller && now == from {
        format!("Helm restarted on {now} without the update; this chat started the update, so it was told.")
    } else if caller {
        format!("Helm updated from {from} to {now} and restarted; this chat started the update, so it was told.")
    } else {
        format!("Helm updated from {from} to {now} and restarted; this chat was working, so it was asked to carry on.")
    }
}

/// The transcript line beside the generic restart continuation.
const CONTINUATION_CONTEXT: &str =
    "Helm restarted; this chat was working, so it was asked to check its state and continue.";

fn sql(e: rusqlite::Error) -> ApiError {
    ApiError::internal(e.to_string())
}

fn chat_status(
    tx: &Transaction<'_>,
    chat_id: &str,
) -> rusqlite::Result<Option<(ChatStatus, bool)>> {
    tx.query_row(
        "SELECT status, archived FROM chats WHERE id = ?1",
        [chat_id],
        |r| {
            Ok((
                ChatStatus::parse(&r.get::<_, String>(0)?),
                r.get::<_, bool>(1)?,
            ))
        },
    )
    .optional()
}

/// One new submission for [`insert_submission`]: every field is required.
pub(crate) struct NewSubmission<'a> {
    pub id: &'a str,
    pub chat_id: &'a str,
    pub text: &'a str,
    pub mode: SubmissionMode,
    pub state: SubmissionState,
    pub origin: SubmissionOrigin,
    pub priority: Option<&'a str>,
    /// The kind of a chat-to-chat send or a note Helm wrote ([`MessageKind`]); none for the
    /// user's own sends.
    pub kind: Option<MessageKind>,
    pub now: i64,
}

/// The hidden line that goes with a message a login link was taken out of.
fn link_line(text: &str) -> Option<String> {
    use helm_core::share_link::{CHAT_LINE, PLACEHOLDER};
    text.contains(PLACEHOLDER).then(|| CHAT_LINE.to_owned())
}

/// The one internal send path: every submission is written here.
pub(crate) fn insert_submission(
    tx: &Transaction<'_>,
    s: &NewSubmission<'_>,
) -> rusqlite::Result<()> {
    let NewSubmission {
        id,
        chat_id,
        text,
        mode,
        state,
        origin,
        priority,
        kind,
        now,
        ..
    } = *s;
    // Every send takes links out before it gets here; one that did not is refused, not stored.
    if helm_core::share_link::contains(text) {
        return Err(rusqlite::Error::ToSqlConversionFailure(
            "a login link must be taken out of a message before it is saved".into(),
        ));
    }
    tx.execute(
        "INSERT INTO submissions(id, chat_id, text, mode, state, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, chat_id, text, store::mode_str(mode), store::state_str(state), now],
    )?;
    tx.execute(
        "INSERT INTO submission_meta(submission_id, origin, priority, kind) VALUES (?1, ?2, ?3, ?4)",
        params![id, origin.as_str(), priority, kind.map(MessageKind::as_str)],
    )?;
    crate::starter::wrote(tx, chat_id, origin)?;
    // The user writing in the chat (here or on another of their devices) answers anything its
    // agent flagged for them.
    if matches!(
        origin,
        SubmissionOrigin::Typed | SubmissionOrigin::Answer | SubmissionOrigin::Remote
    ) {
        crate::flags::clear(tx, chat_id)?;
    }
    Ok(())
}

/// Put `text` into the chat's draft as a newer revision (`max(now, prev + 1)`), after any draft
/// already there. The composer picks it up from the `chat` event.
pub(crate) fn text_to_draft(
    tx: &Transaction<'_>,
    chat_id: &str,
    text: &str,
) -> rusqlite::Result<i64> {
    let (draft, rev): (String, i64) = tx.query_row(
        "SELECT draft, draft_revision FROM chats WHERE id = ?1",
        [chat_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let next = helm_core::now_ms().max(rev + 1);
    let merged = if draft.trim().is_empty() {
        text.to_owned()
    } else {
        format!("{draft}\n\n{text}")
    };
    tx.execute(
        "UPDATE chats SET draft = ?1, draft_revision = ?2, updated_at = ?3 WHERE id = ?4",
        params![merged, next, helm_core::now_ms(), chat_id],
    )?;
    Ok(next)
}

/// Tell the window and the devices that watch this PC that a chat's record changed (another
/// crate changed a column of it, such as its profile or who it is shared with).
pub fn announce_chat(rt: &ChatRuntime, chat_id: &str) {
    emit_chat(rt, chat_id);
}

pub(crate) fn emit_chat(rt: &ChatRuntime, chat_id: &str) -> Option<ChatRecord> {
    let rev = rt.clock().next();
    let chat = rt
        .db()
        .snapshot(|t| store::get_chat(t, chat_id, rev))
        .ok()
        .flatten()?;
    rt.sh.events.emit(
        ChatEvent::Chat {
            chat: Box::new(chat.clone()),
        }
        .to_app_event(),
    );
    Some(chat)
}

/// Tell the UI what is in flight for this chat: sent but not yet read by Claude, or left over
/// and recoverable.
pub(crate) fn emit_pending(rt: &ChatRuntime, chat_id: &str) {
    let rev = rt.clock().next();
    if let Ok(pending) = rt.db().snapshot(|t| store::pending(t, chat_id)) {
        rt.sh.events.emit(
            ChatEvent::Pending {
                chat_id: chat_id.to_owned(),
                revision: rev,
                pending,
            }
            .to_app_event(),
        );
    }
}

/// Keep the English of a message typed in another language beside it.
pub(crate) fn keep_english(
    tx: &rusqlite::Transaction<'_>,
    submission_id: &str,
    english: Option<&TypedEnglish>,
) -> rusqlite::Result<()> {
    let Some(e) = english
        .filter(|e| !e.text.trim().is_empty() && e.text.len() <= store::MAX_SUBMISSION_BYTES)
    else {
        return Ok(());
    };
    tx.execute(
        "UPDATE submission_meta SET english = ?2, english_rough = ?3 WHERE submission_id = ?1",
        params![submission_id, e.text, e.rough],
    )?;
    Ok(())
}

/// `chat_send`. `context` is the registered panel-context builder,
/// called only for a composer send that carries a `context` payload.
pub fn chat_send(
    rt: &ChatRuntime,
    mut a: ChatSendArgs,
    context: Option<&crate::seams::SendContext>,
) -> Result<ChatSendResult, ApiError> {
    // Before the title, the naming model or anything else reads the words.
    rt.catch_links(&a.chat_id, &mut a.text);
    let origin = a.origin.unwrap_or_default();
    let attachments: Vec<String> = a.attachments.clone().unwrap_or_default();
    if a.text.trim().is_empty() && attachments.is_empty() {
        return Err(ApiError::bad_args("There is nothing to send."));
    }
    if a.text.len() > store::MAX_SUBMISSION_BYTES {
        return Err(ApiError::new(
            "too_large",
            "The message is larger than 2 MB; it is kept in the draft.",
        ));
    }
    let sid = uuid::Uuid::parse_str(&a.submission_id)
        .map_err(|_| ApiError::bad_args("submissionId must be a UUID."))?
        .to_string();
    let sb = rt
        .db()
        .snapshot(|t| {
            Ok::<_, rusqlite::Error>(send_behavior::resolve(
                helm_core::prefs::read(t, "sendBehavior").as_ref(),
            ))
        })
        .map_err(sql)?;
    let now = helm_core::now_ms();
    let gen = rt.context_gen(&a.chat_id);
    // A picture chat's message goes to the image model word for word: no rules, no startup
    // instructions and no panel context ride it, and its own lane makes the picture.
    let picture = rt
        .db()
        .snapshot(|t| crate::pictures::is_picture_chat(t, &a.chat_id))
        .unwrap_or(false);
    // What the chat should hear since its start: rules that arrived, changed or stopped applying.
    // This is a peek (it marks nothing) and it reads files, so it runs before the write lock;
    // `mark_message_sent` follows only once this send's write commits.
    let rule_note = if picture {
        None
    } else {
        helm_skills::triggers::message_note(&rt.sh.cfg.profile_dir, &a.chat_id, gen.0, now)
    };
    let payload = a
        .context
        .as_ref()
        .filter(|_| origin == SendOrigin::Composer && !picture);
    if payload.is_some() && context.is_none() {
        log::warn!("chat {}: a context payload arrived but no context builder is registered; sent without it", a.chat_id);
    }
    enum Out {
        Repeat(Submission),
        New(Submission, bool, Option<(bool, crate::titles::Parked)>),
    }
    let mut cleared: Vec<String> = Vec::new();
    let out = rt
        .db()
        .write(|tx| {
            if let Some(existing) = store::get_submission(tx, &sid)? {
                return Ok(Ok(Out::Repeat(existing)));
            }
            let Some((status, archived)) = chat_status(tx, &a.chat_id)? else {
                return Ok(Err(crate::ops::not_found()));
            };
            if archived {
                return Ok(Err(ApiError::new("refused", "This chat is archived; your message is kept in the draft.")));
            }
            if status == ChatStatus::Stopping {
                return Ok(Err(ApiError::new("refused", "This chat is stopping; your message is kept, send it again in a moment.")));
            }
            let busy = status.is_busy();
            // Nothing here refuses a start for being one chat too many: the message is saved
            // and handed to the chat, and the queue's gate at the turn open decides whether it
            // starts now or waits (and at most `max_active` chats work at once anyway — the
            // runaway guard lives in the gate, where a held start is visible).
            // What Send means: idle, always a prompt; busy, the action or the mode.
            // A picture chat makes one picture per message, in order: a message sent while it
            // works simply waits its turn.
            let (mode, state, priority) = if !busy || picture {
                (SubmissionMode::Prompt, SubmissionState::Saved, None)
            } else {
                let action = match a.action {
                    SendAction::Default => match sb.mode {
                        SendMode::Asap => SendAction::Steer,
                        SendMode::Interrupt => SendAction::Now,
                    },
                    other => other,
                };
                match action {
                    SendAction::Now if status != ChatStatus::Starting => {
                        (SubmissionMode::Prompt, SubmissionState::Saved, Some("now"))
                    }
                    // A turn still starting is never interrupted: the message steers into it.
                    _ => (SubmissionMode::Steer, SubmissionState::Saved, None),
                }
            };
            let title_job = crate::titles::wants_job(tx, &a.chat_id)?;
            let block = match (payload, context) {
                (Some(p), Some(b)) => match b.0.build(tx, &a.chat_id, p, gen) {
                    Ok(block) => Some(block),
                    Err(r) => {
                        crate::titles::release_claim(tx, &a.chat_id)?;
                        return Ok(Err(ApiError::from(r)));
                    }
                },
                _ => None,
            };
            insert_submission(
                tx,
                &NewSubmission {
                    id: &sid,
                    chat_id: &a.chat_id,
                    text: &a.text,
                    mode,
                    state,
                    origin: origin.into(),
                    priority,
                    kind: a.kind,
                    now,
                },
            )?;
            // A person wrote or chose this at this PC.
            if matches!(origin, SendOrigin::Composer | SendOrigin::Page) {
                crate::sender::record_here(tx, &sid, &a.chat_id, now)?;
            }
            if origin == SendOrigin::Composer {
                keep_english(tx, &sid, a.english.as_ref())?;
            }
            if origin == SendOrigin::Page {
                // A page's send keeps the words it wants on its card beside the origin, so the
                // transcript can name the page again after a reload. Long ones are cut short
                // rather than refused: the card is a label, not the message.
                if let Some(t) = a.page_title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                    let t: String = t.chars().take(240).collect();
                    tx.execute(
                        "UPDATE submission_meta SET page_title = ?2 WHERE submission_id = ?1",
                        params![sid, t],
                    )?;
                }
                if let Some(o) = a.page_overview.as_deref().map(str::trim).filter(|o| !o.is_empty()) {
                    let o: String = o.chars().take(2000).collect();
                    tx.execute(
                        "UPDATE submission_meta SET page_overview = ?2 WHERE submission_id = ?1",
                        params![sid, o],
                    )?;
                }
            }
            if !attachments.is_empty() {
                if let Err(r) = crate::attachments::link(tx, &a.chat_id, &sid, &attachments)? {
                    // Undo the submission: nothing of this send is kept but the draft.
                    tx.execute("DELETE FROM submissions WHERE id = ?1", [&sid])?;
                    crate::titles::release_claim(tx, &a.chat_id)?;
                    return Ok(Err(ApiError::from(r)));
                }
            }
            // The panel-context block, then the section naming the files, folders and
            // chats attached by reference; both ride the prompt as context, not as the user's text.
            let refs = if attachments.is_empty() {
                Vec::new()
            } else {
                crate::attachments::refs_for(tx, &sid)?
            };
            let startup = if picture {
                None
            } else {
                startup_context(rt, tx, &a.chat_id, &sid, now)?
            };
            if let Some(n) = &rule_note {
                rules_row(tx, rt, &a.chat_id, &sid, &n.row, now)?;
            }
            let context_text: Vec<String> = [
                startup,
                rule_note.as_ref().map(|n| n.context.clone()),
                block.map(|b| b.text),
                crate::attachments::refs_section(&refs),
                link_line(&a.text),
            ]
            .into_iter()
            .flatten()
            .collect();
            if !context_text.is_empty() {
                tx.execute(
                    "INSERT INTO submission_context(submission_id, text) VALUES (?1, ?2)",
                    params![sid, context_text.join("\n\n")],
                )?;
            }
            // The fallback title: the first non-blank line, at most 72
            // characters, replacing only "New chat" and never a manual title.
            crate::titles::write_fallback(
                tx,
                &a.chat_id,
                TypedEnglish::or(&a.english, &a.text),
            )?;
            // Clear the draft unless the composer has saved a newer one meanwhile. A send from a
            // button, a notification or a quick reply never touches the draft.
            if origin == SendOrigin::Composer {
                tx.execute(
                    "UPDATE chats SET draft = '', draft_revision = max(?1, draft_revision + 1), updated_at = ?1
                     WHERE id = ?2 AND draft_revision <= ?3",
                    params![now, a.chat_id, a.draft_revision],
                )?;
                // A roll over hands the unsent draft to the successor and archives the old chat,
                // and an archived chat is refused above. So this only acts for an old session the
                // person has restored and sends from again: the words sent must not stay behind
                // in the successor as a second copy, so the carried draft goes when it is the
                // very text just sent.
                cleared = clear_carried_draft(tx, &a.chat_id, &a.text, now)?;
            }
            let sub = store::get_submission(tx, &sid)?.expect("just inserted");
            Ok(Ok(Out::New(sub, true, title_job)))
        })
        .map_err(sql)??;
    let submission = match out {
        Out::Repeat(s) => s,
        Out::New(s, dispatch, title_job) => {
            if dispatch && picture {
                crate::pictures::dispatch(rt, &a.chat_id);
            } else if dispatch {
                // Could not hand it over (refused now, or a send soon that never fit): undo,
                // keep the text for the user.
                let undo = {
                    let (rt, chat, id, text) =
                        (rt.clone(), a.chat_id.clone(), s.id.clone(), s.text.clone());
                    move || {
                        let _ = rt.db().write(|tx| {
                            // Only while it is still waiting: never undo a message the chat took.
                            let n = tx.execute(
                                "UPDATE submissions SET state = 'rejected' WHERE id = ?1                                  AND state = 'saved'",
                                [&id],
                            )?;
                            if n == 1 {
                                // Its images and files go back to the composer with the text.
                                crate::attachments::unlink(tx, &id)?;
                                text_to_draft(tx, &chat, &text)?;
                            }
                            // A naming run this send claimed but never started goes back to
                            // waiting, for the next send to run.
                            crate::titles::release_claim(tx, &chat)?;
                            Ok::<_, rusqlite::Error>(())
                        });
                        emit_chat(&rt, &chat);
                        emit_pending(&rt, &chat);
                    }
                };
                let later = undo.clone();
                if let Err(e) =
                    rt.command_soon(&a.chat_id, Cmd::Dispatch(s.id.clone()), move |_| later())
                {
                    undo();
                    return Err(e);
                }
            }
            emit_pending(rt, &a.chat_id);
            if let Some((forked, parked)) = title_job {
                // The job is made from the person's own words: lines Helm put in front of the
                // message (the PC it was typed on, the phone's notes) never name the chat. A
                // retry reads the conversation so far, not this send's words: the send after a
                // naming that missed is usually a short reply, and the miss was Helm's, not
                // the chat's.
                let body = match parked {
                    crate::titles::Parked::None => {
                        crate::titles::job(crate::titles::unframed(s.for_agent()), None, forked)
                    }
                    _ => crate::titles::retry_job(rt, &a.chat_id, s.for_agent(), forked),
                };
                crate::titles::start(rt, &a.chat_id, body);
            }
            if let Some(n) = &rule_note {
                // The write committed and the send went over: those rules will not ride again.
                helm_skills::triggers::mark_message_sent(&a.chat_id, n);
            }
            s
        }
    };
    for id in &cleared {
        emit_chat(rt, id);
    }
    let chat = emit_chat(rt, &a.chat_id).ok_or_else(crate::ops::not_found)?;
    Ok(ChatSendResult { submission, chat })
}

/// Empty the draft that a roll over carried from `chat` to its successor when it is exactly
/// the text `chat` has just sent (ignoring the blank space around it). Returns the successors
/// whose draft was emptied.
pub(crate) fn clear_carried_draft(
    tx: &Transaction<'_>,
    chat: &str,
    sent: &str,
    now: i64,
) -> rusqlite::Result<Vec<String>> {
    let held: Vec<(String, String)> = {
        let mut st = tx.prepare(
            "SELECT c.id, c.draft FROM chats c
             JOIN chat_succession s ON s.chat_id = c.id
             WHERE s.predecessor_id = ?1 AND c.draft <> ''",
        )?;
        let rows = st.query_map([chat], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut cleared = Vec::new();
    for (id, draft) in held {
        if draft.trim() == sent.trim() {
            tx.execute(
                "UPDATE chats SET draft = '', draft_revision = max(?1, draft_revision + 1), updated_at = ?1
                 WHERE id = ?2",
                params![now, id],
            )?;
            cleared.push(id);
        }
    }
    Ok(cleared)
}

/// A send made by the host for something other than the user's own typing: a cross-chat message
/// (origin `other_chat`) or an app note (origin `app`). Never counts as consent and never
/// follows the user's send behaviour. Idempotent per `submission_id`. The message goes to Claude
/// at once: an idle chat starts a turn with it; a working chat takes it in at the running turn's
/// next tool boundary.
pub struct HostSend<'a> {
    pub chat_id: &'a str,
    pub submission_id: &'a str,
    pub text: &'a str,
    pub origin: SubmissionOrigin,
    /// For origin `page` brought in from another PC: the page's name and short summary, kept
    /// with the message so its card shows there too.
    pub page: Option<(&'a str, &'a str)>,
    /// The kind of this message ([`MessageKind`]): the kind a chat-to-chat send carries, or the
    /// specific kind of a note written inside Helm. None for sends that name no kind.
    pub kind: Option<MessageKind>,
    /// For a `wait-finished` note about a chat: the watched chat's id and title, stored beside
    /// the message so the transcript's compact line can name it without its id.
    pub wait: Option<(&'a str, &'a str)>,
}

/// Cut a display label to at most `chars` characters (a card label, not the message).
fn clip(s: &str, chars: usize) -> String {
    s.chars().take(chars).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostSent {
    /// Saved, and handed to the chat now (idle: a prompt; busy: a steer). `false` with a
    /// [`Self::held_reason`] means it is saved but waiting.
    pub delivered: bool,
    /// `Some` when the message was saved but kept from its chat on purpose: one sentence saying
    /// why (today: a graphics-card hold has this chat's model busy). It goes over by itself when
    /// that reason passes — see [`flush_held`].
    pub held_reason: Option<String>,
    /// The same, as the person who wrote is told it on their phone or a speaker.
    pub held_words: Option<String>,
}

/// Whether a GPU hold is on right now. A chat on a local model server must not be woken while
/// one runs: its message is saved and waits, and the `helm-localmodels` service hands it over
/// when the hold ends (released, run out, or its owner's chat ended).
pub(crate) fn gpu_hold_on(rt: &ChatRuntime) -> bool {
    rt.local_models().is_some_and(|l| l.gpu_hold().is_some())
}

/// Why a host send is saved but not handed over yet.
enum Held {
    /// A GPU hold is on the card.
    Card(crate::local::GpuHold),
    /// A picture is being made, and this automatic send would load a local text model mid-picture.
    Picture(String),
    /// Another local text model has the card: a chat on a different local server is working, or
    /// an older automatic send to one waits for the card first. This send's model would have to
    /// load beside it, which the card has no room for.
    Busy(String),
}

impl Held {
    /// The reason for the agent that sent, and for the person who wrote.
    fn words(self) -> (String, String) {
        match self {
            Held::Card(hold) => (hold.held_note(), hold.person_words()),
            Held::Picture(s) | Held::Busy(s) => {
                let person = format!("{s} Your message goes by itself then.");
                (s, person)
            }
        }
    }
}

/// Whether a send of this origin comes from an automatic source rather than from a person: a
/// phone channel, a speaker, a schedule, another chat, the app itself (a finished wait, the
/// restart continuation) or a page. A person's own sends (typed here or on another of their
/// devices, an action, a reply from a notification, an answer to a question card) are never held:
/// the composer warns them instead.
fn automatic(origin: SubmissionOrigin) -> bool {
    matches!(
        origin,
        SubmissionOrigin::Telegram
            | SubmissionOrigin::Voice
            | SubmissionOrigin::Speaker
            | SubmissionOrigin::Schedule
            | SubmissionOrigin::OtherChat
            | SubmissionOrigin::App
            | SubmissionOrigin::Page
    )
}

/// Whether the chat runs on a text model on this PC's graphics card.
fn local_text_chat(rt: &ChatRuntime, chat_id: &str) -> bool {
    rt.db()
        .snapshot(|tx| {
            tx.query_row(
                &format!(
                    "SELECT {} FROM chats WHERE id = ?1",
                    crate::local::on_card_sql("provider")
                ),
                params![chat_id],
                |r| r.get::<_, bool>(0),
            )
            .optional()
        })
        .ok()
        .flatten()
        .unwrap_or(false)
}

/// The reason a host send of `origin`, made now, must wait: `Some` when `chat_id` runs on a local
/// model server and a GPU hold is on, or the send comes from an automatic source and the card is
/// taken (a picture is being made, or another local text model is working). Only host sends are
/// asked (a typed send warns the person instead, in the composer).
fn hold_waiting(rt: &ChatRuntime, chat_id: &str, origin: SubmissionOrigin) -> Option<Held> {
    hold_for(rt, chat_id, Some(origin), helm_core::now_ms())
}

/// Whether an automatic send to `chat_id` would have to wait for the graphics card now.
pub(crate) fn card_taken(rt: &ChatRuntime, chat_id: &str) -> bool {
    hold_waiting(rt, chat_id, SubmissionOrigin::App).is_some()
}

/// What the person typed and nobody has read goes back to their draft, oldest first, its images
/// and files with it.
pub(crate) fn typed_to_draft(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<()> {
    let typed: Vec<(String, String)> = {
        let mut st = tx.prepare(
            "SELECT s.id, s.text FROM submissions s
             LEFT JOIN submission_meta m ON m.submission_id = s.id
             WHERE s.chat_id = ?1 AND s.state = 'saved' AND COALESCE(m.origin, 'typed') = 'typed'
             ORDER BY s.created_at, s.id",
        )?;
        let rows = st.query_map([chat_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (id, text) in typed {
        tx.execute(
            "UPDATE submissions SET state = 'rejected' WHERE id = ?1",
            [&id],
        )?;
        crate::attachments::unlink(tx, &id)?;
        text_to_draft(tx, chat_id, &text)?;
    }
    Ok(())
}

/// Whether a saved message of `chat_id` must stay where it is right now: the chat is a picture
/// chat (its lane owns its saved messages), or it runs on a local model server while a GPU hold is
/// on or a picture is being made (whoever sent it), or its oldest saved message is an automatic
/// one waiting for another local text model to finish. A hand-over again (the maintenance tick,
/// Send again) asks this, so it never loads a model a hold keeps off the card; the end of the
/// hold, the picture or the other chat's turn hands the message over instead. A person's own
/// saved message never waits for another chat's turn: that could keep it back for hours.
pub(crate) fn kept_back(rt: &ChatRuntime, chat_id: &str) -> bool {
    let picture = rt
        .db()
        .snapshot(|t| crate::pictures::is_picture_chat(t, chat_id))
        .unwrap_or(false);
    if picture || hold_for(rt, chat_id, None, helm_core::now_ms()).is_some() {
        return true;
    }
    let oldest: Option<(String, i64)> = rt
        .db()
        .snapshot(|t| {
            t.query_row(
                "SELECT COALESCE(m.origin, ''), s.created_at FROM submissions s
                 LEFT JOIN submission_meta m ON m.submission_id = s.id
                 WHERE s.chat_id = ?1 AND s.state = 'saved'
                 ORDER BY s.created_at, s.rowid LIMIT 1",
                [chat_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
        })
        .ok()
        .flatten();
    oldest.is_some_and(|(origin, at)| {
        let origin = SubmissionOrigin::parse(&origin);
        automatic(origin) && hold_for(rt, chat_id, Some(origin), at).is_some()
    })
}

/// [`hold_waiting`] for a send of `origin` made at `at`, or for any saved message when `origin` is
/// `None` (a GPU hold and a picture keep back every saved message; another model's turn keeps
/// back only an automatic one, so it is not asked then).
fn hold_for(
    rt: &ChatRuntime,
    chat_id: &str,
    origin: Option<SubmissionOrigin>,
    at: i64,
) -> Option<Held> {
    let local = rt.local_models()?;
    let (provider, model, status): (String, String, String) = rt
        .db()
        .snapshot(|tx| {
            tx.query_row(
                "SELECT COALESCE(provider, ''), COALESCE(model, ''), status FROM chats WHERE id = ?1",
                [chat_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
        })
        .ok()
        .flatten()?;
    let picture = provider == crate::local::PICTURE_PROVIDER;
    if !picture && !crate::local::on_card(&provider) {
        return None;
    }
    if let Some(hold) = local.gpu_hold() {
        return Some(Held::Card(hold));
    }
    if picture {
        return None;
    }
    if origin.is_none_or(automatic) && local.picture_in_progress() {
        let name = local.label(&provider, &model);
        return Some(Held::Picture(crate::pictures::wait_sentence(rt, &name)));
    }
    // A chat in the middle of its own turn has its model loaded already: a send to it is read
    // there and loads nothing.
    let working = matches!(status.as_str(), "starting" | "running" | "stopping");
    if !origin.is_some_and(automatic) || working {
        return None;
    }
    if let Some(busy) = local.card_busy(chat_id, &provider) {
        return Some(Held::Busy(format!(
            "Waiting for {} to finish answering in {} before loading {}.",
            busy.model,
            busy.title,
            local.label(&provider, &model)
        )));
    }
    // Two chats taking turns on the loaded model would keep the card for ever: a send to it waits
    // behind an older automatic send that is waiting for the card on another server.
    waiting_first(rt, chat_id, &provider, at).map(|title| {
        let name = local.label(&provider, &model);
        Held::Busy(format!(
            "Waiting for {title} to have its turn on the graphics card first, before loading {name}."
        ))
    })
}

/// SQL: the saved message `s` of chat `c` is not one a chat that has failed keeps back. A chat
/// waiting for its next try keeps every message to that, and one left to the person keeps what it
/// had already tried. Nothing hands such a message over for the card, so it does not go first
/// either.
const NOT_KEPT_BY_FAILURE_SQL: &str = "NOT (c.status = 'interrupted' AND EXISTS(
         SELECT 1 FROM chat_failures f WHERE f.chat_id = c.id
         AND (f.state = 'retrying'
              OR (f.state IN ('left', 'known') AND f.last_at >= s.created_at))))";

/// How long an automatic send waiting for the card goes first: past this, a send to the busy
/// model no longer waits behind it, so one that is stuck for another reason never holds the
/// loaded model's chats back for good.
const GOES_FIRST_MS: i64 = 10 * 60 * 1000;

/// The title of the chat whose automatic send, saved before `at` and not yet handed over, waits
/// for the card on a local text server other than `provider`, if one does. The chat must be quiet:
/// a working chat's saved message is waiting for its own turn, not for the card.
fn waiting_first(rt: &ChatRuntime, chat_id: &str, provider: &str, at: i64) -> Option<String> {
    let rows: Vec<(String, String, String)> = rt
        .db()
        .snapshot(|tx| {
            let mut st = tx.prepare(&format!(
                "SELECT c.id, c.title, COALESCE(m.origin, '') FROM submissions s
                 JOIN chats c ON c.id = s.chat_id
                 LEFT JOIN submission_meta m ON m.submission_id = s.id
                 WHERE s.state = 'saved' AND c.archived = 0 AND c.id <> ?1
                   AND {} AND c.provider <> ?2
                   AND c.status NOT IN ('starting', 'running', 'stopping')
                   AND s.created_at < ?3 AND s.created_at >= ?4
                   AND {NOT_KEPT_BY_FAILURE_SQL}
                 ORDER BY s.created_at, s.rowid",
                crate::local::on_card_sql("c.provider")
            ))?;
            let rows = st.query_map(params![chat_id, provider, at, at - GOES_FIRST_MS], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default();
    rows.into_iter()
        .find(|(_, _, origin)| automatic(SubmissionOrigin::parse(origin)))
        .map(|(id, title, _)| if title.trim().is_empty() { id } else { title })
}

/// Hand over everything kept from its chat for the card: saved submissions of local-model chats,
/// oldest first across every chat. Never runs while a hold is on — the `helm-localmodels` service
/// calls it when one ends, and the last picture lane to end calls it too. An automatic send whose
/// chat would still have to wait for another model stays saved, and so does one for a different
/// server than an automatic send handed over just before it in the same pass (both would want the
/// card at once). Asking for a second hand-over of a message is harmless: the actor only sends a
/// row still saved. Returns how many were handed over.
pub fn flush_held(rt: &ChatRuntime) -> usize {
    flush(rt, false)
}

/// A turn of a chat on a local model ended, however it ended: hand over the automatic sends that
/// waited for the card meanwhile (only those of quiet chats; nothing else is touched).
pub(crate) fn turn_ended_on_card(rt: &ChatRuntime) -> usize {
    flush(rt, true)
}

/// The maintenance tick: an automatic send to a chat on a local model that has been saved since
/// before `before` missed its hand-over (no turn, hold or picture ended since it was held, as
/// after a restart), so what waits for the card is handed over now.
pub(crate) fn hand_over_missed(rt: &ChatRuntime, before: i64) {
    if rt.local_models().is_none() {
        return;
    }
    let missed = rt.db().snapshot(|tx| {
        tx.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM submissions s JOIN chats c ON c.id = s.chat_id
                 WHERE s.state = 'saved' AND c.archived = 0 AND s.created_at <= ?1
                   AND {}
                   AND c.status NOT IN ('starting', 'running', 'stopping'))",
                crate::local::on_card_sql("c.provider")
            ),
            params![before],
            |r| r.get::<_, bool>(0),
        )
    });
    if missed.unwrap_or(false) {
        turn_ended_on_card(rt);
    }
}

fn flush(rt: &ChatRuntime, card_only: bool) -> usize {
    if gpu_hold_on(rt) {
        return 0;
    }
    // While a picture is being made, text chats keep waiting (the last picture lane to end calls
    // this again); a picture chat's own messages still go to its lane.
    let picture_busy = rt.local_models().is_some_and(|l| l.picture_in_progress());
    type Row = (String, String, String, i64, String, String);
    let rows: Vec<Row> = match rt.db().write(|tx| {
        // Exactly what the host-send and start-up gates leave behind: saved messages of chats on
        // local servers. Any other saved row of such a chat (a send cut off by a shutdown) was
        // waiting for a hand-over anyway, so it goes too. Not what a chat that just failed has
        // tried already: that keeps to its own waits, or two chats failing on one server would
        // start each other again without end.
        let mut st = tx.prepare(&format!(
            "SELECT s.chat_id, s.id, COALESCE(m.origin, ''), s.created_at,
                    COALESCE(c.provider, ''), c.status
             FROM submissions s
             JOIN chats c ON c.id = s.chat_id
             LEFT JOIN submission_meta m ON m.submission_id = s.id
             WHERE s.state = 'saved' AND c.archived = 0
               AND {}
               AND {NOT_KEPT_BY_FAILURE_SQL}
             ORDER BY s.created_at, s.rowid",
            crate::local::uses_card_sql("c.provider")
        ))?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    }) {
        Ok(rows) => rows,
        Err(e) => {
            log::warn!("held messages could not be listed for the card: {e}");
            return 0;
        }
    };
    let mut chats: Vec<String> = Vec::new();
    let mut handed_over = 0;
    // The server the first automatic send of this pass went to, and its chat: it has the card now.
    let mut claimed: Option<(String, String)> = None;
    for (chat, sid, origin, at, provider, status) in rows {
        let origin = SubmissionOrigin::parse(&origin);
        let picture = provider == crate::local::PICTURE_PROVIDER;
        let quiet = !matches!(status.as_str(), "starting" | "running" | "stopping");
        if card_only && (picture || !automatic(origin) || !quiet) {
            continue;
        }
        if picture {
            // A picture chat's lane takes every saved message of its chat itself.
            crate::pictures::dispatch(rt, &chat);
        } else if picture_busy {
            continue;
        } else {
            if automatic(origin) {
                if let Some(held) = hold_for(rt, &chat, Some(origin), at) {
                    if let Held::Busy(why) = held {
                        crate::pictures::show_wait(rt, &chat, &why);
                    }
                    continue;
                }
                if let Some((_, first)) = claimed.as_ref().filter(|(p, _)| *p != provider) {
                    // Its old line named a chat that has finished: say which one goes first now.
                    let title = rt
                        .db()
                        .snapshot(|t| store::get_chat(t, first, 0))
                        .ok()
                        .flatten()
                        .map(|c| c.title)
                        .filter(|t| !t.trim().is_empty())
                        .unwrap_or_else(|| "another chat".to_owned());
                    crate::pictures::show_wait(
                        rt,
                        &chat,
                        &format!(
                            "Waiting for {title} to have its turn on the graphics card first."
                        ),
                    );
                    continue;
                }
                claimed = Some((provider.clone(), chat.clone()));
            }
            crate::pictures::clear_wait(rt, &chat);
            if let Err(e) = rt.command(&chat, Cmd::Dispatch(sid)) {
                log::error!("chat {chat}: a message held for the card was not delivered: {e}");
            }
        }
        handed_over += 1;
        if !chats.contains(&chat) {
            chats.push(chat);
        }
    }
    for chat in &chats {
        emit_pending(rt, chat);
    }
    handed_over
}

/// One picture sent with a host send (a photo from the phone): checked and stored exactly like an
/// image attached in the composer.
pub struct HostImage<'a> {
    pub name: &'a str,
    pub mime: &'a str,
    pub bytes: &'a [u8],
}

/// Code of the error a host send answers when a picture is refused (its text says why), so the
/// caller can send the message again without it.
pub const IMAGE_REFUSED: &str = "image_refused";

/// One file sent with a host send (a document or recording from the phone): saved where the chat's
/// agent can read it, and attached by reference like a file the user attaches in the composer.
#[derive(Clone, Copy)]
pub struct HostFile<'a> {
    pub name: &'a str,
    pub bytes: &'a [u8],
}

/// Code of the error a host send answers when a file cannot be saved (its text says why), so the
/// caller can send the message again without its files.
pub const FILE_REFUSED: &str = "file_refused";

/// Forget pictures and files stored for a send that is not made after all.
fn drop_stored(
    tx: &Transaction<'_>,
    dir: &std::path::Path,
    ids: &[String],
) -> rusqlite::Result<()> {
    for id in ids {
        tx.execute("DELETE FROM chat_attachments WHERE id = ?1", [id])?;
        tx.execute("DELETE FROM chat_attachment_refs WHERE id = ?1", [id])?;
    }
    remove_stored_files(dir, ids);
    Ok(())
}

/// Delete the files (or folders) saved under `dir` for these attachment ids. A missing one is not
/// an error: this is also how a send that did not commit cleans up after itself.
fn remove_stored_files(dir: &std::path::Path, ids: &[String]) {
    for id in ids {
        let path = dir.join(id);
        let _ = if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
    }
}

/// What a host send finds before it stores anything.
enum Intake {
    /// Refused as it stands: the chat is gone, archived or stopping, or too many others work.
    Refused(ApiError),
    /// This submission id is recorded already. A row still unsent (the hand-off never ran, e.g. the
    /// host stopped first) is handed over now, so a caller retrying under one id heals instead of
    /// staying stuck; `hand_off` says so. An archived or stopping chat answers exactly as a new
    /// send to it would ("refused" / "busy"): a retrier like the consent upkeep must not read a
    /// retry that handed nothing over as a delivery, or a decision made while the chat was
    /// momentarily stopping is never sent again.
    Already { hand_off: bool },
    /// Free to store; whether the chat is working now (the message then steers it).
    Open { busy: bool },
}

fn host_intake(tx: &Transaction<'_>, s: &HostSend<'_>) -> rusqlite::Result<Intake> {
    let existing = store::get_submission(tx, s.submission_id)?;
    let Some((status, archived)) = chat_status(tx, s.chat_id)? else {
        return Ok(Intake::Refused(crate::ops::not_found()));
    };
    if archived {
        return Ok(Intake::Refused(ApiError::new(
            "refused",
            "That chat is archived.",
        )));
    }
    if status == ChatStatus::Stopping {
        return Ok(Intake::Refused(ApiError::new(
            "busy",
            "That chat is stopping; try again in a moment.",
        )));
    }
    if let Some(existing) = existing {
        return Ok(Intake::Already {
            hand_off: existing.state == SubmissionState::Saved,
        });
    }
    // Nothing is refused for being one chat too many: the message is stored and handed to
    // the chat, and the queue's gate at the turn open makes it wait — at most `max_active`
    // chats work at once is a rule of the gate now, where a held start shows in the queue.
    let busy = status.is_busy();
    Ok(Intake::Open { busy })
}

/// The attachment ids of the files a send has saved so far.
fn staged_ids(
    images: &[crate::attachments::StagedImage],
    files: &[crate::attachments::StagedFile],
) -> Vec<String> {
    images
        .iter()
        .map(|i| i.id.clone())
        .chain(files.iter().map(|f| f.id.clone()))
        .collect()
}

/// An attachment file this young may belong to a send that is still being made.
const ORPHAN_GRACE_MS: i64 = 60 * 60 * 1000;

/// Delete the files in `dir` that no attachment row names and that are older than
/// [`ORPHAN_GRACE_MS`]: what a send killed between writing its files and committing its rows left
/// behind. Only entries named like an attachment id are touched. The number removed.
pub fn sweep_orphan_attachments(
    db: &helm_core::db::Database,
    dir: &std::path::Path,
    now: i64,
) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let old: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let parsed = uuid::Uuid::parse_str(&name).ok()?;
            if parsed.to_string() != name {
                return None;
            }
            let modified = e.metadata().ok()?.modified().ok()?;
            let ms = modified
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|d| i64::try_from(d.as_millis()).ok())?;
            (now - ms >= ORPHAN_GRACE_MS).then_some(name)
        })
        .collect();
    if old.is_empty() {
        return 0;
    }
    let known: std::collections::HashSet<String> = match db.snapshot(|tx| {
        let mut st = tx
            .prepare("SELECT id FROM chat_attachments UNION SELECT id FROM chat_attachment_refs")?;
        let ids = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<std::collections::HashSet<String>, _>>()?;
        Ok::<_, rusqlite::Error>(ids)
    }) {
        Ok(ids) => ids,
        // Without the list nothing is known to be an orphan.
        Err(_) => return 0,
    };
    let orphans: Vec<String> = old.into_iter().filter(|n| !known.contains(n)).collect();
    remove_stored_files(dir, &orphans);
    orphans.len()
}

/// The attachments folders already swept in this process: the sweep runs once per folder, at the
/// first host send, which is soon after start-up.
static SWEPT: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

fn sweep_once(rt: &ChatRuntime, dir: &std::path::Path) {
    {
        let mut swept = SWEPT.lock().unwrap_or_else(|p| p.into_inner());
        if swept.iter().any(|d| d == dir) {
            return;
        }
        swept.push(dir.to_path_buf());
    }
    let (db, dir) = (rt.db().clone(), dir.to_path_buf());
    std::thread::spawn(move || {
        let n = sweep_orphan_attachments(&db, &dir, helm_core::now_ms());
        if n > 0 {
            log::info!("chats: removed {n} attachment file(s) no message owned");
        }
    });
}

pub fn host_send(rt: &ChatRuntime, s: HostSend<'_>) -> Result<HostSent, ApiError> {
    host_send_with_images(rt, s, &[])
}

/// [`host_send`] with pictures attached.
pub fn host_send_with_images(
    rt: &ChatRuntime,
    s: HostSend<'_>,
    images: &[HostImage<'_>],
) -> Result<HostSent, ApiError> {
    host_send_with_attachments(rt, s, images, &[])
}

/// [`host_send`] with pictures and files attached. The files are listed for the agent as the
/// composer's file references are.
pub fn host_send_with_attachments(
    rt: &ChatRuntime,
    s: HostSend<'_>,
    images: &[HostImage<'_>],
    files: &[HostFile<'_>],
) -> Result<HostSent, ApiError> {
    host_send_inner(rt, s, images, files, None, None, None)
}

/// [`host_send_with_attachments`] for a message a person typed on another device, with what their
/// side panel attached to it (`context`): the block is written here, where the chat's files are.
/// `now` is their Send now: a working turn is interrupted, as for a send made here.
pub fn host_send_from_device(
    rt: &ChatRuntime,
    s: HostSend<'_>,
    images: &[HostImage<'_>],
    files: &[HostFile<'_>],
    context: Option<(&serde_json::Value, &crate::seams::SendContext)>,
    now: bool,
    from: Option<&SentBy>,
) -> Result<HostSent, ApiError> {
    let mark = now.then_some(Mark::SendNow);
    host_send_inner(rt, s, images, files, mark, context, from)
}

/// [`host_send`] for words a person wrote somewhere else than this PC's composer: `from` says who
/// and where, and every PC that reads the chat shows it.
pub fn host_send_as(
    rt: &ChatRuntime,
    s: HostSend<'_>,
    from: Option<&SentBy>,
) -> Result<HostSent, ApiError> {
    host_send_inner(rt, s, &[], &[], None, None, from)
}

/// [`host_send`] for a note that itself says AFK is on: it is marked, so the AFK turn text is not
/// added to it a second time.
pub fn host_send_afk_note(rt: &ChatRuntime, s: HostSend<'_>) -> Result<HostSent, ApiError> {
    host_send_inner(rt, s, &[], &[], Some(Mark::AfkNote), None, None)
}

/// [`host_send`] for a message that comes again and again by itself (a repeating schedule's): the
/// turn it opens counts as work that started by itself, whatever chat it lands in
/// ([`crate::starter`]).
pub fn host_send_repeating(rt: &ChatRuntime, s: HostSend<'_>) -> Result<HostSent, ApiError> {
    host_send_inner(rt, s, &[], &[], Some(Mark::Repeats), None, None)
}

/// What a host send is marked as, beside its origin.
#[derive(Clone, Copy)]
enum Mark {
    AfkNote,
    Repeats,
    /// Not a note about the message but how it goes in: it interrupts a working turn.
    SendNow,
}

/// An exchange that already happened elsewhere, written into a chat as a plain transcript: the
/// words that were said, the words that were said back and, if any, one line on what was done
/// between them. Nothing is sent to Claude and no turn starts.
pub struct Exchange<'a> {
    pub chat_id: &'a str,
    /// Names the exchange: the same id again writes nothing. A UUID, like any submission id.
    pub submission_id: &'a str,
    pub text: &'a str,
    pub origin: SubmissionOrigin,
    /// A note shown between the two messages, when something was done in between.
    pub notice: Option<&'a str>,
    /// What was said back; blank writes no reply.
    pub reply: &'a str,
    /// When it began; the rows follow it by a millisecond each.
    pub at: i64,
}

/// Write an [`Exchange`] into a chat without running a model. Idempotent per `submission_id`:
/// `Ok(true)` when the rows were written now, `Ok(false)` when they already were. The chat
/// must exist and not be archived.
pub fn append_exchange(rt: &ChatRuntime, x: Exchange<'_>) -> Result<bool, ApiError> {
    // Before anything else reads any of the words said.
    let mut text = x.text.to_owned();
    let mut reply = x.reply.to_owned();
    let mut notice = x.notice.map(str::to_owned);
    rt.catch_links(x.chat_id, &mut text);
    rt.catch_links(x.chat_id, &mut reply);
    if let Some(n) = &mut notice {
        rt.catch_links(x.chat_id, n);
    }
    let x = Exchange {
        text: &text,
        reply: &reply,
        notice: notice.as_deref(),
        ..x
    };
    if x.text.trim().is_empty() {
        return Err(ApiError::bad_args("The message is empty."));
    }
    if x.text.len() > store::MAX_SUBMISSION_BYTES {
        return Err(ApiError::new("too_large", "The message is too large."));
    }
    let now = helm_core::now_ms();
    let artifacts = rt.sh.cfg.artifacts();
    let row = |key: String, role: &'static str, text: &str, at: i64, details: serde_json::Value| {
        RowWrite {
            source_key: key,
            role,
            text: text.to_owned(),
            thinking: String::new(),
            tool_name: None,
            tool_call_id: None,
            status: "complete",
            timestamp: at,
            details,
            entry_id: None,
            parent_id: None,
        }
    };
    let written = rt
        .db()
        .write(|tx| {
            let Some((_, archived)) = chat_status(tx, x.chat_id)? else {
                return Ok(Err(crate::ops::not_found()));
            };
            if archived {
                return Ok(Err(ApiError::new("refused", "That chat is archived.")));
            }
            if store::get_submission(tx, x.submission_id)?.is_some() {
                return Ok(Ok(false));
            }
            insert_submission(
                tx,
                &NewSubmission {
                    id: x.submission_id,
                    chat_id: x.chat_id,
                    text: x.text,
                    mode: SubmissionMode::Prompt,
                    state: SubmissionState::Complete,
                    origin: x.origin,
                    priority: None,
                    kind: None,
                    now,
                },
            )?;
            let mut rows = vec![row(
                format!("u:{}", x.submission_id),
                "user",
                x.text,
                x.at,
                json!({"submissionId": x.submission_id, "mode": SubmissionMode::Prompt, "origin": x.origin}),
            )];
            if let Some(n) = x.notice.map(str::trim).filter(|n| !n.is_empty()) {
                rows.push(row(
                    format!("c:exchange:{}", x.submission_id),
                    "context",
                    n,
                    x.at + 1,
                    json!({"contextKind": ContextKind::Notice}),
                ));
            }
            if !x.reply.trim().is_empty() {
                rows.push(row(
                    format!("a:exchange:{}", x.submission_id),
                    "assistant",
                    x.reply,
                    x.at + 2,
                    json!({"stopReason": "end_turn"}),
                ));
            }
            for r in &rows {
                session_log::upsert_row(tx, &artifacts, x.chat_id, r, rt.clock().next())?;
            }
            tx.execute(
                "UPDATE chats SET updated_at = ?1 WHERE id = ?2",
                params![now, x.chat_id],
            )?;
            Ok(Ok(true))
        })
        .map_err(sql)??;
    if written {
        rt.sh.events.emit(
            ChatEvent::Refresh {
                chat_id: x.chat_id.to_owned(),
            }
            .to_app_event(),
        );
        emit_chat(rt, x.chat_id);
    }
    Ok(written)
}

fn host_send_inner(
    rt: &ChatRuntime,
    s: HostSend<'_>,
    images: &[HostImage<'_>],
    files: &[HostFile<'_>],
    mark: Option<Mark>,
    context: Option<(&serde_json::Value, &crate::seams::SendContext)>,
    from: Option<&SentBy>,
) -> Result<HostSent, ApiError> {
    // Before anything else reads the words or the files.
    let mut text = s.text.to_owned();
    rt.catch_links(s.chat_id, &mut text);
    let cleaned: Vec<(usize, Vec<u8>)> = files
        .iter()
        .enumerate()
        .filter_map(|(i, f)| Some((i, rt.catch_file_links(s.chat_id, f.bytes)?)))
        .collect();
    let mut files = files.to_vec();
    for (i, bytes) in &cleaned {
        files[*i].bytes = bytes;
    }
    let files = files.as_slice();
    let s = HostSend { text: &text, ..s };
    // Pictures and files are content of their own: a send that carries them may have no text.
    if s.text.trim().is_empty() && images.is_empty() && files.is_empty() {
        return Err(ApiError::bad_args("The message is empty."));
    }
    if s.text.len() > store::MAX_SUBMISSION_BYTES {
        return Err(ApiError::new("too_large", "The message is too large."));
    }
    let now = helm_core::now_ms();
    // Rules that arrived, changed or stopped applying since this chat's start ride the message as
    // hidden context, as in a typed send. `context_gen` locks the actor map, so it is read here,
    // never inside the writer lock; and the note is only consumed once the write below commits.
    let gen = rt.context_gen(s.chat_id);
    // A picture chat's message goes to the image model word for word, with nothing riding it.
    let picture = rt
        .db()
        .snapshot(|t| crate::pictures::is_picture_chat(t, s.chat_id))
        .unwrap_or(false);
    let rule_note = if picture {
        None
    } else {
        helm_skills::triggers::message_note(&rt.sh.cfg.profile_dir, s.chat_id, gen.0, now)
    };
    // Look up the card's hold once: when this chat must wait for it, everything is still saved,
    // only not handed over. (A hold set between here and the write loses this send by a moment;
    // the next one is held. The actor takes what is saved anyway.)
    let waiting = hold_waiting(rt, s.chat_id, s.origin);
    let dir = rt.sh.cfg.profile_dir.join("attachments");
    sweep_once(rt, &dir);
    // Look first, with nothing written: a send that is refused as it stands, or already stored (the
    // hub sends a message again every 45 s until it is acknowledged), must not save its files.
    let mut staged_images = Vec::new();
    let mut staged_files = Vec::new();
    match rt.db().snapshot(|tx| host_intake(tx, &s)).map_err(sql)? {
        Intake::Refused(e) => return Err(e),
        Intake::Already { .. } => {}
        Intake::Open { .. } => {
            // The files are saved before the transaction, so a large write never holds the
            // writer lock; they are deleted again if the transaction does not commit.
            for img in images {
                match crate::attachments::stage_image(&dir, img.name, img.mime, img.bytes) {
                    Ok(st) => staged_images.push(st),
                    Err(r) => {
                        remove_stored_files(&dir, &staged_ids(&staged_images, &staged_files));
                        return Err(ApiError::new(IMAGE_REFUSED, r.message));
                    }
                }
            }
            for f in files {
                match crate::attachments::stage_file(&dir, f.name, f.bytes) {
                    Ok(st) => staged_files.push(st),
                    Err(r) => {
                        remove_stored_files(&dir, &staged_ids(&staged_images, &staged_files));
                        return Err(ApiError::new(FILE_REFUSED, r.message));
                    }
                }
            }
        }
    }
    let stored_by_this_send = std::cell::Cell::new(false);
    // Whether this send is a fresh chat's first message (or a fork's), and so starts a title job.
    let title_job = std::cell::Cell::new(None);
    let written: Result<Result<(bool, bool), ApiError>, rusqlite::Error> = rt.db().write(|tx| {
        // The same look again, now that nothing else can write: it may have changed.
        let busy = match host_intake(tx, &s)? {
            Intake::Refused(e) => return Ok(Err(e)),
            // Already recorded: it is handed to Claude now if that never happened.
            Intake::Already { hand_off } => return Ok(Ok((true, hand_off))),
            Intake::Open { busy } => busy,
        };
        // A turn still starting is never interrupted: the message steers into it.
        let interrupt = busy
            && !picture
            && matches!(mark, Some(Mark::SendNow))
            && !matches!(
                chat_status(tx, s.chat_id)?,
                Some((ChatStatus::Starting, _))
            );
        let (mode, state) = if busy && !picture && !interrupt {
            (SubmissionMode::Steer, SubmissionState::Saved)
        } else {
            (SubmissionMode::Prompt, SubmissionState::Saved)
        };
        // Before anything is recorded: a refusal here must leave nothing behind.
        let block = match context.filter(|_| !picture) {
            Some((payload, builder)) => match builder.0.build(tx, s.chat_id, payload, gen) {
                Ok(block) => Some(block.text),
                Err(r) => return Ok(Err(ApiError::from(r))),
            },
            None => None,
        };
        let mut ids = Vec::new();
        for st in &staged_images {
            ids.push(crate::attachments::record_image(tx, s.chat_id, st, now)?.id);
        }
        let mut refs = Vec::new();
        for st in &staged_files {
            let r = crate::attachments::record_file(tx, s.chat_id, st, now)?;
            ids.push(r.id.clone());
            refs.push(r);
        }
        // A message the host sends (another chat's, a schedule's, the phone's) names a fresh chat
        // exactly as a typed one does.
        title_job.set(crate::titles::wants_job(tx, s.chat_id)?);
        insert_submission(
            tx,
            &NewSubmission {
                id: s.submission_id,
                chat_id: s.chat_id,
                text: s.text,
                mode,
                state,
                origin: s.origin,
                priority: interrupt.then_some("now"),
                kind: s.kind,
                now,
            },
        )?;
        if let Some(from) = from {
            crate::sender::record(tx, s.submission_id, from, now)?;
        }
        crate::titles::write_fallback(tx, s.chat_id, s.text)?;
        let column = match mark {
            Some(Mark::AfkNote) => Some("afk_note"),
            Some(Mark::Repeats) => Some("repeats"),
            Some(Mark::SendNow) | None => None,
        };
        if let Some(column) = column {
            tx.execute(
                &format!("UPDATE submission_meta SET {column} = 1 WHERE submission_id = ?1"),
                [s.submission_id],
            )?;
        }
        if let Some((title, overview)) = s.page {
            tx.execute(
                "UPDATE submission_meta SET page_title = ?2, page_overview = ?3 WHERE submission_id = ?1",
                params![s.submission_id, clip(title, 240), clip(overview, 2000)],
            )?;
        }
        if let Some((chat_id, title)) = s.wait {
            tx.execute(
                "UPDATE submission_meta SET wait_chat = ?2 WHERE submission_id = ?1",
                params![
                    s.submission_id,
                    serde_json::to_string(&WatchedChat {
                        chat_id: chat_id.to_owned(),
                        title: clip(title, 512),
                    })
                    .unwrap_or_default()
                ],
            )?;
        }
        if !ids.is_empty() {
            if let Err(r) = crate::attachments::link(tx, s.chat_id, s.submission_id, &ids)? {
                tx.execute("DELETE FROM submissions WHERE id = ?1", [s.submission_id])?;
                crate::titles::release_claim(tx, s.chat_id)?;
                drop_stored(tx, &dir, &ids)?;
                let code = if refs.is_empty() {
                    IMAGE_REFUSED
                } else {
                    FILE_REFUSED
                };
                return Ok(Err(ApiError::new(code, r.message)));
            }
        }
        // The project's startup instructions, then the files listed for the agent beside the
        // prompt, as data.
        let startup = if picture {
            None
        } else {
            startup_context(rt, tx, s.chat_id, s.submission_id, now)?
        };
        if let Some(n) = &rule_note {
            rules_row(tx, rt, s.chat_id, s.submission_id, &n.row, now)?;
        }
        let context_text: Vec<String> = [
            startup,
            rule_note.as_ref().map(|n| n.context.clone()),
            block,
            crate::attachments::refs_section(&refs),
            link_line(s.text),
        ]
            .into_iter()
            .flatten()
            .collect();
        if !context_text.is_empty() {
            tx.execute(
                "INSERT INTO submission_context(submission_id, text) VALUES (?1, ?2)",
                params![s.submission_id, context_text.join("\n\n")],
            )?;
        }
        tx.execute(
            "UPDATE chats SET updated_at = ?1 WHERE id = ?2",
            params![now, s.chat_id],
        )?;
        stored_by_this_send.set(true);
        Ok(Ok((true, true)))
    });
    // A failed row, a failed commit, a refusal or a resend that raced in: the files this send
    // saved have no row, so they go.
    if !(stored_by_this_send.get() && matches!(written, Ok(Ok(_)))) {
        remove_stored_files(&dir, &staged_ids(&staged_images, &staged_files));
    }
    let out = written.map_err(sql)??;
    let (_, fresh) = out;
    if stored_by_this_send.get() {
        if let Some(n) = &rule_note {
            // The write committed: this note is spent for the chat's current context.
            helm_skills::triggers::mark_message_sent(s.chat_id, n);
        }
    }
    // A chat on a local model server is not woken while a GPU hold runs on the card: the message
    // is stored and waits, and goes over when the hold ends. The person's own sends are not
    // gated — the composer warns them instead.
    if fresh {
        match waiting.as_ref() {
            None => {
                if picture {
                    crate::pictures::dispatch(rt, s.chat_id);
                } else {
                    rt.command(s.chat_id, Cmd::Dispatch(s.submission_id.to_owned()))?;
                }
                emit_pending(rt, s.chat_id);
                emit_chat(rt, s.chat_id);
                if let (Some((forked, parked)), true) = (title_job.get(), stored_by_this_send.get())
                {
                    // As in a typed send: a retry reads the conversation so far, not this
                    // host-made message's words alone.
                    let body = match parked {
                        crate::titles::Parked::None => {
                            crate::titles::job(crate::titles::unframed(s.text), None, forked)
                        }
                        _ => crate::titles::retry_job(rt, s.chat_id, s.text, forked),
                    };
                    crate::titles::start(rt, s.chat_id, body);
                }
            }
            // The chat shows the message as waiting; the composer's hold line says why. A wait
            // for a picture shows on the chat's own status line, naming what it waits on.
            Some(Held::Card(_)) => emit_pending(rt, s.chat_id),
            // A wait for another model's turn shows the same way, naming the chat it waits for.
            Some(Held::Picture(why)) | Some(Held::Busy(why)) => {
                emit_pending(rt, s.chat_id);
                crate::pictures::show_wait(rt, s.chat_id, why);
            }
        }
        // An automatic message for a local text model needs the graphics card: a ComfyUI Helm
        // started gives it up once the pictures being made are done (one the user started stays).
        if automatic(s.origin) && local_text_chat(rt, s.chat_id) {
            crate::pictures::evict(rt);
        }
    }
    // As before: a stored send counts as delivered unless this one is left waiting for the card.
    // A resend of a message the chat already took is not "held" — it went over.
    let (held_reason, held_words) = waiting.filter(|_| fresh).map(Held::words).unzip();
    Ok(HostSent {
        delivered: held_reason.is_none(),
        held_reason,
        held_words,
    })
}

/// The project's startup instructions for a chat's first message: the hidden context to carry, with
/// its one visible transcript line written. Only a chat that has not started is offered them, and
/// the seam says whether this message is the one that carries them. A roll-over successor is told
/// which chat it continues.
fn startup_context(
    rt: &ChatRuntime,
    tx: &Transaction<'_>,
    chat_id: &str,
    submission_id: &str,
    now: i64,
) -> rusqlite::Result<Option<String>> {
    let Some(seam) = rt.sh.startup.get() else {
        return Ok(None);
    };
    let started: bool = tx.query_row(
        &format!(
            "SELECT {} FROM chats c WHERE c.id = ?1",
            crate::local::STARTED_SQL
        ),
        [chat_id],
        |r| r.get(0),
    )?;
    if started {
        return Ok(None);
    }
    let predecessor: Option<String> = tx
        .query_row(
            "SELECT predecessor_id FROM chat_succession WHERE chat_id = ?1",
            [chat_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(inj) = seam.first_send(tx, chat_id, submission_id, predecessor.as_deref())? else {
        return Ok(None);
    };
    let row = RowWrite {
        source_key: format!("c:startup:{submission_id}"),
        role: "context",
        text: inj.row,
        thinking: String::new(),
        tool_name: None,
        tool_call_id: None,
        status: "complete",
        timestamp: now,
        details: json!({"contextKind": "startup"}),
        entry_id: None,
        parent_id: None,
    };
    session_log::upsert_row(tx, &rt.sh.cfg.artifacts(), chat_id, &row, rt.clock().next())?;
    Ok(Some(inj.context))
}

/// The visible line naming a rule note: written the way [`startup_context`] writes its own, so the
/// transcript shows which rules arrived with this message and which stopped applying. The hidden
/// text itself rides the message in `submission_context`.
fn rules_row(
    tx: &Transaction<'_>,
    rt: &ChatRuntime,
    chat_id: &str,
    submission_id: &str,
    text: &str,
    now: i64,
) -> rusqlite::Result<()> {
    let row = RowWrite {
        source_key: format!("c:rules:{submission_id}"),
        role: "context",
        text: text.to_owned(),
        thinking: String::new(),
        tool_name: None,
        tool_call_id: None,
        status: "complete",
        timestamp: now,
        details: json!({"contextKind": ContextKind::Rules}),
        entry_id: None,
        parent_id: None,
    };
    session_log::upsert_row(tx, &rt.sh.cfg.artifacts(), chat_id, &row, rt.clock().next())?;
    Ok(())
}

/// The time to save a continuation under so that it goes ahead of what still waits in the chat:
/// that was sent into the turn it carries on.
pub(crate) fn ahead_of_waiting(
    tx: &Transaction<'_>,
    chat_id: &str,
    now: i64,
) -> rusqlite::Result<i64> {
    tx.query_row(
        "SELECT COALESCE(min(created_at) - 1, ?2) FROM submissions
         WHERE chat_id = ?1 AND state = 'saved'",
        params![chat_id, now],
        |r| r.get(0),
    )
}

/// Send the restart continuation (origin `harness`, a plain prompt: it never interrupts and never
/// follows the user's send mode) and drop the row, so it is sent once.
pub fn continuation(rt: &ChatRuntime, chat_id: &str) -> Result<(), ApiError> {
    continuation_with(
        rt,
        chat_id,
        CONTINUATION_TEXT,
        CONTINUATION_CONTEXT,
        "restart",
        true,
    )
}

/// Send a continuation prompt with its transcript line (`key` names the line's kind in its
/// source key) and drop the chat's continuation row, so nothing else is sent for it. With
/// `need_row` the chat must have had a row; without it the prompt goes to any existing chat that
/// is not archived (the chat that started an update is told even when it had no row).
pub fn continuation_with(
    rt: &ChatRuntime,
    chat_id: &str,
    text: &str,
    context: &str,
    key: &str,
    need_row: bool,
) -> Result<(), ApiError> {
    let sid = uuid::Uuid::new_v4().to_string();
    let now = helm_core::now_ms();
    let dispatch = rt
        .db()
        .write(|tx| {
            let n = tx.execute(
                "DELETE FROM restart_continuations WHERE chat_id = ?1",
                [chat_id],
            )?;
            if n == 0 && need_row {
                return Ok(None);
            }
            let Some((status, archived)) = chat_status(tx, chat_id)? else {
                return Ok(None);
            };
            if archived && !need_row {
                return Ok(None);
            }
            let busy = status.is_busy();
            // A chat already working is not made to wait: the prompt is read at its next boundary.
            let state = SubmissionState::Saved;
            let mode = if busy {
                SubmissionMode::Steer
            } else {
                SubmissionMode::Prompt
            };
            insert_submission(
                tx,
                &NewSubmission {
                    id: &sid,
                    chat_id,
                    text,
                    mode,
                    state,
                    origin: SubmissionOrigin::App,
                    priority: None,
                    now: ahead_of_waiting(tx, chat_id, now)?,
                    kind: None,
                },
            )?;
            let artifacts = rt.sh.cfg.artifacts();
            let row = RowWrite {
                source_key: format!("c:{key}:{sid}"),
                role: "context",
                text: context.to_owned(),
                thinking: String::new(),
                tool_name: None,
                tool_call_id: None,
                status: "complete",
                timestamp: now,
                details: json!({"contextKind": "restart"}),
                entry_id: None,
                parent_id: None,
            };
            session_log::upsert_row(tx, &artifacts, chat_id, &row, rt.clock().next())?;
            Ok(Some(()))
        })
        .map_err(sql)?;
    match dispatch {
        // A chat on a local server is not woken in the middle of a GPU hold: its continuation
        // stays saved and goes over with the other waiting messages when the hold ends.
        Some(()) if hold_waiting(rt, chat_id, SubmissionOrigin::App).is_some() => {
            log::info!("chat {chat_id}: restart continuation waits for the graphics card");
            emit_pending(rt, chat_id);
            Ok(())
        }
        Some(()) => rt.command(chat_id, Cmd::Dispatch(sid)),
        None => Ok(()),
    }
}

/// `submission_action`.
pub fn submission_action(
    rt: &ChatRuntime,
    a: SubmissionActionArgs,
) -> Result<SubmissionActionResult, ApiError> {
    let sub = rt
        .db()
        .snapshot(|t| store::get_submission(t, &a.submission_id))
        .map_err(sql)?
        .ok_or_else(|| ApiError::new("not_found", "That message is no longer waiting."))?;
    let chat = sub.chat_id.clone();
    let caps = rt
        .live_thread(&chat)
        .map(|t| t.capabilities)
        .unwrap_or_default();
    let taken_back = || {
        rt.db()
            .snapshot(|t| store::get_submission(t, &sub.id))
            .is_ok_and(|s| s.is_some_and(|s| s.state == SubmissionState::Withdrawn))
    };
    let take_to_draft = |rt: &ChatRuntime| -> Result<(), ApiError> {
        let taken = rt
            .db()
            .write(|tx| {
                // Claude may have read it, or it may have been handed over, since it was looked up.
                let n = tx.execute(
                    "UPDATE submissions SET state = 'withdrawn'
                     WHERE id = ?1 AND state NOT IN ('delivered', 'complete', 'withdrawn')
                       AND (state <> 'dispatching' OR ?2 <> 'saved')",
                    params![&sub.id, store::state_str(sub.state)],
                )?;
                if n > 0 {
                    // Its images and files wait in the composer again with the text.
                    crate::attachments::unlink(tx, &sub.id)?;
                    text_to_draft(tx, &chat, &sub.text)?;
                }
                Ok(n > 0)
            })
            .map_err(sql)?;
        if !taken {
            return Err(ApiError::new(
                "conflict",
                if taken_back() {
                    "That message was taken back already."
                } else {
                    "Claude has already read that message."
                },
            ));
        }
        emit_chat(rt, &chat);
        Ok(())
    };
    match (a.action, sub.state) {
        (SubmissionActionKind::Withdraw, SubmissionState::Accepted) => {
            if !caps.withdraw {
                return Err(ApiError::new(
                    "unsupported",
                    "This chat cannot take back a waiting message.",
                ));
            }
            let withdrawn = rt.handle().block_on(rt.ask(
                &chat,
                |reply| Cmd::Withdraw {
                    submission_id: sub.id.clone(),
                    reply,
                },
                std::time::Duration::from_secs(15),
            ))?;
            match withdrawn {
                Ok(true) => take_to_draft(rt)?,
                Ok(false) => {
                    return Err(ApiError::new(
                        "conflict",
                        if taken_back() {
                            "That message was taken back already."
                        } else {
                            "Claude has already read that message."
                        },
                    ))
                }
                Err(e) => return Err(ApiError::new("refused", e)),
            }
        }
        // Still waiting in Helm: nobody has it yet.
        (SubmissionActionKind::Withdraw, SubmissionState::Saved) => take_to_draft(rt)?,
        (SubmissionActionKind::Recover, SubmissionState::Uncertain | SubmissionState::Rejected) => {
            take_to_draft(rt)?
        }
        _ => {
            return Err(ApiError::new(
                "conflict",
                "That action does not apply to this message now.",
            ))
        }
    }
    emit_pending(rt, &chat);
    let submission = rt
        .db()
        .snapshot(|t| store::get_submission(t, &a.submission_id))
        .map_err(sql)?
        .ok_or_else(|| ApiError::internal("submission vanished"))?;
    Ok(SubmissionActionResult { submission })
}

/// A chat may change its model at any time, in either direction and between servers: the next
/// worker resumes the same session log and Claude Code binding, so the conversation — user
/// messages, replies, tool calls and their results — carries over. What still has to be said is
/// when the move shrinks the box: the most the target can hold is less than the chat runs in now
/// and the conversation does not fit it. The answer is then a roll over into a summary, not a
/// turn that will be cut off. A move to a box of the same size or a bigger one is never refused,
/// however full the chat is: the conversation already lives at that size, and a real overflow is
/// for the compaction that runs during the turn. A local model's box is the most it can hold
/// (see [`target_window`]), not the window its server runs with now: a conversation over that
/// window but under the most it can hold is compacted on its first turn there. `from` is the
/// chat's current model (one-string id, `None` for the default) and `to` the new model's.
fn check_model_capacity(
    rt: &ChatRuntime,
    chat_id: &str,
    from: Option<&str>,
    to: &str,
) -> Result<(), ApiError> {
    let started = rt
        .db()
        .snapshot(|t| {
            t.query_row(
                &format!(
                    "SELECT {} FROM chats c WHERE c.id = ?1",
                    crate::local::STARTED_SQL
                ),
                [chat_id],
                |r| r.get::<_, bool>(0),
            )
        })
        .map_err(sql)?;
    if !started {
        return Ok(());
    }
    let window = match target_window(rt, chat_id, to) {
        Some(w) => w,
        None => return Ok(()), // nothing trustworthy to compare against: no size rule applies
    };
    let current = target_window(rt, chat_id, from.unwrap_or("default"));
    let here = match rt
        .db()
        .snapshot::<_, rusqlite::Error>(|t| Ok(crate::turn_usage::context_reported_at(t, chat_id)))
        .ok()
        .flatten()
    {
        Some((n, _)) => n,
        // No turn has reported usage: nothing measured to refuse over.
        None => return Ok(()),
    };
    if !crate::turn_usage::switch_shrinks_past(current, window, here) {
        return Ok(());
    }
    let to = crate::local::words(rt.local_models(), to);
    Err(ApiError::new(
        "too_large",
        format!(
            "About {here} tokens are in this chat's context, and {to} can hold at most {window} tokens. Roll this chat over instead: a fresh chat on that model carries on from a hand-off summary. If a turn is running, the roll over can start once it ends."
        ),
    ))
}

/// The most context the chosen model can hold. A local model's is its ceiling
/// ([`crate::local::LocalModels::ceiling`]): the figure the user set, else the larger of its
/// training maximum and its server's window, asked afresh when the last answer is old; `None`
/// when nothing is known. A Claude model: the window Claude Code reported for it in this chat,
/// else Helm's own working figure ([`crate::turn_usage::chat_window`]).
fn target_window(rt: &ChatRuntime, chat_id: &str, model_id: &str) -> Option<u64> {
    match crate::local::split(model_id) {
        Some((server, model)) => rt.local_models().and_then(|l| l.ceiling(server, model)),
        None => rt
            .db()
            .snapshot::<_, rusqlite::Error>(|t| {
                Ok(crate::turn_usage::chat_window(t, chat_id, model_id))
            })
            .ok(),
    }
}

/// `chat_set_model`: store the choice, note it in the transcript (with the agent's stated reason
/// when an agent changed the model), drop any pending restart continuation (the chat changed), and
/// apply it at once when the chat is idle, otherwise from the running turn's next step — across
/// providers the relaunch carries the conversation.
pub fn chat_set_model(rt: &ChatRuntime, a: ChatSetModelArgs) -> Result<ChatRecord, ApiError> {
    if let Some(e) = a.effort.as_deref() {
        if !crate::catalogue::is_effort(e) {
            return Err(ApiError::bad_args(
                "Effort must be low, medium, high, xhigh or max.",
            ));
        }
    }
    let before = rt
        .db()
        .snapshot(|t| store::get_chat(t, &a.chat_id, 0))
        .map_err(sql)?
        .ok_or_else(crate::ops::not_found)?;
    let model = a.model.clone().filter(|m| Some(m) != before.model.as_ref());
    let effort = a
        .effort
        .clone()
        .filter(|e| Some(e) != before.effort.as_ref());
    if model.is_none() && effort.is_none() {
        return Ok(before);
    }
    // A local model id is stored as the server and the server's own model name.
    let (new_provider, new_name) =
        crate::local::columns(model.as_deref()).map_err(ApiError::bad_args)?;
    if let Some(server) = new_provider
        .as_ref()
        .filter(|p| p.as_str() != crate::local::PICTURE_PROVIDER)
    {
        if rt.local_models().is_some_and(|l| !l.knows(server)) {
            return Err(ApiError::bad_args(crate::paid::not_set_up(server)));
        }
    }
    // Picture models: a chat becomes a picture chat only before its conversation starts, and the
    // image model must be listed while image generation is on. A picture chat may move to a text
    // model at any time; the text model then hears the earlier rounds as reference.
    let was_picture = before
        .model
        .as_deref()
        .is_some_and(crate::local::is_picture_model);
    let to_picture = model.as_deref().is_some_and(crate::local::is_picture_model);
    if to_picture {
        if !was_picture && chat_started(rt, &a.chat_id)? {
            return Err(ApiError::new("refused", crate::pictures::TEXT_CHAT_REFUSAL));
        }
        let services = rt.sh.host.get().map(|h| h.ctx.services.clone());
        crate::pictures::check_model(services.as_deref(), model.as_deref())
            .map_err(ApiError::bad_args)?;
    }
    let carry = if was_picture && model.is_some() && !to_picture {
        // A Claude model can open the saved pictures; a local one gets the prompts only.
        let files = model
            .as_deref()
            .is_some_and(|m| crate::local::split(m).is_none());
        rt.db()
            .snapshot(|t| crate::pictures::carry_text(t, &a.chat_id, files))
            .map_err(sql)?
    } else {
        None
    };
    if let Some(m) = model.as_ref().filter(|_| !was_picture && !to_picture) {
        check_model_capacity(rt, &a.chat_id, before.model.as_deref(), m)?;
    }
    let reason = a
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(|r| r.chars().take(500).collect::<String>());
    // The last effort is kept under the model the picker shows: a chat on Claude Code's default
    // shows as the model the default stands for now, so it is kept under that.
    let effort_model = match a.model.as_deref().or(before.model.as_deref()) {
        None | Some("default") if a.effort.is_some() => {
            let cat = crate::catalogue::load(&rt.sh.cfg.profile_dir);
            let resolved = cat
                .models
                .into_iter()
                .find(|m| m.id == "default")
                .map(|m| m.resolves_to)
                .filter(|r| !r.is_empty());
            Some(resolved.unwrap_or_else(|| "default".to_owned()))
        }
        m => m.map(str::to_owned),
    };
    let now = helm_core::now_ms();
    let artifacts = rt.sh.cfg.artifacts();
    rt.db()
        .write(|tx| {
            if let Some(m) = &new_name {
                tx.execute(
                    "UPDATE chats SET model = ?1, provider = ?2, updated_at = ?3 WHERE id = ?4",
                    params![m, new_provider, now, a.chat_id],
                )?;
            }
            if let Some(e) = &effort {
                tx.execute(
                    "UPDATE chats SET thinking = ?1, updated_at = ?2 WHERE id = ?3",
                    params![e, now, a.chat_id],
                )?;
            }
            crate::runtime_settings::remember_model_effort(
                tx,
                &before.profile_id,
                effort_model.as_deref(),
                a.effort.as_deref(),
            );
            tx.execute(
                "DELETE FROM restart_continuations WHERE chat_id = ?1",
                [&a.chat_id],
            )?;
            if let Some(c) = &carry {
                crate::pictures::save_carry(tx, &a.chat_id, c)?;
            }
            let model_text = model.as_ref().map(|m| {
                let label = match (crate::local::split(m), crate::local::picture_split(m)) {
                    (Some((server, name)), _) if !crate::local::on_card(server) => {
                        let name = rt
                            .local_models()
                            .map_or_else(|| name.to_owned(), |l| l.label(server, name));
                        format!("Model changed to {name} (pay as you go)")
                    }
                    (Some((_, name)), _) => format!("Model changed to {name} (local)"),
                    (None, Some(id)) => crate::pictures::changed_label(rt, id),
                    (None, None) => format!("Model changed to {}", crate::catalogue::label(m)),
                };
                match &reason {
                    // An agent changed the model and said why: its reason rides on the notice row.
                    Some(r) => format!("{label} — {r}"),
                    None => label,
                }
            });
            for (kind, text) in [
                (model.as_ref().map(|_| ContextKind::ModelChange), model_text),
                (
                    effort.as_ref().map(|_| ContextKind::EffortChange),
                    effort.as_ref().map(|e| format!("Effort changed to {e}")),
                ),
            ] {
                if let (Some(kind), Some(text)) = (kind, text) {
                    let row = RowWrite {
                        source_key: format!("c:{}", uuid::Uuid::new_v4()),
                        role: "context",
                        text,
                        thinking: String::new(),
                        tool_name: None,
                        tool_call_id: None,
                        status: "complete",
                        timestamp: now,
                        details: json!({"contextKind": kind}),
                        entry_id: None,
                        parent_id: None,
                    };
                    session_log::upsert_row(tx, &artifacts, &a.chat_id, &row, rt.clock().next())?;
                }
            }
            Ok(())
        })
        .map_err(sql)?;
    if to_picture {
        // A picture chat has no worker: one started ahead of the first message goes.
        rt.retire(&a.chat_id);
    } else if rt.sh.actors.lock().unwrap().contains_key(&a.chat_id) {
        rt.command(&a.chat_id, Cmd::ApplyModel { model, effort })?;
    }
    rt.sh.events.emit(
        ChatEvent::Refresh {
            chat_id: a.chat_id.clone(),
        }
        .to_app_event(),
    );
    emit_chat(rt, &a.chat_id).ok_or_else(crate::ops::not_found)
}

/// Whether the chat's conversation has started: a turn ran, or it was forked from one that had.
fn chat_started(rt: &ChatRuntime, chat_id: &str) -> Result<bool, ApiError> {
    rt.db()
        .snapshot(|t| {
            t.query_row(
                &format!(
                    "SELECT {} FROM chats c WHERE c.id = ?1",
                    crate::local::STARTED_SQL
                ),
                [chat_id],
                |r| r.get::<_, bool>(0),
            )
        })
        .map_err(sql)
}

/// `chat_set_fast_mode`: store the chat's own pick for Claude Code's fast mode; `None` drops
/// the pick so the chat follows the new-chat default (Settings → Runtime) again. The value
/// reaches the chat's agent when its worker next starts — the launch writes it into the CLI's
/// settings — so a chat that is working keeps what it started with. Writing it never touches
/// `updated_at`: the bolt changes a setting, and an age bump would slide the chat up an
/// Activity-sorted sidebar (as for `chat_set_sidebar_state`). Only the `chat` event goes out, as
/// there: a `refresh` would drop the older pages the reader has scrolled up through.
pub fn chat_set_fast_mode(
    rt: &ChatRuntime,
    a: ChatSetFastModeArgs,
) -> Result<ChatRecord, ApiError> {
    let before = rt
        .db()
        .snapshot(|t| store::get_chat(t, &a.chat_id, 0))
        .map_err(sql)?
        .ok_or_else(crate::ops::not_found)?;
    if before.fast_mode == a.on {
        return Ok(before);
    }
    rt.db()
        .write(|tx| {
            tx.execute(
                "UPDATE chats SET fast_mode = ?1 WHERE id = ?2",
                params![a.on, a.chat_id],
            )
        })
        .map_err(sql)?;
    emit_chat(rt, &a.chat_id).ok_or_else(crate::ops::not_found)
}

/// `chat_set_sidebar_state`: store the chat's open-item state (which transcript cards are
/// opened, whether its sidebar row is expanded), so every PC viewing the chat shows the
/// same. The write merges field by field — a field left out keeps what the chat had, a
/// field sent replaces it whole (last write wins) — so the sidebar's toggle and the
/// transcript's cards never erase each other. `state: null` folds everything. Stored
/// canonically: folded defaults are left out, and a state with nothing open stores null.
/// Writing it never touches `updated_at`: opening a card is not activity, and an age or an
/// Activity re-sort on every chevron would reorder the list under the reader.
/// The `chat` event carries the new state to every window and paired PC. It must not raise a
/// `refresh`: that re-reads the newest page only, so opening a message far up would drop the
/// pages the reader scrolled through, that message with them.
pub fn chat_set_sidebar_state(
    rt: &ChatRuntime,
    a: ChatSetSidebarStateArgs,
) -> Result<ChatRecord, ApiError> {
    const MAX_CARDS: usize = 256;
    if let Some(s) = &a.state {
        if s.v != 1 {
            return Err(ApiError::bad_args(
                "Sidebar state version is not supported.",
            ));
        }
        if let Some(cards) = &s.open_cards {
            if cards.len() > MAX_CARDS {
                return Err(ApiError::bad_args("Too many opened cards."));
            }
            if cards.iter().any(|id| *id < 0) {
                return Err(ApiError::bad_args("Card ids must be positive."));
            }
        }
    }
    let before = rt
        .db()
        .snapshot(|t| store::get_chat(t, &a.chat_id, 0))
        .map_err(sql)?
        .ok_or_else(crate::ops::not_found)?;
    let merged = a.state.as_ref().and_then(|s| {
        let prev = before.sidebar_state.clone().unwrap_or_default();
        // Only `expanded: true` stores: folded is the default, so false is left out.
        let expanded = match s.expanded {
            Some(true) => Some(true),
            Some(false) => None,
            None => prev.expanded,
        };
        // An empty list is a real sentence: fold every card.
        let open_cards = s
            .open_cards
            .clone()
            .unwrap_or(prev.open_cards.clone().unwrap_or_default());
        let open_cards = (!open_cards.is_empty()).then_some(open_cards);
        let merged = SidebarState {
            v: 1,
            expanded,
            open_cards,
        };
        (merged.expanded.is_some() || merged.open_cards.is_some()).then_some(merged)
    });
    if before.sidebar_state == merged {
        return Ok(before);
    }
    // Canonical text: serde re-serialises, so an equivalent value stores identically and the
    // next equal write is a no-op.
    let stored = merged
        .as_ref()
        .map(|s| serde_json::to_string(s).expect("state serialises"));
    rt.db()
        .write(|tx| {
            tx.execute(
                "UPDATE chats SET sidebar_state = ?1 WHERE id = ?2",
                params![stored, a.chat_id],
            )
        })
        .map_err(sql)?;
    emit_chat(rt, &a.chat_id).ok_or_else(crate::ops::not_found)
}

/// Permission modes the composer's mode picker offers: the chip picks the mode for the next turn.
pub const PERMISSION_MODES: &[&str] = &["bypassPermissions", "default", "acceptEdits", "plan"];

/// A chat's pick, while Helm runs: the mode, and whether a worker has been given it yet.
#[derive(Clone, Debug)]
struct Pick {
    mode: String,
    delivered: bool,
}

/// The mode each chat's user picked. A worker that starts later (the first send, or after an idle
/// retire) gets a start line; without a pick a worker keeps its launch mode.
fn picks() -> &'static std::sync::Mutex<std::collections::HashMap<String, Pick>> {
    static PICKS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Pick>>> =
        std::sync::OnceLock::new();
    PICKS.get_or_init(Default::default)
}

/// The worker line that sets `mode`; the worker applies it before its next prompt.
pub fn permission_mode_line(mode: &str) -> serde_json::Value {
    json!({"type": "set_permission_mode", "mode": mode})
}

/// The start line for a chat whose user picked a mode: the mode to start its next worker in.
pub fn permission_start_line(chat_id: &str) -> Option<serde_json::Value> {
    let mut map = picks().lock().unwrap();
    let pick = map.get_mut(chat_id)?;
    pick.delivered = true;
    Some(permission_mode_line(&pick.mode))
}

/// The mode a chat's next worker will start in, when one was picked or carried over for it.
pub fn picked_mode(chat_id: &str) -> Option<String> {
    picks().lock().unwrap().get(chat_id).map(|p| p.mode.clone())
}

/// Starts a new chat in `mode` (the mode the user last picked elsewhere), unless it already has a
/// pick of its own. The first worker gets it as its start line.
pub fn seed_mode(chat_id: &str, mode: &str) {
    if !PERMISSION_MODES.contains(&mode) {
        return;
    }
    picks()
        .lock()
        .unwrap()
        .entry(chat_id.to_owned())
        .or_insert_with(|| Pick {
            mode: mode.to_owned(),
            delivered: false,
        });
}

/// A worker's `permission_mode_kept` line: after a pick, the mode the chat is really in (Claude Code
/// left plan mode, or refused the pick and stayed where it was); `None` drops a pick that never took.
/// The next worker starts there rather than re-entering the old pick. A pick the user made since,
/// not yet given to any worker, wins.
pub fn note_kept_mode(chat_id: &str, mode: Option<&str>) {
    let mut map = picks().lock().unwrap();
    let Some(pick) = map.get_mut(chat_id) else {
        return;
    };
    if !pick.delivered {
        return;
    }
    match mode.filter(|m| PERMISSION_MODES.contains(m)) {
        Some(m) => pick.mode = m.to_owned(),
        None => {
            map.remove(chat_id);
        }
    }
}

/// Registers the start line that carries a picked permission mode to every new worker, and the
/// handler for the worker's `permission_mode_kept` line.
pub fn register_worker_lines(l: &mut helm_hosttools::WorkerLines) {
    l.register_start_line(|chat_id, _| permission_start_line(chat_id));
    l.register_worker_line("permission_mode_kept", |ctx, v| {
        note_kept_mode(ctx.chat_id, v.get("mode").and_then(|m| m.as_str()));
    });
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatSetPermissionModeArgs {
    pub chat_id: String,
    pub mode: String,
    /// Leave the new-chat default alone: the pick is for this chat only (a pick from another
    /// device never changes what new chats here start in).
    #[serde(default)]
    pub chat_only: bool,
}

/// `chat_set_permission_mode`: remember the pick and tell a live worker, which applies it before
/// its next prompt (Claude Code's `set_permission_mode` control request). Answers `{mode}`.
pub fn chat_set_permission_mode(
    rt: &ChatRuntime,
    a: ChatSetPermissionModeArgs,
) -> Result<serde_json::Value, ApiError> {
    if !PERMISSION_MODES.contains(&a.mode.as_str()) {
        return Err(ApiError::bad_args(
            "Permission mode must be bypassPermissions, default, acceptEdits or plan.",
        ));
    }
    rt.db()
        .snapshot(|t| store::get_chat(t, &a.chat_id, 0))
        .map_err(sql)?
        .ok_or_else(crate::ops::not_found)?;
    // New chats start in the mode picked last, also after a restart.
    if !a.chat_only {
        rt.db()
            .write(|tx| crate::runtime_settings::save_default_permission_mode(tx, &a.mode))
            .map_err(sql)?;
    }
    // A chat with a live worker hears it now; otherwise its next worker gets it at start.
    let live_worker = rt
        .sh
        .actors
        .lock()
        .unwrap()
        .get(&a.chat_id)
        .is_some_and(|h| h.live.lock().unwrap().has_worker);
    picks().lock().unwrap().insert(
        a.chat_id.clone(),
        Pick {
            mode: a.mode.clone(),
            delivered: live_worker,
        },
    );
    if live_worker {
        rt.command(&a.chat_id, Cmd::WorkerLine(permission_mode_line(&a.mode)))?;
    }
    Ok(json!({"mode": a.mode}))
}
