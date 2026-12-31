//! The two tables: the saved logins (never a password: that is sealed in the credential store)
//! and the recent uses the hourly limit and the pause are decided from.

use rusqlite::{params, OptionalExtension, Row, Transaction};

/// Paused: the site said the password was wrong.
pub const WRONG_PASSWORD: &str = "wrong_password";
/// The outcome of a sign-in whose password was replaced while it ran.
const OUTDATED: &str = "outdated";
/// Paused: two sign-ins in a row did not work.
pub const FAILED: &str = "failed";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Login {
    pub id: String,
    pub label: String,
    pub site: String,
    pub origins: Vec<String>,
    pub username: String,
    pub enabled: bool,
    pub paused: Option<String>,
    pub last_used: Option<i64>,
    pub removed_at: Option<i64>,
}

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS saved_logins (
             id TEXT PRIMARY KEY,
             label TEXT NOT NULL,
             site TEXT NOT NULL,
             origins TEXT NOT NULL,
             username TEXT NOT NULL,
             enabled INTEGER NOT NULL DEFAULT 1,
             paused TEXT,
             failures INTEGER NOT NULL DEFAULT 0,
             created_by TEXT NOT NULL,
             created_at INTEGER NOT NULL,
             last_used INTEGER,
             removed_at INTEGER
         );
         CREATE TABLE IF NOT EXISTS saved_login_uses (
             ticket_id TEXT PRIMARY KEY,
             login_id TEXT NOT NULL,
             at INTEGER NOT NULL,
             outcome TEXT
         );",
    )?;
    crate::import::init(tx)
}

const COLUMNS: &str = "id, label, site, origins, username, enabled, paused, last_used, removed_at";

fn read(r: &Row<'_>) -> rusqlite::Result<Login> {
    Ok(Login {
        id: r.get(0)?,
        label: r.get(1)?,
        site: r.get(2)?,
        origins: r
            .get::<_, String>(3)?
            .split(' ')
            .map(str::to_owned)
            .collect(),
        username: r.get(4)?,
        enabled: r.get(5)?,
        paused: r.get(6)?,
        last_used: r.get(7)?,
        removed_at: r.get(8)?,
    })
}

/// The logins that are not removed, by site and then user name.
pub fn live(tx: &Transaction<'_>) -> rusqlite::Result<Vec<Login>> {
    let mut st = tx.prepare(&format!(
        "SELECT {COLUMNS} FROM saved_logins WHERE removed_at IS NULL ORDER BY label, username"
    ))?;
    let rows = st.query_map([], read)?.collect();
    rows
}

/// One login, removed or not.
pub fn by_id(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<Login>> {
    tx.query_row(
        &format!("SELECT {COLUMNS} FROM saved_logins WHERE id = ?1"),
        [id],
        read,
    )
    .optional()
}

/// The login a chat names: its label, in any case.
pub fn by_label(tx: &Transaction<'_>, label: &str) -> rusqlite::Result<Option<Login>> {
    tx.query_row(
        &format!(
            "SELECT {COLUMNS} FROM saved_logins
             WHERE removed_at IS NULL AND label = ?1 COLLATE NOCASE"
        ),
        [label.trim()],
        read,
    )
    .optional()
}

/// Every row kept for this site and user name, removed ones too.
pub fn same(tx: &Transaction<'_>, site: &str, username: &str) -> rusqlite::Result<Vec<Login>> {
    let mut st = tx.prepare(&format!(
        "SELECT {COLUMNS} FROM saved_logins WHERE site = ?1 AND lower(username) = lower(?2)"
    ))?;
    let rows = st.query_map([site, username], read)?.collect();
    rows
}

/// A label no other live login has: the site's name, then `name 2` and so on.
pub fn free_label(tx: &Transaction<'_>, site: &str) -> rusqlite::Result<String> {
    let mut label = site.to_owned();
    let mut n = 1;
    while by_label(tx, &label)?.is_some() {
        n += 1;
        label = format!("{site} {n}");
    }
    Ok(label)
}

pub fn insert(tx: &Transaction<'_>, l: &Login, now: i64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO saved_logins(id, label, site, origins, username, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'user', ?6)",
        params![l.id, l.label, l.site, l.origins.join(" "), l.username, now],
    )?;
    Ok(())
}

/// Turn a login on or off. Turning it on also lifts a pause.
pub fn set_enabled(tx: &Transaction<'_>, id: &str, on: bool) -> rusqlite::Result<bool> {
    let sql = if on {
        "UPDATE saved_logins SET enabled = 1, paused = NULL, failures = 0
         WHERE id = ?1 AND removed_at IS NULL"
    } else {
        "UPDATE saved_logins SET enabled = 0 WHERE id = ?1 AND removed_at IS NULL"
    };
    Ok(tx.execute(sql, [id])? > 0)
}

pub fn remove(tx: &Transaction<'_>, id: &str, now: i64) -> rusqlite::Result<bool> {
    Ok(tx.execute(
        "UPDATE saved_logins SET removed_at = ?2 WHERE id = ?1 AND removed_at IS NULL",
        params![id, now],
    )? > 0)
}

