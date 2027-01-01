//! Installing a newer setup without being asked: shortly after Helm opens, at the first pause in
//! typing and clicking, and after a quiet spell in which no chat works and nobody touches the
//! computer. On unless switched off.
//!
//! It runs the same `update_install` as the button. Each setup file is tried once
//! (`diagnostics/auto-update.json`), so one that fails cannot restart Helm over and over; the
//! button still offers it, and a rebuilt file is tried again. One that could not be copied from
//! the folder has not been tried.

use crate::{update_install, UpdateService};
use helm_core::db::Database;
use helm_core::lifecycle::Workers;
use helm_core::prefs::{self, PrefKey};
use helm_core::profile::Profile;
use helm_ipc::OpCtx;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

pub const AUTOMATIC: PrefKey = PrefKey::classified("updateAutomatically");

/// How long the chats and the person must both have been quiet.
const QUIET: Duration = Duration::from_secs(30 * 60);
/// The first look, once the window has had time to load: a restart needs its drafts saved.
const OPENED: Duration = Duration::from_secs(30);
/// The pause the look after launch waits for, so Helm never closes under someone typing, and for
/// how long it goes on waiting for one.
const PAUSE: Duration = Duration::from_secs(15);
const OPENING: Duration = Duration::from_secs(5 * 60);
const LOOK_EVERY: Duration = Duration::from_secs(60);
const ATTEMPT_FILE: &str = "auto-update.json";

/// Seconds since the person last touched the keyboard or pointer, where the system says.
pub type IdleFn = fn() -> Option<u64>;

/// Look often in the first minutes, then every minute, for as long as Helm runs.
pub async fn run(ctx: OpCtx, idle_secs: IdleFn) {
    let started = tokio::time::Instant::now();
    tokio::time::sleep(OPENED).await;
    loop {
        let opened = started.elapsed() < OPENING;
        look(&ctx, opened, idle_secs).await;
        tokio::time::sleep(if opened { PAUSE } else { LOOK_EVERY }).await;
    }
}

/// Install the newer setup if this is the moment, and say whether it was started. `opened` is a
/// look soon after launch, which waits for a pause and not for a quiet spell.
pub(crate) async fn look(ctx: &OpCtx, opened: bool, idle: impl Fn() -> Option<u64>) -> bool {
    let (Some(svc), Some(db), Some(workers), Some(profile)) = (
        ctx.services.get::<UpdateService>(),
        ctx.services.get::<Database>(),
        ctx.services.get::<Workers>(),
        ctx.services.get::<Profile>(),
    ) else {
        return false;
    };
    let the_moment = || {
        let wait = if opened { PAUSE } else { QUIET };
        switched_on(&db)
            && !workers.0.holds_work()
            && idle().is_some_and(|s| s >= wait.as_secs())
            && (opened || chats_quiet(&db))
    };
    if !the_moment() {
        return false;
    }
    // The update folder may be on a network share.
    let found = tokio::task::spawn_blocking(move || svc.candidate().ok()).await;
    let Ok(Some((_, path))) = found else {
        return false;
    };
    let Some(stamp) = stamp(&path) else {
        return false;
    };
    let diagnostics = profile.path("diagnostics");
    let attempt = diagnostics.join(ATTEMPT_FILE);
    let tried = std::fs::read(&attempt)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    if tried.as_ref() == Some(&stamp) {
        return false;
    }
    // A slow share took its time: someone may have come back, or a chat started.
    if !the_moment() {
        return false;
    }
    // Written first: once the setup runs there is no later chance.
    let noted = std::fs::create_dir_all(&diagnostics)
        .and_then(|()| std::fs::write(&attempt, stamp.to_string()));
    if let Err(e) = noted {
        log::warn!("automatic update: the attempt could not be noted: {e}");
        return false;
    }
    match update_install(ctx.clone(), Value::Null).await {
        Ok(out) if out["outcome"] == "restarting" => true,
        // Nothing was stopped (a quit already under way, drafts not saved): try again later.
        Ok(_) => {
            let _ = std::fs::remove_file(&attempt);
            false
        }
        Err(e) => {
            log::warn!("automatic update: {}", e.message);
            // The copy from the folder failed half way: nothing is wrong with the file itself.
            if e.code == crate::NOT_COPIED {
                let _ = std::fs::remove_file(&attempt);
            }
            false
        }
    }
}

fn switched_on(db: &Database) -> bool {
    db.snapshot(|tx| Ok::<_, rusqlite::Error>(prefs::read(tx, AUTOMATIC.name())))
        .ok()
        .is_some_and(|v| v.and_then(|v| v.as_bool()).unwrap_or(true))
}

/// No chat has done anything for the quiet spell. A database that cannot say counts as busy.
fn chats_quiet(db: &Database) -> bool {
    db.snapshot(|tx| helm_chats::attention::newest_activity_ms(tx))
        .is_ok_and(|at| helm_core::now_ms() - at >= QUIET.as_millis() as i64)
}

/// What tells one setup file from another, or `None` while something is still writing it (a copy
/// into the folder under way).
fn stamp(path: &Path) -> Option<Value> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .ok()?;
    }
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis() as u64;
    Some(json!({"path": path.display().to_string(), "size": meta.len(), "modified": modified}))
}
