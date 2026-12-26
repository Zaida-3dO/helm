//! The fetch layer: how an item's bytes get to this PC, and how much room they take.
//!
//! Originals, previews and readable copies are fetched from the hub when a window shows or opens
//! one, into the profile's own folders: the original under `library/files/<itemId>/<the clean
//! original name>`, previews under `library/previews/<itemId>.<ext>`, readable copies under
//! `library/readable/<itemId>.jpg`. Every download lands in a `.part` file first and is renamed
//! into place only once its sha256 checks out, so a half-written or wrong file is never used; a
//! download that was cut short continues with `Range` the next time. New arrivals are fetched
//! ahead of any window while `libraryPrefetch` is on. The whole cache is capped: once it passes
//! the cap, the least recently used files go first and nothing used in the last 24 hours ever is.
//! When the hub purges an item for good, its files go with it.
//!
//! The hub is reached only through the [`LibraryHub`] trait, so its token never comes near this
//! module, and no error or log line carries the address or the token.

use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_relay::hub_http::{HubError, LibraryHub};
use rusqlite::params;
use sha2::{Digest, Sha256};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The most the library's files may take on this PC. Beyond it, the least recently used go
/// first, after each fetch.
const CACHE_CAP: i64 = 4 * 1024 * 1024 * 1024;
/// A file used within this long is never evicted (24 hours).
const PROTECT_MS: i64 = 24 * 60 * 60 * 1000;
/// A `.part` file older than this, with no download continuing it, is swept.
const PART_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// New arrivals of this size or less are fetched at once while prefetch is on.
pub const PREFETCH_MAX: u64 = 25 * 1024 * 1024;
/// The most an original may be for a thumbnail to be made of it.
const THUMB_SRC_MAX: u64 = 25 * 1024 * 1024;

/// One row of the cache table, as the eviction walk reads it: item id, kind, path, size and
/// when it was last used.
type CacheRow = (String, String, String, i64, i64);

/// Why a fetch could not land. Each variant has a plain sentence; none carries the address or
/// the token.
#[derive(Debug)]
pub enum FetchError {
    /// The hub's own answer: unreachable, refused, or not what was expected.
    Hub(HubError),
    /// The bytes that arrived are not the ones the hub listed.
    Mismatch,
    /// The item is not in the mirror, or has nothing of the kind asked for.
    Unknown,
    /// The file could not be written on this PC.
    Io(std::io::Error),
}

impl FetchError {
    /// A plain sentence for the user.
    pub fn message(&self) -> String {
        match self {
            FetchError::Hub(e) => e.message().to_owned(),
            FetchError::Mismatch => "The file that arrived is not the one the hub listed.".into(),
            FetchError::Unknown => "That item is not in the Library.".into(),
            FetchError::Io(_) => "The file could not be written on this computer.".into(),
        }
    }
}

impl From<std::io::Error> for FetchError {
    fn from(e: std::io::Error) -> Self {
        FetchError::Io(e)
    }
}

/// What the mirror knows about an item, enough to fetch its bytes by.
pub struct Meta {
    pub name: String,
    pub mime: String,
    pub size: i64,
    pub sha256: String,
    pub preview_sha: Option<String>,
    pub readable_sha: Option<String>,
}

/// The mirror's row for a live item, or `None` when the mirror does not hold it.
pub fn meta_of(db: &Database, id: &str) -> Option<Meta> {
    db_snapshot_ok(db, |tx| -> rusqlite::Result<Option<Meta>> {
        Ok(tx
            .query_row(
                "SELECT name, mime, size, sha256, preview_sha, readable_sha \
                 FROM library_items WHERE id = ?1 AND deleted_at IS NULL",
                [id],
                |r| {
                    Ok(Meta {
                        name: r.get(0)?,
                        mime: r.get(1)?,
                        size: r.get(2)?,
                        sha256: r.get(3)?,
                        preview_sha: r.get(4)?,
                        readable_sha: r.get(5)?,
                    })
                },
            )
            .ok())
    })
    .flatten()
}

/// `db.snapshot`, with a failed read answering `None` (every caller treats it as "not known").
fn db_snapshot_ok<T>(
    db: &Database,
    f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, rusqlite::Error>,
) -> Option<T> {
    db.snapshot(f).ok()
}

