//! The PC each chat's last message from another device was typed on, until one is typed here.
//!
//! Kept in the database, so a restart does not forget it, and under the first session of the
//! chat's roll-over stack, so every later session reads what an earlier one was told.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::serve::TypedOn;

/// How many chats' typing PCs are remembered; the oldest go first.
const TYPED_KEPT: i64 = 1024;

/// The furthest back a chain of sessions is followed before its stack is recorded.
const SESSIONS_BACK: usize = 50;

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS device_typed_on (
             chat_key    TEXT PRIMARY KEY,
             device_uid  TEXT NOT NULL,
             name        TEXT NOT NULL,
             at          INTEGER NOT NULL
         );",
    )
}

/// What a chat is remembered under: its stack, or the chat itself when no roll over touched it.
/// A successor still being started is not in the stack yet, only recorded after its predecessor.
fn key(conn: &Connection, chat_id: &str) -> String {
    let one = |sql: &str, id: &str| {
        conn.query_row(sql, [id], |r| r.get::<_, Option<String>>(0))
            .optional()
            .ok()
            .flatten()
            .flatten()
    };
    let mut at = chat_id.to_owned();
    for _ in 0..SESSIONS_BACK {
        if let Some(stack) = one("SELECT stack_id FROM chats WHERE id = ?1", &at) {
            return stack;
        }
        let before = one(
            "SELECT predecessor_id FROM chat_succession WHERE chat_id = ?1",
            &at,
        );
        match before {
            Some(before) => at = before,
            None => break,
        }
    }
    at
}

pub fn get(conn: &Connection, chat_id: &str) -> rusqlite::Result<Option<TypedOn>> {
    conn.query_row(
        "SELECT device_uid, name, at FROM device_typed_on WHERE chat_key = ?1",
        [key(conn, chat_id)],
        |r| {
            Ok(TypedOn {
                device_uid: r.get(0)?,
                name: r.get(1)?,
                at: r.get(2)?,
            })
        },
    )
    .optional()
}

pub fn set(tx: &Transaction<'_>, chat_id: &str, typed: &TypedOn) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO device_typed_on(chat_key, device_uid, name, at)
         VALUES (?1, ?2, ?3, ?4)",
        params![key(tx, chat_id), typed.device_uid, typed.name, typed.at],
    )?;
    tx.execute(
        "DELETE FROM device_typed_on WHERE chat_key IN
             (SELECT chat_key FROM device_typed_on ORDER BY at DESC LIMIT -1 OFFSET ?1)",
        [TYPED_KEPT],
    )?;
    Ok(())
}

/// Forget the chat's typing PC when it was noted before `before`.
pub fn clear(tx: &Transaction<'_>, chat_id: &str, before: i64) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM device_typed_on WHERE chat_key = ?1 AND at < ?2",
        params![key(tx, chat_id), before],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_typing_pc_outlasts_a_restart_and_a_roll_over() {
        let dir = std::env::temp_dir().join(format!("helm-typed-on-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("typed.db");
        let _ = std::fs::remove_file(&file);
        let typed = TypedOn {
            device_uid: "dev-2".to_owned(),
            name: "Laptop".to_owned(),
            at: 100,
        };
        {
            let mut conn = Connection::open(&file).unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute_batch(
                "CREATE TABLE chats (id TEXT PRIMARY KEY, stack_id TEXT);
                 CREATE TABLE chat_succession (chat_id TEXT PRIMARY KEY, predecessor_id TEXT);
                 INSERT INTO chats(id) VALUES ('a'), ('b'), ('other');",
            )
            .unwrap();
            init(&tx).unwrap();
            set(&tx, "a", &typed).unwrap();
            tx.commit().unwrap();
        }
        // Opened again, as after a restart.
        let mut conn = Connection::open(&file).unwrap();
        let tx = conn.transaction().unwrap();
        assert_eq!(get(&tx, "a").unwrap(), Some(typed.clone()));
        assert_eq!(get(&tx, "other").unwrap(), None);
        // A successor being started, then the finished roll over.
        tx.execute_batch("INSERT INTO chat_succession VALUES ('b', 'a');")
            .unwrap();
        assert_eq!(get(&tx, "b").unwrap(), Some(typed.clone()));
        tx.execute_batch("UPDATE chats SET stack_id = 'a' WHERE id IN ('a', 'b');")
            .unwrap();
        assert_eq!(get(&tx, "b").unwrap(), Some(typed.clone()));
        // Typed here later: forgotten for the whole stack. An older message changes nothing.
        clear(&tx, "b", 100).unwrap();
        assert!(get(&tx, "b").unwrap().is_some());
        clear(&tx, "b", 101).unwrap();
        assert_eq!(get(&tx, "a").unwrap(), None);
        drop(tx);
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
