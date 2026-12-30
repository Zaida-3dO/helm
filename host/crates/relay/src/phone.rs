//! What only the hub's Remote page and the phone app ask of a PC: start a new chat, and read one
//! long message whole. The gate ([`crate::gate::admit_remote`]) has checked the arguments.

use crate::client::ToolFailure;
use crate::exec::{refused, Wiring};
use crate::gate;
use helm_chats::store::Boards;
use helm_chats::submit::{host_send_as, HostSend};
use helm_chats::types::SubmissionOrigin;
use helm_core::db::Database;
use serde_json::{json, Value};

/// How long a new chat's `requestKey` is remembered: a phone on a bad line asks again, and must
/// find the chat it already started.
const KEY_KEPT_MS: i64 = 10 * 60_000;
/// The most new chats one person may start this way in [`KEY_KEPT_MS`].
const MAX_NEW: i64 = 20;
/// The most of one message a whole read answers with (bytes).
const MAX_WHOLE: usize = 200 * 1024;

/// Held while a chat is started, so the same request sent twice at once makes one chat.
#[derive(Default)]
pub struct Started(tokio::sync::Mutex<()>);

/// The chats started lately: when, for whom, the phone's key and the answer it got. In the
/// database, so a restart between the two tries does not make a second chat.
pub(crate) fn init(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS phone_started (
             id INTEGER PRIMARY KEY,
             profile_id TEXT NOT NULL,
             key TEXT NOT NULL,
             answer TEXT NOT NULL,
             at INTEGER NOT NULL
         );",
    )
}

/// `app_create_chat` from the phone: a chat of that person's own, on the board they named, else
/// their Telegram one, else the default, whose first message is their words in the page's frame. It notifies like any chat
/// they start themselves, and hangs under no other.
pub async fn create_chat(
    w: &Wiring,
    started: &Started,
    person: Option<&str>,
    args: &Value,
) -> Result<Value, ToolFailure> {
    let s = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let db = w
        .services
        .get::<Database>()
        .ok_or_else(|| refused("Helm's database is not available."))?;
    let ops = w
        .tools
        .ops()
        .ok_or_else(|| refused("Helm is still starting; try again in a moment."))?;
    let rt = w
        .services
        .get::<helm_chats::ChatRuntime>()
        .ok_or_else(|| refused("Helm's chats are not available."))?;
    let profile = crate::people::profile_for(&db, person).map_err(refused)?;
    // Held until the chat is there.
    let _one = started.0.lock().await;
    let now = helm_core::now_ms();
    let key = s("requestKey").unwrap_or_default().to_owned();
    let (known, lately): (Option<String>, i64) = db
        .write(|tx| {
            use rusqlite::OptionalExtension;
            tx.execute(
                "DELETE FROM phone_started WHERE at < ?1 OR at > ?2",
                [now - KEY_KEPT_MS, now],
            )?;
            let known = tx
                .query_row(
                    "SELECT answer FROM phone_started WHERE profile_id = ?1 AND key = ?2 AND key <> ''",
                    [&profile.id, &key],
                    |r| r.get(0),
                )
                .optional()?;
            let lately = tx.query_row(
                "SELECT COUNT(*) FROM phone_started WHERE profile_id = ?1",
                [&profile.id],
                |r| r.get(0),
            )?;
            Ok::<_, rusqlite::Error>((known, lately))
        })
        .map_err(|_| refused("Helm's database could not be read."))?;
    if let Some(answer) = known.and_then(|a| serde_json::from_str(&a).ok()) {
        return Ok(answer);
    }
    if lately >= MAX_NEW {
        return Err(refused(
            "Many chats were just started from the phone; try again in a few minutes.",
        ));
    }

    let boards = Boards::of(&w.services);
    // With no project named, the board Telegram chats go to, so all of a person's chats from
    // away from the desk sit together.
    let telegram_board = w
        .services
        .get::<helm_core::profile::Profile>()
        .and_then(|p| {
            let paths = crate::people::telegram_paths(&p.dir, &profile.id);
            let file = crate::telegram::load_file(&paths.policy);
            crate::telegram::board_for(&p.dir, &profile.id, &file)
        });
    let (board, folder) = db
        .snapshot(|tx| {
            let board = match s("projectId") {
                Some(b) => Some(b.to_owned()),
                None => match telegram_board {
                    // One that was closed or removed since must not stop the chat.
                    Some(b)
                        if boards
                            .board(tx, &b)?
                            .is_some_and(|x| !x.archived && !x.closed && !x.stale) =>
                    {
                        Some(b)
                    }
                    _ => boards.default_board(tx)?,
                },
            };
            let folder = match &board {
                Some(b) => boards.board(tx, b)?.and_then(|b| b.folder_path),
                None => None,
            };
            Ok::<_, rusqlite::Error>((board, folder))
        })
        .map_err(|_| refused("The project could not be looked up."))?;
    let folder = match folder {
        Some(f) => f,
        // A board with no folder of its own: the chat runs in one kept for this person's phone.
        None => {
            let dir = w
                .services
                .get::<helm_core::profile::Profile>()
                .map(|p| p.dir.join("phone").join(&profile.id))
                .ok_or_else(|| refused("Helm is still starting; try again in a moment."))?;
            std::fs::create_dir_all(&dir)
                .map_err(|_| refused("The folder for the new chat could not be made."))?;
            crate::sink::plain_path(&dir)
        }
    };
    let mut create = json!({ "cwd": folder, "profileId": profile.id });
    if let Some(b) = board {
        create["boardId"] = json!(b);
    }
    let chat = ops
        .invoke("chat_create", create)
        .await
        .map_err(|e| refused(e.message))?;
    let id = chat["id"].as_str().unwrap_or_default().to_owned();
    let sent = async {
        let mut title = chat["title"].as_str().unwrap_or_default().to_owned();
        if let Some(t) = s("title") {
            ops.invoke("chat_rename", json!({ "chatId": id, "title": t }))
                .await
                .map_err(|e| e.message)?;
            title = t.to_owned();
        }
        ops.invoke(
            "profiles_assign_chats",
            json!({ "chatIds": [&id], "profileId": profile.id }),
        )
        .await
        .map_err(|e| e.message)?;
        db.write(|tx| helm_chats::starter::mark_person(tx, &id))
            .map_err(|e| e.to_string())?;
        // The hub stamps a call with a person only when it knows them: the frame says no more.
        let named = person.map(|_| profile.name.as_str());
        let text = gate::remote_frame(named, args["message"].as_str().unwrap_or_default());
        let from = db
            .snapshot(|tx| {
                let phone = (helm_chats::sender::PHONE, "Phone");
                Ok::<_, rusqlite::Error>(helm_chats::sender::person(tx, &profile.id, phone))
            })
            .map_err(|e| e.to_string())?;
        host_send_as(
            &rt,
            HostSend {
                chat_id: &id,
                submission_id: &uuid::Uuid::new_v4().to_string(),
                text: &text,
                origin: SubmissionOrigin::OtherChat,
                page: None,
                kind: None,
                wait: None,
            },
            from.as_ref(),
        )
        .map_err(|e| e.message)?;
        Ok::<_, String>(title)
    }
    .await;
    let title = match sent {
        Ok(t) => t,
        Err(e) => {
            // Its first message never went in: nobody asked for an empty chat.
            let _ = ops.invoke("chat_archive", json!({ "chatId": id })).await;
            let _ = ops.invoke("chat_delete", json!({ "chatId": id })).await;
            return Err(refused(e));
        }
    };
    let answer = json!({ "chatId": id, "title": title, "link": format!("helm://chats/{id}") });
    let kept = db.write(|tx| {
        tx.execute(
            "INSERT INTO phone_started(profile_id, key, answer, at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![profile.id, key, answer.to_string(), now],
        )
    });
    if let Err(e) = kept {
        log::warn!("a chat started from the phone could not be noted: {e}");
    }
    Ok(answer)
}