/// Whether the window can draw a picture of this type as it is.
pub(crate) fn drawable(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// Whether an id can name a folder here: the hub's ids are uuids and the phone's client ids are
/// 8 to 64 of these characters; anything else is refused before the disk is touched, so no id can
/// ever reach a path as a traversal.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The `dest` path with a `.part` ending: where a download lands before it is renamed into place.
fn part_of(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_os_string();
    p.push(".part");
    PathBuf::from(p)
}

/// The picture type a file's name ends with, for the type an op answers.
fn mime_of_ext(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

/// The picture type in a file's first bytes (the hub serves previews as JPEG, PNG or WebP only).
fn sniff(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("gif")
    } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(&b"WEBP"[..]) {
        Some("webp")
    } else {
        None
    }
}

/// The file's size when its sha256 is `sha`, [`FetchError::Mismatch`] otherwise. Streamed, so a
/// 25 MB file is never held twice.
fn verify(path: &Path, sha: &str) -> Result<u64, FetchError> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    // The digest's own hex, not `sha256_hex` of it: that would hash the hash again.
    if hex::encode(hasher.finalize()) != sha {
        return Err(FetchError::Mismatch);
    }
    Ok(total)
}

/// Fetches an item's bytes from the hub into the profile, and keeps the cache under its cap.
pub struct Fetch {
    db: Arc<Database>,
    hub: Arc<dyn LibraryHub>,
    profile: Arc<helm_core::profile::Profile>,
}

impl Fetch {
    pub fn new(db: Arc<Database>, hub: Arc<dyn LibraryHub>, profile: Arc<Profile>) -> Arc<Self> {
        Arc::new(Self { db, hub, profile })
    }

    fn files_dir(&self) -> PathBuf {
        self.profile.path("library/files")
    }
    fn previews_dir(&self) -> PathBuf {
        self.profile.path("library/previews")
    }
    fn readable_dir(&self) -> PathBuf {
        self.profile.path("library/readable")
    }

