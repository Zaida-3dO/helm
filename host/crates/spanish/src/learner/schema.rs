//! The learner's tables. All of them are side tables: nothing here touches a chat's own rows.

use rusqlite::Transaction;

/// Events older than this are removed when the service starts.
pub const EVENT_KEEP_DAYS: i64 = 400;

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS es_lemma (
             lemma      TEXT PRIMARY KEY,
             rank       INTEGER NOT NULL,
             band       TEXT NOT NULL,
             gloss      TEXT,
             dialect    TEXT,
             variant_of TEXT
         );
         CREATE INDEX IF NOT EXISTS es_lemma_by_rank ON es_lemma(rank);
         CREATE TABLE IF NOT EXISTS es_strength (
             profile_id      TEXT NOT NULL,
             lemma           TEXT NOT NULL,
             strength        REAL NOT NULL,
             half_life       REAL NOT NULL,
             updated_at      INTEGER NOT NULL,
             last_seen       INTEGER,
             last_lookup     INTEGER,
             known_since     INTEGER,
             seen            INTEGER NOT NULL DEFAULT 0,
             looked_up       INTEGER NOT NULL DEFAULT 0,
             produced        INTEGER NOT NULL DEFAULT 0,
             produced_wrong  INTEGER NOT NULL DEFAULT 0,
             source          TEXT NOT NULL DEFAULT 'met',
             PRIMARY KEY (profile_id, lemma)
         );
         CREATE TABLE IF NOT EXISTS es_event (
             id          INTEGER PRIMARY KEY,
             profile_id  TEXT NOT NULL,
             at          INTEGER NOT NULL,
             lemma       TEXT NOT NULL,
             kind        TEXT NOT NULL,
             chat_id     TEXT,
             message_id  INTEGER,
             source      TEXT NOT NULL DEFAULT 'desktop'
         );
         CREATE INDEX IF NOT EXISTS es_event_by_profile_time ON es_event(profile_id, at);
         CREATE TABLE IF NOT EXISTS es_grammar (
             profile_id  TEXT NOT NULL,
             feature     TEXT NOT NULL,
             ok          INTEGER NOT NULL DEFAULT 0,
             last_ok     INTEGER,
             PRIMARY KEY (profile_id, feature)
         );
         CREATE TABLE IF NOT EXISTS es_written (
             profile_id  TEXT NOT NULL,
             at          INTEGER NOT NULL,
             words       INTEGER NOT NULL,
             sentences   INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS es_written_by_profile_time ON es_written(profile_id, at);
         CREATE TABLE IF NOT EXISTS es_profile (
             profile_id          TEXT PRIMARY KEY,
             version             INTEGER NOT NULL DEFAULT 1,
             band                TEXT NOT NULL DEFAULT 'A1',
             crossed_since_bump  INTEGER NOT NULL DEFAULT 0,
             settings_sig        TEXT,
             updated_at          INTEGER
         );
         CREATE TABLE IF NOT EXISTS es_settings (
             profile_id  TEXT PRIMARY KEY,
             value       TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS es_chat (
             chat_id  TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE,
             mode     TEXT NOT NULL
         );
         -- What was in force, and from when: only messages that arrived while the layer was on
         -- are put into Spanish on their own, so the answer at a message's moment is read back
         -- from these, not from today's record.
         CREATE TABLE IF NOT EXISTS es_settings_hist (
             profile_id TEXT NOT NULL,
             at         INTEGER NOT NULL,
             value      TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS es_settings_hist_by_profile ON es_settings_hist(profile_id, at);
         CREATE TABLE IF NOT EXISTS es_chat_hist (
             chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
             at      INTEGER NOT NULL,
             mode    TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS es_chat_hist_by_chat ON es_chat_hist(chat_id, at);
         CREATE TABLE IF NOT EXISTS es_meta (
             key    TEXT PRIMARY KEY,
             value  TEXT
         );",
    )
}

/// Remove events past their keeping time.
pub fn prune_events(tx: &Transaction<'_>, now: i64) -> rusqlite::Result<usize> {
    tx.execute(
        "DELETE FROM es_event WHERE at < ?1",
        [now - EVENT_KEEP_DAYS * 86_400_000],
    )
}