/// `app_read_chat` with `messageId`: that one message whole, up to [`MAX_WHOLE`]. A chat another
/// PC runs is read from this PC's copy.
pub fn whole_message(w: &Wiring, chat: &str, message: i64) -> Result<Value, ToolFailure> {
    use rusqlite::OptionalExtension;
    let db = w
        .services
        .get::<Database>()
        .ok_or_else(|| refused("Helm's database is not available."))?;
    let found: Option<(String, String, String, i64)> = db
        .snapshot(|tx| {
            let here = tx
                .query_row(
                    "SELECT c.title, m.role, m.text, m.timestamp FROM messages m
                     JOIN chats c ON c.id = m.chat_id
                     WHERE m.chat_id = ?1 AND m.id = ?2 AND m.active = 1
                       AND m.role IN ('user', 'assistant')",
                    rusqlite::params![chat, message],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            if here.is_some() {
                return Ok::<_, rusqlite::Error>(here);
            }
            let copy: Option<(String, String)> = tx
                .query_row(
                    "SELECT c.record, r.row FROM mirror_rows r
                     JOIN mirror_chats c ON c.chat_id = r.chat_id
                     WHERE r.chat_id = ?1 AND r.row_id = ?2",
                    rusqlite::params![chat, message],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(copy.and_then(|(record, row)| {
                let record: Value = serde_json::from_str(&record).ok()?;
                let row: Value = serde_json::from_str(&row).ok()?;
                let role = row["role"].as_str()?;
                matches!(role, "user" | "assistant").then(|| {
                    (
                        record["title"].as_str().unwrap_or_default().to_owned(),
                        role.to_owned(),
                        row["text"].as_str().unwrap_or_default().to_owned(),
                        row["timestamp"].as_i64().unwrap_or(0),
                    )
                })
            }))
        })
        .map_err(|_| refused("The message could not be looked up."))?;
    let (title, role, text, at) =
        found.ok_or_else(|| refused("There is no such message in that chat on this PC."))?;
    let mut end = text.len().min(MAX_WHOLE);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut m = json!({
        "messageId": message,
        "link": format!("helm://chats/{chat}/messages/{message}"),
        "role": role,
        "text": &text[..end],
        "at": at,
    });
    if end < text.len() {
        m["truncated"] = json!(true);
    }
    Ok(json!({ "chat": { "id": chat, "title": title }, "messages": [m] }))
}