    /// The row of a stored file when its sha is `want_sha` and the file is on disk. A thumbnail
    /// this PC made itself is stored with an empty sha, so `""` finds only those.
    fn present(&self, id: &str, kind: &str, want_sha: &str) -> Option<std::path::PathBuf> {
        let row = db_snapshot_ok(
            &self.db,
            |tx| -> rusqlite::Result<Option<(String, String)>> {
                Ok(tx
                    .query_row(
                        "SELECT path, sha256 FROM library_files WHERE item_id = ?1 AND kind = ?2",
                        params![id, kind],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .ok())
            },
        )
        .flatten();
        let (path, sha) = row?;
        if sha != want_sha {
            return None;
        }
        let p = std::path::PathBuf::from(path);
        p.exists().then_some(p)
    }

    /// Notes a stored file (or replaces the row of the same kind), stamping it as used now.
    fn record(&self, id: &str, kind: &str, path: &std::path::Path, sha: &str, size: u64) {
        let now = helm_core::now_ms();
        let _ = self.db.write(|tx| -> rusqlite::Result<()> {
            tx.execute(
                "INSERT INTO library_files (item_id, kind, path, sha256, size, fetched_at, last_used_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
                 ON CONFLICT(item_id, kind) DO UPDATE SET
                   path = excluded.path, sha256 = excluded.sha256, size = excluded.size,
                   fetched_at = excluded.fetched_at, last_used_at = excluded.last_used_at",
                params![
                    id,
                    kind,
                    path.to_string_lossy().as_ref(),
                    sha,
                    size as i64,
                    now
                ],
            )?;
            Ok(())
        });
    }

    fn touch(&self, id: &str, kind: &str) {
        let now = helm_core::now_ms();
        let _ = self.db.write(|tx| -> rusqlite::Result<()> {
            tx.execute(
                "UPDATE library_files SET last_used_at = ?3 WHERE item_id = ?1 AND kind = ?2",
                params![id, kind, now],
            )?;
            Ok(())
        });
    }

    /// Downloads `route` into `part`, continuing a partial file and trying once from scratch when
    /// the bytes are not the ones listed. Leaves the verified file at `part`; the caller renames
    /// it into place. Answers the file's size.
    fn download(&self, route: &str, part: &std::path::Path, sha: &str) -> Result<u64, FetchError> {
        if let Some(dir) = part.parent() {
            std::fs::create_dir_all(dir)?;
        }
        self.hub
            .get_to_file(route, part, true)
            .map_err(FetchError::Hub)?;
        match verify(part, sha) {
            Ok(size) => Ok(size),
            Err(FetchError::Mismatch) => {
                // The partial file is not what the hub has (a changed item or a stale part):
                // drop it and try once more from the beginning.
                let _ = std::fs::remove_file(part);
                self.hub
                    .get_to_file(route, part, false)
                    .map_err(FetchError::Hub)?;
                verify(part, sha)
            }
            Err(e) => Err(e),
        }
    }

    /// The original's local path when it is already on this PC, without touching the hub.
    pub fn local_original(&self, id: &str) -> Option<std::path::PathBuf> {
        if !valid_id(id) {
            return None;
        }
        let meta = meta_of(&self.db, id)?;
        self.present(id, "original", &meta.sha256)
    }

    /// The original's local path, fetching it when this PC does not hold it yet.
    pub fn ensure_original(&self, id: &str) -> Result<std::path::PathBuf, FetchError> {
        if !valid_id(id) {
            return Err(FetchError::Unknown);
        }
        let meta = meta_of(&self.db, id).ok_or(FetchError::Unknown)?;
        let dest = self
            .files_dir()
            .join(id)
            .join(helm_chats::attachments::safe_file_name(&meta.name));
        if let Some(path) = self.present(id, "original", &meta.sha256) {
            self.touch(id, "original");
            return Ok(path);
        }
        let part = part_of(&dest);
        let size = self.download(
            &format!("/library/items/{id}/original"),
            &part,
            &meta.sha256,
        )?;
        std::fs::rename(&part, &dest)?;
        self.record(id, "original", &dest, &meta.sha256, size);
        self.evict();
        Ok(dest)
    }

    /// A preview picture: the hub's own when it has one, else a thumbnail this PC makes of the
    /// original (cached, so it is made once), or `None` when there is nothing to show. The type
    /// comes with the path.
    pub fn ensure_preview(
        &self,
        id: &str,
    ) -> Result<Option<(String, std::path::PathBuf)>, FetchError> {
        if !valid_id(id) {
            return Ok(None);
        }
        let meta = match meta_of(&self.db, id) {
            Some(m) => m,
            None => return Ok(None),
        };
        // The hub's own preview.
        if let Some(psha) = meta.preview_sha.clone() {
            if let Some(path) = self.present(id, "preview", &psha) {
                self.touch(id, "preview");
                let ext = path
                    .extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                return Ok(Some((mime_of_ext(&ext).to_owned(), path)));
            }
            let part = self.previews_dir().join(format!("{id}.part"));
            match self.download(&format!("/library/items/{id}/preview"), &part, &psha) {
                Ok(size) => {
                    let mut head = [0u8; 16];
                    let n = std::fs::File::open(&part)?.read(&mut head)?;
                    let ext = sniff(&head[..n]).unwrap_or("jpg");
                    let dest = self.previews_dir().join(format!("{id}.{ext}"));
                    std::fs::rename(&part, &dest)?;
                    self.record(id, "preview", &dest, &psha, size);
                    self.evict();
                    return Ok(Some((mime_of_ext(ext).to_owned(), dest)));
                }
                Err(e) => {
                    // The hub could not answer (or the bytes were wrong): fall through to a
                    // thumbnail, which works from an original already on this PC.
                    log::info!("library: the preview could not be fetched: {}", e.message());
                }
            }
        }
        // A thumbnail this PC made earlier.
        if let Some(path) = self.present(id, "preview", "") {
            self.touch(id, "preview");
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            return Ok(Some((mime_of_ext(&ext).to_owned(), path)));
        }
        // ...or one made now from the original.
        let original = match self.ensure_original(id) {
            Ok(p) => p,
            Err(_) => return Ok(None),
        };
        let size = std::fs::metadata(&original).map(|m| m.len()).unwrap_or(0);
        if size == 0 || size > THUMB_SRC_MAX {
            return Ok(None);
        }
        if !drawable(&meta.mime) {
            return Ok(None);
        }
        let bytes = std::fs::read(&original)?;
        let (mime, thumb) = match helm_chats::thumbs::make(&meta.mime, &bytes) {
            Some(t) => t,
            // Already within the thumbnail box: the original is the preview.
            None => return Ok(Some((meta.mime.clone(), original))),
        };
        let ext = match mime {
            "image/png" => "png",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => "jpg",
        };
        let dest = self.previews_dir().join(format!("{id}.thumb.{ext}"));
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&dest, &thumb)?;
        self.record(id, "preview", &dest, "", thumb.len() as u64);
        self.evict();
        Ok(Some((mime.to_owned(), dest)))
    }

