//! Tables of features Helm no longer has. A profile written by an older version still holds them.
//!
//! Settings and switches of a removed feature mean nothing without it and go. A table that kept a
//! record of work goes only when it is empty: rows someone made are left where they are, unread.

use rusqlite::Transaction;

const SETTINGS: &[&str] = &[
    "workflow_settings",
    "chat_workflow_modes",
    "governor_settings",
];
/// A table is listed after every table that refers to it.
const RECORDS: &[&str] = &[
    "workflow_followups",
    "workflow_land_waits",
    "workflow_standup_outbox",
    "workflow_events",
    "workflow_changes",
    "workflow_runs",
];

fn exists(tx: &Transaction<'_>, table: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table],
        |r| r.get(0),
    )
}

/// Run at every open: an older version opened in between makes its tables again.
pub fn drop_tables(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    for t in SETTINGS {
        tx.execute_batch(&format!("DROP TABLE IF EXISTS {t}"))?;
    }
    for t in RECORDS {
        if !exists(tx, t)? {
            continue;
        }
        let used: bool = tx.query_row(&format!("SELECT EXISTS(SELECT 1 FROM {t})"), [], |r| {
            r.get(0)
        })?;
        if !used {
            tx.execute_batch(&format!("DROP TABLE {t}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Database, MigrationRegistry};

    /// A profile of an older version opens: switches and empty records go, records with rows stay.
    #[test]
    fn an_older_profile_opens_without_the_retired_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite3");
        let old = Database::open(&path, &MigrationRegistry::new()).unwrap();
        old.write(|tx| {
            tx.execute_batch(
                "CREATE TABLE workflow_settings(id INTEGER, data TEXT);
                 INSERT INTO workflow_settings VALUES (1, '{\"enabled\":true}');
                 CREATE TABLE workflow_runs(id TEXT PRIMARY KEY);
                 CREATE TABLE workflow_changes(run_id TEXT REFERENCES workflow_runs(id));
                 CREATE TABLE workflow_events(id INTEGER, body TEXT);
                 INSERT INTO workflow_events VALUES (1, 'kept');",
            )
        })
        .unwrap();
        drop(old);
        let mut reg = MigrationRegistry::new();
        reg.initializer("retired-tables", drop_tables);
        for _ in 0..2 {
            let db = Database::open(&path, &reg).unwrap();
            let left = db
                .snapshot(|tx| {
                    tx.prepare("SELECT name FROM sqlite_master WHERE name LIKE '%workflow%'")?
                        .query_map([], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .unwrap();
            assert_eq!(left, ["workflow_events"]);
        }
    }
}
