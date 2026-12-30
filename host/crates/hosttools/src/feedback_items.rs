//! The tables of the retired feedback store. Nothing reads or writes them any more: what was asked
//! for and what is left to do is kept on the task board. The schema stays so an existing database
//! keeps its items and entries untouched.

use rusqlite::Transaction;

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS feedback_items (
             id          INTEGER PRIMARY KEY AUTOINCREMENT,
             title       TEXT NOT NULL,
             status      TEXT NOT NULL DEFAULT 'open',
             board_item  TEXT,
             author_kind TEXT NOT NULL,
             chat_id     TEXT,
             created_at  INTEGER NOT NULL,
             updated_at  INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS feedback_items_updated ON feedback_items(updated_at);
         CREATE TABLE IF NOT EXISTS feedback_entries (
             id          INTEGER PRIMARY KEY AUTOINCREMENT,
             item_id     INTEGER NOT NULL REFERENCES feedback_items(id) ON DELETE CASCADE,
             text        TEXT NOT NULL,
             author_kind TEXT NOT NULL,
             chat_id     TEXT,
             at          INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS feedback_entries_item ON feedback_entries(item_id, id);
         CREATE INDEX IF NOT EXISTS feedback_entries_chat ON feedback_entries(chat_id, at);
         CREATE TABLE IF NOT EXISTS feedback_events (
             id          INTEGER PRIMARY KEY AUTOINCREMENT,
             item_id     INTEGER NOT NULL,
             action      TEXT NOT NULL,
             detail      TEXT,
             author_kind TEXT NOT NULL,
             chat_id     TEXT,
             at          INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS feedback_events_item ON feedback_events(item_id, id);
         CREATE TABLE IF NOT EXISTS feedback_deleted (
             item_id     INTEGER PRIMARY KEY,
             author_kind TEXT NOT NULL,
             chat_id     TEXT,
             at          INTEGER NOT NULL
         );",
    )
}