/// Bring a removed login back, under another label when a later one took its own.
pub fn restore(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<bool> {
    if let Some(l) = by_id(tx, id)?.filter(|l| l.removed_at.is_some()) {
        if by_label(tx, &l.label)?.is_some() {
            let label = free_label(tx, &l.site)?;
            tx.execute(
                "UPDATE saved_logins SET label = ?2 WHERE id = ?1",
                [id, &label],
            )?;
        }
    }
    Ok(tx.execute(
        "UPDATE saved_logins SET removed_at = NULL WHERE id = ?1",
        [id],
    )? > 0)
}

pub fn delete(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM saved_login_uses WHERE login_id = ?1", [id])?;
    tx.execute("DELETE FROM saved_logins WHERE id = ?1", [id])?;
    Ok(())
}

/// The logins removed before `before`.
pub fn removed_before(tx: &Transaction<'_>, before: i64) -> rusqlite::Result<Vec<String>> {
    let mut st = tx.prepare("SELECT id FROM saved_logins WHERE removed_at < ?1")?;
    let rows = st.query_map([before], |r| r.get(0))?.collect();
    rows
}

pub fn add_use(tx: &Transaction<'_>, ticket: &str, login: &str, now: i64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO saved_login_uses(ticket_id, login_id, at) VALUES (?1, ?2, ?3)",
        params![ticket, login, now],
    )?;
    Ok(())
}

pub fn drop_use(tx: &Transaction<'_>, ticket: &str) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM saved_login_uses WHERE ticket_id = ?1",
        [ticket],
    )?;
    Ok(())
}

/// How many times the login was handed out since `since`.
pub fn uses_since(tx: &Transaction<'_>, login: &str, since: i64) -> rusqlite::Result<i64> {
    tx.query_row(
        "SELECT COUNT(*) FROM saved_login_uses WHERE login_id = ?1 AND at > ?2",
        params![login, since],
        |r| r.get(0),
    )
}

/// The sign-ins still running were made with a password that has just been replaced: their
/// results say nothing about the new one.
pub fn outdate_uses(tx: &Transaction<'_>, login: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE saved_login_uses SET outcome = ?2 WHERE login_id = ?1 AND outcome IS NULL",
        [login, OUTDATED],
    )?;
    Ok(())
}

/// Whether a sign-in with this login still waits for its result.
pub fn waiting(tx: &Transaction<'_>, login: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM saved_login_uses WHERE login_id = ?1 AND outcome IS NULL)",
        [login],
        |r| r.get(0),
    )
}

/// The uses older than `before` that never reported, oldest first.
pub fn silent(tx: &Transaction<'_>, before: i64) -> rusqlite::Result<Vec<String>> {
    let mut st = tx.prepare(
        "SELECT ticket_id FROM saved_login_uses WHERE outcome IS NULL AND at <= ?1 ORDER BY at",
    )?;
    let rows = st.query_map([before], |r| r.get(0))?.collect();
    rows
}

/// Record how a use ended and apply the pause rules, which exist so that repeated failures never
/// lock the account: a wrong password pauses at once, and so do two unclear results in a row.
/// `refused` (nothing was typed), a code and a human check say nothing against the password, so
/// they neither count nor clear the count.
/// Answers the login as it is now, or `None` when no such use still waits.
pub fn settle(
    tx: &Transaction<'_>,
    ticket: &str,
    outcome: &str,
    now: i64,
) -> rusqlite::Result<Option<Login>> {
    let found: Option<(String, bool)> = tx
        .query_row(
            "SELECT login_id, outcome IS NOT NULL FROM saved_login_uses
             WHERE ticket_id = ?1 AND (outcome IS NULL OR outcome = ?2)",
            [ticket, OUTDATED],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((id, outdated)) = found else {
        return Ok(None);
    };
    tx.execute(
        "UPDATE saved_login_uses SET outcome = ?2 WHERE ticket_id = ?1",
        [ticket, outcome],
    )?;
    if outdated {
        return by_id(tx, &id);
    }
    match outcome {
        "signed_in" => tx.execute(
            "UPDATE saved_logins SET failures = 0, last_used = ?2 WHERE id = ?1",
            params![id, now],
        )?,
        "refused" | "code_needed" | "human_check" => 0,
        "wrong_password" => tx.execute(
            "UPDATE saved_logins SET failures = failures + 1, paused = ?2 WHERE id = ?1",
            [id.as_str(), WRONG_PASSWORD],
        )?,
        _ => tx.execute(
            "UPDATE saved_logins SET failures = failures + 1,
                 paused = CASE WHEN failures + 1 >= 2 THEN COALESCE(paused, ?2) ELSE paused END
             WHERE id = ?1",
            [id.as_str(), FAILED],
        )?,
    };
    by_id(tx, &id)
}

/// Uses older than the limit looks back are of no further use.
pub fn prune_uses(tx: &Transaction<'_>, before: i64) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM saved_login_uses WHERE at <= ?1 AND outcome IS NOT NULL",
        [before],
    )?;
    Ok(())
}