    /// The readable copy's local path, fetching it when this PC does not hold it (the original is
    /// something Read cannot show — a phone picture in a format Read does not draw, or one too
    /// big for it).
    pub fn ensure_readable(&self, id: &str) -> Result<std::path::PathBuf, FetchError> {
        if !valid_id(id) {
            return Err(FetchError::Unknown);
        }
        let meta = meta_of(&self.db, id).ok_or(FetchError::Unknown)?;
        let psha = meta.readable_sha.clone().ok_or(FetchError::Unknown)?;
        if let Some(path) = self.present(id, "readable", &psha) {
            self.touch(id, "readable");
            return Ok(path);
        }
        let dest = self.readable_dir().join(format!("{id}.jpg"));
        let part = part_of(&dest);
        let size = self.download(&format!("/library/items/{id}/readable"), &part, &psha)?;
        std::fs::rename(&part, &dest)?;
        self.record(id, "readable", &dest, &psha, size);
        self.evict();
        Ok(dest)
    }

    /// Deletes everything this PC holds of an item the hub purged for good: its original,
    /// preview and readable copies, and their rows.
    pub fn drop_item(&self, id: &str) {
        if !valid_id(id) {
            return;
        }
        let _ = std::fs::remove_dir_all(self.files_dir().join(id));
        let _ = std::fs::remove_file(self.readable_dir().join(format!("{id}.jpg")));
        if let Ok(rd) = std::fs::read_dir(self.previews_dir()) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(&format!("{id}.")) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let _ = self
            .db
            .write(|tx| tx.execute("DELETE FROM library_files WHERE item_id = ?1", [id]));
    }

    /// Fetches the originals of new arrivals this size or less, one after another. Called on a
    /// thread of its own: no window waits on it, and a failure is logged, not raised.
    pub fn prefetch(&self, ids: &[String]) {
        for id in ids {
            let Some(meta) = meta_of(&self.db, id) else {
                continue;
            };
            if meta.size <= 0 || meta.size as u64 > PREFETCH_MAX {
                continue;
            }
            if self.present(id, "original", &meta.sha256).is_some() {
                continue;
            }
            if let Err(e) = self.ensure_original(id) {
                log::info!(
                    "library: an arrival could not be fetched ahead: {}",
                    e.message()
                );
            }
        }
    }

    /// Brings the cache back under its cap: the least recently used files go first, never
    /// anything used within the last 24 hours, and stale `.part` files go with them.
    fn evict(&self) {
        self.sweep_parts();
        let now = helm_core::now_ms();
        let rows: Vec<CacheRow> =
            db_snapshot_ok(&self.db, |tx| -> rusqlite::Result<Vec<CacheRow>> {
                let mut stmt = tx
                    .prepare("SELECT item_id, kind, path, size, last_used_at FROM library_files")?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .unwrap_or_default();
        let total: i64 = rows.iter().map(|r| r.3.max(0)).sum();
        let mut over = total - CACHE_CAP;
        if over <= 0 {
            return;
        }
        let mut rows = rows;
        rows.sort_by_key(|r| r.4);
        for (item_id, kind, path, size, last) in rows {
            if over <= 0 {
                break;
            }
            if now - last < PROTECT_MS {
                continue;
            }
            if std::fs::remove_file(&path).is_ok() {
                let _ = self.db.write(|tx| -> rusqlite::Result<()> {
                    tx.execute(
                        "DELETE FROM library_files WHERE item_id = ?1 AND kind = ?2",
                        params![item_id, kind],
                    )?;
                    Ok(())
                });
                over -= size.max(0);
            }
        }
    }

    /// Removes `.part` files older than a day: downloads that never finished and will not be
    /// continued (their item is gone, or the fetch failed for good).
    fn sweep_parts(&self) {
        let cutoff = std::time::SystemTime::now() - PART_AGE;
        for root in [self.files_dir(), self.previews_dir(), self.readable_dir()] {
            sweep_dir(&root, &cutoff, 0);
        }
    }
}

/// Removes the `.part` files under `dir` older than `cutoff`, going one folder deep (the layout
/// is `files/<itemId>/<name>` and flat under `previews` and `readable`).
fn sweep_dir(dir: &std::path::Path, cutoff: &std::time::SystemTime, depth: u32) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if entry
            .path()
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("part"))
        {
            if meta.modified().map(|m| m < *cutoff).unwrap_or(false) {
                let _ = std::fs::remove_file(entry.path());
            }
        } else if meta.is_dir() && depth < 1 {
            sweep_dir(&entry.path(), cutoff, depth + 1);
        }
    }
}
