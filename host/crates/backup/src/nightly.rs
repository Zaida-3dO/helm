//! The nightly copy: one backup a night without anyone asking, made up after the PC was off, a few
//! kept, and the person told when it could not be made.
//!
//! A copy is due when none was made since the last 03:00, or the chosen folder changed. A failed one
//! is tried again an hour later and reported at most once a night.

use crate::types::NightlyStatus;
use crate::{archive, user_documents, BackupError};
use chrono::{Local, TimeZone};
use helm_core::db::Database;
use helm_core::prefs::{self, BACKUP_FOLDER, BACKUP_NIGHTLY};
use helm_core::profile::{default_profile_dir, Profile};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Nightly copies kept; older ones are deleted. Copies made by hand are never deleted.
pub const KEEP: usize = 3;
/// What became of the last attempts, in the profile. It never goes into a copy.
pub const STATE_FILE: &str = "nightly-backup.json";
/// Where copies go when no folder is chosen, under Documents.
pub const DEFAULT_BACKUP_FOLDER: &str = "Helm Backups";
/// The local hour a night's copy falls due.
const HOUR: u32 = 3;
const RETRY_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
/// Left free on the destination beyond the database itself, so that a copy nobody is watching
/// never fills the drive Helm is writing to.
const SPARE_BYTES: u64 = 256 * 1024 * 1024;
const EVERY: Duration = Duration::from_secs(600);
/// Start is left to finish before the first look.
const AFTER_START: Duration = Duration::from_secs(120);

/// Puts a title and a message in front of the person.
pub type Notify = Box<dyn Fn(&str, &str) + Send>;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    ok_at: Option<i64>,
    /// The folder the last good copy went to.
    ok_folder: String,
    failed_at: Option<i64>,
    failed_folder: String,
    error: Option<String>,
    told_at: Option<i64>,
}

fn read_state(profile: &Path) -> State {
    std::fs::read_to_string(profile.join(STATE_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_state(profile: &Path, s: &State) {
    let done = serde_json::to_string_pretty(s)
        .map_err(std::io::Error::other)
        .and_then(|t| std::fs::write(profile.join(STATE_FILE), t));
    if let Err(e) = done {
        log::warn!("nightly backup: could not note what happened: {e}");
    }
}

/// `<Documents>/Helm Backups`, for the installed profile only: a second profile (a test, a trial)
/// writes nothing into the person's documents unless a folder is chosen for it.
fn default_root(profile: &Path) -> Option<PathBuf> {
    let usual = default_profile_dir().ok()?.canonicalize().ok()?;
    (usual == profile.canonicalize().ok()?)
        .then(user_documents)
        .flatten()
        .map(|d| d.join(DEFAULT_BACKUP_FOLDER))
}

/// The folder the person chose, if any.
pub(crate) fn chosen_folder(db: &Database) -> Option<PathBuf> {
    db.snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::get_or(tx, BACKUP_FOLDER, String::new())))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn enabled(db: &Database) -> bool {
    db.snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::get_or(tx, BACKUP_NIGHTLY, true)))
        .unwrap_or(true)
}

