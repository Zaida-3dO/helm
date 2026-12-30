//! Who sent each message and from which PC, kept beside the submission, so every PC that reads
//! the chat can tell people and their PCs apart.

use helm_core::db::Database;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::types::SentBy;

/// The device id of a message written on the phone, which is no paired PC.
pub const PHONE: &str = "phone";

pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS submission_sender (
             submission_id  TEXT PRIMARY KEY REFERENCES submissions(id) ON DELETE CASCADE,
             profile_id     TEXT NOT NULL,
             person_id      TEXT NOT NULL,
             name           TEXT NOT NULL,
             device_id      TEXT NOT NULL,
             device_name    TEXT NOT NULL,
             at             INTEGER NOT NULL
         );",
    )
}

/// A profile of this PC as a sender, on `device`. `None` for an id it does not have; the tables
/// are other crates', and a database without them knows nobody.
pub fn person(conn: &Connection, profile_id: &str, device: (&str, &str)) -> Option<SentBy> {
    conn.query_row(
        "SELECT name, COALESCE(hub_person_id, '') FROM profiles WHERE id = ?1",
        [profile_id],
        |r| {
            Ok(SentBy {
                profile_id: profile_id.to_owned(),
                name: r.get(0)?,
                person_id: r.get(1)?,
                device_id: device.0.to_owned(),
                device_name: device.1.to_owned(),
            })
        },
    )
    .optional()
    .ok()
    .flatten()
}

/// A person writing on the phone: the profile linked to their hub person, else this PC's own.
pub fn on_phone(conn: &Connection, person_id: Option<&str>) -> Option<SentBy> {
    let profile: String = conn
        .query_row(
            "SELECT id FROM profiles WHERE hub_person_id = ?1 OR is_home = 1
             ORDER BY COALESCE(hub_person_id = ?1, 0) DESC LIMIT 1",
            [person_id],
            |r| r.get(0),
        )
        .ok()?;
    person(conn, &profile, (PHONE, "Phone"))
}

/// This PC's `(uid, name)`.
pub fn this_pc(conn: &Connection) -> Option<(String, String)> {
    conn.query_row(
        "SELECT uid, name FROM device_self ORDER BY created_at, rowid LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .ok()
    .flatten()
}

/// Whoever is at this PC, writing in `chat_id`: the profile the window is on, else the chat's.
fn here(conn: &Connection, chat_id: &str) -> Option<SentBy> {
    let (uid, pc) = this_pc(conn)?;
    let active = helm_core::prefs::read(conn, "activeProfile");
    let active = active.as_ref().and_then(|v| v.as_str());
    active
        .and_then(|id| person(conn, id, (&uid, &pc)))
        .or_else(|| {
            let own: String = conn
                .query_row(
                    "SELECT profile_id FROM chats WHERE id = ?1",
                    [chat_id],
                    |r| r.get(0),
                )
                .ok()?;
            person(conn, &own, (&uid, &pc))
        })
}

/// Note who sent submission `id`, over what was noted before.
pub(crate) fn record(
    tx: &Transaction<'_>,
    id: &str,
    from: &SentBy,
    now: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO submission_sender
             (submission_id, profile_id, person_id, name, device_id, device_name, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id,
            from.profile_id,
            from.person_id,
            from.name,
            from.device_id,
            from.device_name,
            now
        ],
    )?;
    Ok(())
}

/// [`record`] for a message written at this PC.
pub(crate) fn record_here(
    tx: &Transaction<'_>,
    id: &str,
    chat_id: &str,
    now: i64,
) -> rusqlite::Result<()> {
    match here(tx, chat_id) {
        Some(from) => record(tx, id, &from, now),
        None => Ok(()),
    }
}

/// Who sent submission `id`, when that was noted.
pub(crate) fn of(db: &Database, id: &str) -> Option<SentBy> {
    db.snapshot(|tx| {
        tx.query_row(
            "SELECT profile_id, person_id, name, device_id, device_name
             FROM submission_sender WHERE submission_id = ?1",
            [id],
            |r| {
                Ok(SentBy {
                    profile_id: r.get(0)?,
                    person_id: r.get(1)?,
                    name: r.get(2)?,
                    device_id: r.get(3)?,
                    device_name: r.get(4)?,
                })
            },
        )
        .optional()
    })
    .ok()
    .flatten()
}

/// When each profile last wrote from this PC.
pub fn last_used_here(conn: &Connection) -> std::collections::HashMap<String, i64> {
    let Some((uid, _)) = this_pc(conn) else {
        return Default::default();
    };
    let read = || -> rusqlite::Result<_> {
        let mut st = conn.prepare(
            "SELECT profile_id, MAX(at) FROM submission_sender WHERE device_id = ?1
             GROUP BY profile_id",
        )?;
        let rows = st.query_map([&uid], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    };
    read().unwrap_or_default()
}
