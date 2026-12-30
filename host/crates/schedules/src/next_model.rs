//! The model a chat nobody sits in front of moves to when its own keeps failing: the next one
//! that can run now, from the list of the schedule that started the chat, else from the list in
//! Settings for where its last message came from. A chat the person is using keeps its model; one
//! made by another chat or a page, which no person has written in, takes the app's own list.

use crate::scheduler::SchedulesService;
use crate::types::Definition;
use helm_chats::failure::Fault;
use helm_chats::seams::NextModel;
use helm_chats::starter;
use helm_chats::types::{ChatSource, SubmissionOrigin};
use rusqlite::{OptionalExtension, Transaction};
use std::sync::Arc;

pub(crate) struct Lists {
    pub svc: Arc<SchedulesService>,
    /// The models Settings lists for a source.
    pub settings: Box<dyn Fn(ChatSource) -> Vec<String> + Send + Sync>,
}

impl NextModel for Lists {
    fn after(&self, chat_id: &str, tried: &[String], _fault: Fault) -> Option<String> {
        let (own, source, who, mine) = self
            .svc
            .db
            .snapshot(|tx| {
                let source = source_of(tx, chat_id)?;
                let own = match source {
                    ChatSource::Schedules => schedule_list(tx, chat_id)?,
                    _ => Vec::new(),
                };
                let who = starter::who(tx, chat_id, None, helm_core::now_ms())?;
                let mine = starter::a_person_wrote(tx, chat_id)?;
                Ok::<_, rusqlite::Error>((own, source, who, mine))
            })
            .map_err(|e| log::warn!("chat {chat_id}: no next model could be looked up: {e}"))
            .ok()?;
        let list = match source {
            ChatSource::App if mine => return None,
            _ if !own.is_empty() => own,
            _ => (self.settings)(source),
        };
        let able = |m: &str| self.svc.can_run.as_ref().is_none_or(|can| can(who, m));
        list.into_iter().find(|m| !tried.contains(m) && able(m))
    }
}

/// Where the chat's last message came from; Helm's own notes only carry on what came before them.
fn source_of(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<ChatSource> {
    let origin: Option<String> = tx
        .query_row(
            "SELECT m.origin FROM submissions s JOIN submission_meta m ON m.submission_id = s.id
             WHERE s.chat_id = ?1 AND m.origin <> 'app'
             ORDER BY s.created_at DESC, s.rowid DESC LIMIT 1",
            [chat_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match origin.as_deref().map(SubmissionOrigin::parse) {
        Some(SubmissionOrigin::Schedule) => ChatSource::Schedules,
        Some(SubmissionOrigin::Telegram) => ChatSource::Telegram,
        Some(SubmissionOrigin::Voice) => ChatSource::Voice,
        Some(SubmissionOrigin::Speaker) => ChatSource::Speakers,
        _ => ChatSource::App,
    })
}

/// The models of the schedule that started this chat. One that only writes into a chat somebody
/// made has none, and that chat's model is the person's pick.
fn schedule_list(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<Vec<String>> {
    let definition: Option<String> = tx
        .query_row(
            "SELECT s.definition FROM schedule_runs r JOIN schedules s ON s.id = r.schedule_id
             WHERE r.chat_id = ?1 AND r.started_chat = 1 ORDER BY r.started_at DESC LIMIT 1",
            [chat_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(definition
        .and_then(|d| serde_json::from_str::<Definition>(&d).ok())
        .map(|d| d.models.into_iter().map(|m| m.model).collect())
        .unwrap_or_default())
}