/// Whether both paths start at the same drive (or share): then one failing disk takes both.
fn same_drive(a: &Path, b: &Path) -> bool {
    let root = |p: &Path| {
        let p = p.canonicalize().unwrap_or_else(|_| p.to_owned());
        p.components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .map(|s| s.trim_start_matches(r"\\?\").to_owned())
    };
    root(a) == root(b)
}

/// What the Data page shows about the nightly copy.
pub(crate) fn status(db: &Database, profile: &Path) -> NightlyStatus {
    let s = read_state(profile);
    let folder = chosen_folder(db).or_else(|| default_root(profile));
    NightlyStatus {
        enabled: enabled(db),
        same_drive: folder.as_deref().is_some_and(|f| same_drive(f, profile)),
        folder: folder.map(|f| f.to_string_lossy().into_owned()),
        last_at: s.ok_at,
        error: s.error,
        keep: KEEP as i64,
    }
}

/// The start of the night now running: the last 03:00, local time.
fn due_since(now: i64) -> i64 {
    let at = || {
        let today = Local.timestamp_millis_opt(now).single()?.date_naive();
        let at = |d: chrono::NaiveDate| {
            let t = d.and_hms_opt(HOUR, 0, 0)?;
            Some(Local.from_local_datetime(&t).earliest()?.timestamp_millis())
        };
        at(today)
            .filter(|t| *t <= now)
            .or_else(|| at(today.pred_opt()?))
    };
    at().unwrap_or(now - DAY_MS)
}

/// The start of the names of this computer's nightly copies, so two computers that share a folder
/// never delete each other's.
fn prefix() -> String {
    let name = std::env::var(if cfg!(windows) {
        "COMPUTERNAME"
    } else {
        "HOSTNAME"
    })
    .unwrap_or_default();
    let name: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(40)
        .collect();
    format!("{}nightly-{name}-", archive::ARCHIVE_PREFIX)
}

/// Keep the newest [`KEEP`] of this computer's nightly copies; unfinished ones (no manifest) go.
fn prune(root: &Path, profile: &Path) -> std::io::Result<()> {
    let prefix = prefix();
    let mut whole = Vec::new();
    for e in std::fs::read_dir(root)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with(&prefix) || !e.path().is_dir() {
            continue;
        }
        // Only a copy that surely has no manifest is unfinished: a share that cannot be read
        // just now says nothing about it.
        match e.path().join(archive::MANIFEST_FILE).try_exists() {
            Ok(true) => whole.push((name, e.path())),
            Ok(false) => std::fs::remove_dir_all(e.path())?,
            Err(_) => {}
        }
    }
    whole.sort();
    for (_, old) in whole.iter().rev().skip(KEEP) {
        // Asked for each: a restore may have been staged while the new copy was being written.
        if crate::restore::pending_archive(profile).is_some_and(|p| Path::new(&p) == old) {
            continue;
        }
        std::fs::remove_dir_all(old)?;
    }
    Ok(())
}

fn copy(db_path: &Path, profile: &Path, root: &Path, now: i64) -> Result<(), BackupError> {
    std::fs::create_dir_all(root)?;
    let need = std::fs::metadata(db_path)?.len().saturating_mul(2) + SPARE_BYTES;
    // A share that cannot say how much room it has is tried anyway.
    if helm_platform::fs::free_space(root).is_ok_and(|free| free < need) {
        return Err(BackupError::NoRoom(need.div_ceil(1 << 30)));
    }
    archive::create_named(
        db_path,
        profile,
        root,
        &prefix(),
        env!("CARGO_PKG_VERSION"),
        now,
    )?;
    // The new copy stands whatever happens to the old ones.
    if let Err(e) = prune(root, profile) {
        log::warn!("nightly backup: old copies could not be removed: {e}");
    }
    Ok(())
}

/// One look: make the night's copy if it is due. `since` is when the night began.
fn tick(db: &Database, profile: &Path, db_path: &Path, now: i64, since: i64, notify: &Notify) {
    // A restore waits for the next start with nothing but the path of its copy, and that copy may
    // be the oldest here: the next night's copy would delete it.
    if !enabled(db) || crate::restore::pending_archive(profile).is_some() {
        return;
    }
    let Some(root) = chosen_folder(db).or_else(|| default_root(profile)) else {
        return;
    };
    let folder = root.to_string_lossy().into_owned();
    let mut s = read_state(profile);
    if s.ok_folder == folder && s.ok_at.is_some_and(|t| t >= since) {
        return;
    }
    if s.failed_folder == folder && s.failed_at.is_some_and(|t| now - t < RETRY_MS) {
        return;
    }
    match copy(db_path, profile, &root, now) {
        Ok(()) => {
            s = State {
                ok_at: Some(now),
                ok_folder: folder,
                ..State::default()
            };
        }
        Err(e) => {
            log::warn!("nightly backup to {folder} failed: {e}");
            let why = e.to_string();
            if s.told_at.is_none_or(|t| t < since) {
                notify(
                    "Helm could not back itself up",
                    &format!(
                        "The nightly copy to {folder} failed: {why}. Helm tries again every hour. Settings > Data shows where the copies go."
                    ),
                );
                s.told_at = Some(now);
            }
            s.failed_at = Some(now);
            s.failed_folder = folder;
            s.error = Some(why);
        }
    }
    write_state(profile, &s);
}

/// Look every ten minutes for as long as the app lives.
pub fn start(db: Arc<Database>, profile: Profile, notify: Notify) {
    let spawned = std::thread::Builder::new()
        .name("nightly-backup".into())
        .spawn(move || {
            std::thread::sleep(AFTER_START);
            loop {
                let now = helm_core::now_ms();
                tick(
                    &db,
                    &profile.dir,
                    &profile.db_path(),
                    now,
                    due_since(now),
                    &notify,
                );
                std::thread::sleep(EVERY);
            }
        });
    if let Err(e) = spawned {
        log::warn!("nightly backup will not run: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;
    use helm_core::db::MigrationRegistry;
    use std::sync::Mutex;

    #[test]
    fn a_night_is_copied_once_made_up_later_a_few_are_kept_and_a_failure_is_told_once() {
        let profile = tempfile::tempdir().unwrap();
        let at = profile.path().join(helm_core::profile::DB_FILE);
        let db = Database::open(&at, &MigrationRegistry::new()).unwrap();
        let dest = tempfile::tempdir().unwrap();
        let choose = |folder: &Path| {
            db.write(|tx| {
                prefs::set_generic(
                    tx,
                    "backupFolder",
                    &serde_json::json!(folder.to_string_lossy()),
                )
            })
            .unwrap();
        };
        let told = Arc::new(Mutex::new(Vec::new()));
        let heard = told.clone();
        let notify: Notify = Box::new(move |_, m| heard.lock().unwrap().push(m.to_owned()));
        let run = |now: i64, since: i64| tick(&db, profile.path(), &at, now, since, &notify);
        let copies = || {
            testutil::tree(dest.path())
                .iter()
                .filter(|p| p.ends_with("manifest.json"))
                .count()
        };

        // A second profile with no folder chosen writes nowhere.
        run(DAY_MS, 0);
        assert!(!profile.path().join(STATE_FILE).exists());

        choose(dest.path());
        // Copies made by hand are not the nightly job's to delete.
        archive::create(&at, profile.path(), dest.path(), "1", 1).unwrap();
        run(DAY_MS, DAY_MS);
        assert_eq!(copies(), 2);
        run(DAY_MS + 5, DAY_MS);
        assert_eq!(copies(), 2, "one a night");
        // Nights the PC was off for are made up by one copy.
        for night in 2..=6 {
            run(night * 7 * DAY_MS, night * 7 * DAY_MS);
        }
        assert_eq!(copies(), KEEP + 1);
        // A restore of the oldest copy that waits for the next start holds the night's copy back,
        // as that one would delete it.
        let nightly = || {
            let mut all: Vec<_> = std::fs::read_dir(dest.path())
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.to_string_lossy().contains("nightly-"))
                .collect();
            all.sort();
            all
        };
        let oldest = nightly().remove(0);
        crate::restore::prepare(profile.path(), &oldest, crate::restore::CONFIRM_TEXT).unwrap();
        run(50 * DAY_MS, 50 * DAY_MS);
        assert!(oldest.exists() && nightly().len() == KEEP);
        copy(&at, profile.path(), dest.path(), 51 * DAY_MS).unwrap();
        assert!(oldest.exists(), "staged while the copy was being written");
        std::fs::remove_file(profile.path().join(crate::restore::PENDING_FILE)).unwrap();
        run(50 * DAY_MS, 50 * DAY_MS);
        assert!(!oldest.exists() && nightly().len() == KEEP);

        // A folder that cannot be made: said once that night, tried again after an hour.
        let file = dest.path().join("a-file");
        std::fs::write(&file, "x").unwrap();
        choose(&file.join("under"));
        let night = 100 * DAY_MS;
        for after in [0, 5, RETRY_MS + 1] {
            run(night + after, night);
        }
        assert_eq!(told.lock().unwrap().len(), 1);
        assert!(status(&db, profile.path()).error.is_some());
        run(night + DAY_MS, night + DAY_MS);
        assert_eq!(told.lock().unwrap().len(), 2);
    }
}
