//! The files a chat has asked to show the person. The chat's own PC records them; a PC that
//! watches the chat may then read those, also when they sit outside the chat's project folder.

use rusqlite::{params, Connection};

const TABLE: &str = "CREATE TABLE IF NOT EXISTS shown_files (
    chat_id TEXT NOT NULL, path TEXT NOT NULL, PRIMARY KEY (chat_id, path))";

/// The table, and the rule that a chat's rows go with it, however the chat goes.
pub fn init(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(TABLE)?;
    tx.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS shown_files_go AFTER DELETE ON chats
         BEGIN DELETE FROM shown_files WHERE chat_id = OLD.id; END",
    )
}

/// One spelling per file: Windows takes either slash and any case.
fn key(path: &str) -> String {
    if cfg!(windows) {
        path.replace('/', "\\").to_lowercase()
    } else {
        path.to_owned()
    }
}

pub fn record(conn: &Connection, chat_id: &str, path: &str) -> rusqlite::Result<()> {
    conn.execute_batch(TABLE)?;
    conn.execute(
        "INSERT OR IGNORE INTO shown_files(chat_id, path) VALUES (?1, ?2)",
        params![chat_id, key(path)],
    )?;
    Ok(())
}

/// Whether the chat showed this file. No table yet means it showed none.
pub fn was_shown(conn: &Connection, chat_id: &str, path: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM shown_files WHERE chat_id = ?1 AND path = ?2",
        params![chat_id, key(path)],
        |_| Ok(()),
    )
    .is_ok()
}
