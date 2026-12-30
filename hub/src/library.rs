//! The household library: files shared from the phone and filed from a PC, kept here so every
//! machine can mirror the rows and fetch the bytes when it needs them.
//!
//! The rows live in the hub's own database (the library keeps its own connection to it, like the
//! registry does); the bytes live beside it, content-addressed under `library/blobs/`, and are
//! never put in the database (the backup dumps the database as SQL, and blobs would break it).
//! Uploads are streamed to `library/tmp/` and hashed as they arrive; nothing is ever held whole in
//! memory. The routes are in `library_http.rs`; the switch and the limits are the `HUB_LIBRARY*`
//! environment variables (see `hub/README.md`).
//!
//! Every change takes the next number from `lib_seq` and is recorded on the row it changes, so a
//! machine can page `changes` by that number and never miss or repeat one. Deleted rows stay as
//! tombstones (and, once purged, say so), so a mirror learns about deletions the same way it
//! learns about everything else.

use crate::images::{self, Found};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The built-in album every phone upload lands in when no album is named.
pub const INBOX_ALBUM: &str = "inbox";
/// What the built-in album is shown as.
pub const INBOX_NAME: &str = "Sent from mobile";
/// How many uploads the whole hub may hold at once (429 past that).
pub const MAX_CONCURRENT_UPLOADS: usize = 4;
/// The most rows one page of `changes` may carry.
pub const MAX_FEED_LIMIT: usize = 500;
/// How long a soft-deleted item is kept for its Undo window before it is purged.
pub const RETENTION_DAYS: i64 = 7;
/// Files older than this are removed by the sweep: leftovers in `tmp/`, and blobs in `blobs/`
/// that no row references any more.
pub const SWEEP_AGE_MS: i64 = 3_600_000;

pub const DEFAULT_MAX_ITEM_MB: i64 = 100;
pub const DEFAULT_MAX_GB: i64 = 20;
pub const DEFAULT_INBOX_DAYS: i64 = 30;

/// The most one caption may run to, in characters.
pub const MAX_CAPTION_CHARS: usize = 300;
/// The most one file name may be, in bytes.
pub const MAX_NAME_BYTES: usize = 120;
/// The most one album name may be, in characters.
pub const MAX_ALBUM_NAME_CHARS: usize = 120;
/// The most a `takenAt`, `sourceChat` or `sourceLabel` may be, in characters.
pub const MAX_SHORT_FIELD_CHARS: usize = 120;
/// The most a `takenAt` may be, in characters (an ISO timestamp).
pub const MAX_TAKEN_AT_CHARS: usize = 40;

/// The most one preview part may be.
pub const MAX_PREVIEW_BYTES: u64 = 1024 * 1024;
/// The most one readable part may be.
pub const MAX_READABLE_BYTES: u64 = 40 * 1024 * 1024;

/// The library's limits, from the `HUB_LIBRARY*` environment variables.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_item_bytes: u64,
    pub quota_bytes: u64,
    pub inbox_days: u32,
}

impl Limits {
    pub fn from_env() -> Result<Option<Limits>, String> {
        Self::from_vars(&|key| std::env::var(key).ok())
    }

    /// The settings as they stand: `HUB_LIBRARY=off` switches the library off and answers
    /// `None`; anything else is a number that must be in range.
    pub fn from_vars(get: &dyn Fn(&str) -> Option<String>) -> Result<Option<Limits>, String> {
        let on = match get("HUB_LIBRARY").as_deref().map(str::trim) {
            None | Some("") | Some("on") => true,
            Some("off") => false,
            Some(_) => return Err("HUB_LIBRARY must be on or off".to_owned()),
        };
        if !on {
            return Ok(None);
        }
        Ok(Some(Limits {
            // The ranges below are all non-negative, so the casts are safe.
            max_item_bytes: (num(get, "HUB_LIBRARY_MAX_ITEM_MB", DEFAULT_MAX_ITEM_MB, 1, 1024)?
                as u64)
                * 1024
                * 1024,
            quota_bytes: (num(get, "HUB_LIBRARY_MAX_GB", DEFAULT_MAX_GB, 1, 4096)? as u64)
                * 1024
                * 1024
                * 1024,
            inbox_days: num(get, "HUB_LIBRARY_INBOX_DAYS", DEFAULT_INBOX_DAYS, 0, 3650)? as u32,
        }))
    }

    /// The most one part of that kind may be.
    pub fn part_limit(&self, part: Part) -> u64 {
        match part {
            Part::Original => self.max_item_bytes,
            Part::Preview => MAX_PREVIEW_BYTES,
            Part::Readable => MAX_READABLE_BYTES,
        }
    }
}

/// One whole number in range, or the default when the variable is unset or empty.
fn num(
    get: &dyn Fn(&str) -> Option<String>,
    key: &str,
    default: i64,
    lo: i64,
    hi: i64,
) -> Result<i64, String> {
    let Some(v) = get(key) else {
        return Ok(default);
    };
    let v = v.trim();
    if v.is_empty() {
        return Ok(default);
    }
    let n: i64 = v
        .parse()
        .map_err(|_| format!("{key} is not a whole number"))?;
    if !(lo..=hi).contains(&n) {
        return Err(format!("{key} must be {lo} to {hi}"));
    }
    Ok(n)
}

/// Which part of an item a call carries or asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Original,
    Preview,
    Readable,
}

/// Whom an item or album is for: Shared (`everyone`, the default) or Personal (`me`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemScope {
    Everyone,
    Me,
}

impl ItemScope {
    pub fn label(self) -> &'static str {
        match self {
            ItemScope::Everyone => "everyone",
            ItemScope::Me => "me",
        }
    }

    pub fn parse(s: &str) -> Option<ItemScope> {
        match s.trim() {
            "everyone" => Some(ItemScope::Everyone),
            "me" => Some(ItemScope::Me),
            _ => None,
        }
    }
}

/// One item, as it is stored.
pub struct ItemRow {
    pub id: String,
    pub owner_person: i64,
    pub scope: String,
    pub caption: String,
    pub name: String,
    pub mime: String,
    pub size: i64,
    pub sha256: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub taken_at: Option<String>,
    pub created_at: String,
    pub source_kind: String,
    pub source_client: i64,
    pub source_label: String,
    pub source_chat: Option<String>,
    pub client_id: String,
    pub preview_sha: Option<String>,
    pub readable_sha: Option<String>,
    pub seq: i64,
    pub deleted_at: Option<String>,
    pub purged: bool,
    pub changed_by: Option<i64>,
    pub updated_at: String,
}

impl ItemRow {
    fn from_row(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        Ok(ItemRow {
            id: row.get("id")?,
            owner_person: row.get("owner_person")?,
            scope: row.get("scope")?,
            caption: row.get("caption")?,
            name: row.get("name")?,
            mime: row.get("mime")?,
            size: row.get("size")?,
            sha256: row.get("sha256")?,
            width: row.get("width")?,
            height: row.get("height")?,
            taken_at: row.get("taken_at")?,
            created_at: row.get("created_at")?,
            source_kind: row.get("source_kind")?,
            source_client: row.get("source_client")?,
            source_label: row.get("source_label")?,
            source_chat: row.get("source_chat")?,
            client_id: row.get("client_id")?,
            preview_sha: row.get("preview_sha")?,
            readable_sha: row.get("readable_sha")?,
            seq: row.get("seq")?,
            deleted_at: row.get("deleted_at")?,
            purged: row.get::<_, i64>("purged")? != 0,
            changed_by: row.get("changed_by")?,
            updated_at: row.get("updated_at")?,
        })
    }

    /// The item as it goes over the wire.
    pub fn json(&self) -> Value {
        json!({
            "id": self.id,
            "owner": self.owner_person,
            "scope": self.scope,
            "caption": self.caption,
            "name": self.name,
            "mime": self.mime,
            "size": self.size,
            "sha256": self.sha256,
            "width": self.width,
            "height": self.height,
            "takenAt": self.taken_at,
            "createdAt": self.created_at,
            "sourceKind": self.source_kind,
            "sourceClient": self.source_client,
            "sourceLabel": self.source_label,
            "sourceChat": self.source_chat,
            "clientId": self.client_id,
            "previewSha": self.preview_sha,
            "readableSha": self.readable_sha,
            "seq": self.seq,
            "deletedAt": self.deleted_at,
            "changedBy": self.changed_by,
            "updatedAt": self.updated_at,
        })
    }
}

/// One album, as it is stored.
pub struct AlbumRow {
    pub id: String,
    pub name: String,
    pub builtin: Option<String>,
    pub owner_person: Option<i64>,
    pub scope: String,
    pub created_at: String,
    pub seq: i64,
    pub deleted_at: Option<String>,
}

impl AlbumRow {
    fn from_row(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        Ok(AlbumRow {
            id: row.get("id")?,
            name: row.get("name")?,
            builtin: row.get("builtin")?,
            owner_person: row.get("owner_person")?,
            scope: row.get("scope")?,
            created_at: row.get("created_at")?,
            seq: row.get("seq")?,
            deleted_at: row.get("deleted_at")?,
        })
    }

    /// The album as it goes over the wire.
    pub fn json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "builtin": self.builtin,
            "scope": self.scope,
            "owner": self.owner_person,
            "createdAt": self.created_at,
            "seq": self.seq,
            "deletedAt": self.deleted_at,
        })
    }
}

const ITEM_COLS: &str = "id, owner_person, scope, caption, name, mime, size, sha256, width, \
                         height, taken_at, created_at, source_kind, source_client, source_label, \
                         source_chat, client_id, preview_sha, readable_sha, seq, deleted_at, \
                         purged, changed_by, updated_at";
const ALBUM_COLS: &str = "id, name, builtin, owner_person, scope, created_at, seq, deleted_at";

/// A timestamp written by the database itself, in the same shape [`iso_utc`] writes.
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lib_items (
  id             TEXT PRIMARY KEY,
  owner_person   INTEGER NOT NULL,
  scope          TEXT NOT NULL DEFAULT 'everyone',
  caption        TEXT NOT NULL DEFAULT '',
  name           TEXT NOT NULL,
  mime           TEXT NOT NULL,
  size           INTEGER NOT NULL,
  sha256         TEXT NOT NULL,
  width          INTEGER,
  height         INTEGER,
  taken_at       TEXT,
  created_at     TEXT NOT NULL,
  source_kind    TEXT NOT NULL,
  source_client  INTEGER NOT NULL,
  source_label   TEXT NOT NULL DEFAULT '',
  source_chat    TEXT,
  client_id      TEXT NOT NULL,
  preview_sha    TEXT,
  readable_sha   TEXT,
  seq            INTEGER NOT NULL,
  deleted_at     TEXT,
  purged         INTEGER NOT NULL DEFAULT 0,
  changed_by     INTEGER,
  updated_at     TEXT NOT NULL,
  UNIQUE (source_client, client_id)
);
CREATE INDEX IF NOT EXISTS lib_items_seq ON lib_items(seq);
CREATE INDEX IF NOT EXISTS lib_items_sha ON lib_items(sha256);
CREATE TABLE IF NOT EXISTS lib_albums (
  id           TEXT PRIMARY KEY,
  name         TEXT NOT NULL,
  builtin      TEXT,
  owner_person INTEGER,
  scope        TEXT NOT NULL DEFAULT 'everyone',
  created_at   TEXT NOT NULL,
  seq          INTEGER NOT NULL,
  deleted_at   TEXT
);
CREATE INDEX IF NOT EXISTS lib_albums_seq ON lib_albums(seq);
CREATE UNIQUE INDEX IF NOT EXISTS lib_albums_live_name
  ON lib_albums (name COLLATE NOCASE, scope, COALESCE(owner_person, -1))
  WHERE deleted_at IS NULL;
CREATE TABLE IF NOT EXISTS lib_item_albums (
  item_id    TEXT NOT NULL,
  album_id     TEXT NOT NULL,
  added_at     TEXT NOT NULL,
  seq          INTEGER NOT NULL,
  deleted      INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (item_id, album_id)
);
CREATE INDEX IF NOT EXISTS lib_item_albums_seq ON lib_item_albums(seq);
CREATE TABLE IF NOT EXISTS lib_seq (
  id   INTEGER PRIMARY KEY,
  seq  INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO lib_seq (id, seq) VALUES (1, 0);
";

/// The library: its rows, its blobs and its limits. Every method is synchronous and takes the
/// database lock for as long as it needs it; the HTTP layer runs them on the blocking pool, so
/// the hub's one-thread runtime never waits on a file or a query.
pub struct Library {
    conn: Mutex<Connection>,
    dir: PathBuf,
    limits: Limits,
    uploads: Arc<Semaphore>,
}

impl Library {
    /// The library beside `db_path` (its own connection to that database), with its blobs and
    /// temporaries in `dir`. Creates the folders and the tables if they are not there yet.
    pub fn open(db_path: &Path, dir: PathBuf, limits: Limits) -> Result<Self, String> {
        let conn = Connection::open(db_path)
            .map_err(|e| format!("cannot open the library database: {e}"))?;
        Self::configure(conn, dir, limits)
    }

    /// A library kept entirely in memory, for tests: the same rules, the blobs in `dir`.
    pub fn open_in_memory(dir: PathBuf, limits: Limits) -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("cannot open the library database: {e}"))?;
        Self::configure(conn, dir, limits)
    }

    fn configure(conn: Connection, dir: PathBuf, limits: Limits) -> Result<Self, String> {
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;")
            .map_err(|e| format!("cannot set up the library database: {e}"))?;
        let lib = Library {
            conn: Mutex::new(conn),
            dir,
            limits,
            uploads: Arc::new(Semaphore::new(MAX_CONCURRENT_UPLOADS)),
        };
        std::fs::create_dir_all(lib.dir.join("tmp")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(lib.dir.join("blobs")).map_err(|e| e.to_string())?;
        lib.init()?;
        Ok(lib)
    }

    fn init(&self) -> Result<(), String> {
        let mut conn = self.lock();
        conn.execute_batch(SCHEMA)
            .map_err(|e| format!("cannot create the library tables: {e}"))?;
        // The built-in album, made once: every phone upload that names no album lands in it.
        let has: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM lib_albums WHERE id = ?1",
                params![INBOX_ALBUM],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !has {
            let tx = conn
                .transaction()
                .map_err(|e| format!("cannot open a transaction: {e}"))?;
            let seq = next_seq(&tx).map_err(|e| e.to_string())?;
            tx.execute(
                &format!(
                    "INSERT INTO lib_albums (id, name, builtin, owner_person, scope, created_at, \
                     seq, deleted_at) VALUES (?1, ?2, 'inbox', NULL, 'everyone', {NOW}, ?3, NULL)"
                ),
                params![INBOX_ALBUM, INBOX_NAME, seq],
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The folder the blobs and the temporaries live in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The limits this library runs under.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// One of the hub's four upload slots, or `None` when all four are taken. The permit is held
    /// until the upload is stored or the caller drops it.
    pub fn upload_permit(&self) -> Option<OwnedSemaphorePermit> {
        self.uploads.clone().try_acquire_owned().ok()
    }

    /// Where an upload's bytes are streamed to while they arrive.
    pub fn tmp_path(&self) -> PathBuf {
        self.dir.join("tmp").join(uuid::Uuid::new_v4().to_string())
    }

    /// Where a blob of `sha` is kept.
    pub fn blob_path(&self, sha: &str) -> PathBuf {
        let prefix = sha.get(..2).unwrap_or("");
        self.dir.join("blobs").join(prefix).join(sha)
    }

    /// How much the library holds: the distinct original blobs of its live items. Previews and
    /// readable copies are not counted (each item has at most one of each, and they are bounded).
    pub fn used_bytes(&self) -> Result<i64, String> {
        let conn = self.lock();
        used_bytes(&conn).map_err(|e| e.to_string())
    }

    /// One item by its id, or `None` when there is no such item. Run on the blocking pool.
    pub fn item(&self, id: &str) -> Result<Option<ItemRow>, String> {
        let conn = self.lock();
        item_by_id(&conn, id).map_err(|e| e.to_string())
    }

    /// The hub's sequence number now, for the `seq` a page of changes is read against.
    pub fn current_seq(&self) -> Result<i64, String> {
        let conn = self.lock();
        conn.query_row("SELECT seq FROM lib_seq WHERE id = 1", [], |r| r.get(0))
            .map_err(|e| e.to_string())
    }
}

/// What may happen before an upload's bytes are read.
pub enum PreCheck {
    /// Go ahead and stream.
    New,
    /// The item is known; stream and compare.
    Existing,
    /// Over the quota: 507, nothing streamed.
    Full,
    /// An album that is not there: 400.
    BadAlbum,
    /// The item is not known: 409 for a preview or readable copy.
    UnknownClient,
}

/// How an upload ended.
pub enum UploadOutcome {
    /// A new item, with the number it took.
    Created { item: Value, seq: i64 },
    /// The same id with the same bytes: already there.
    Already { item: Value },
    /// A preview or readable copy that changed, with the number it took.
    Updated { item: Value, seq: i64 },
    /// A preview or readable copy that was already this one.
    Unchanged { item: Value },
    /// The same id with different bytes.
    Conflict,
    /// A preview that is not a JPEG, PNG or WebP picture.
    BadPreview,
    /// Bigger than its part allows.
    TooBig,
    /// Over the quota; nothing was deleted to make room.
    Full,
    /// A preview or readable copy for an id that was never uploaded.
    UnknownClient,
    /// An album that is not there.
    BadAlbum,
}

/// What one upload carries: the parsed `X-Library-Meta` header plus the streamed file's place.
pub struct FinishUpload {
    pub part: Part,
    pub client_id: String,
    pub name: String,
    pub caption: Option<String>,
    pub album: Option<String>,
    pub album_name: Option<String>,
    pub scope: ItemScope,
    pub taken_at: Option<String>,
    pub source_chat: Option<String>,
    pub source_label: String,
    pub source_kind: String,
    pub source_client: i64,
    pub owner_person: i64,
    pub changed_by: i64,
    /// Where the bytes were streamed to.
    pub tmp: PathBuf,
    /// The bytes that arrived, and their hash.
    pub size: u64,
    pub sha: String,
    /// The declared `Content-Type`, for the type judgment.
    pub declared: Option<String>,
}

impl Library {
    /// What an upload needs before its bytes are read: the album it names must be there, the item
    /// must be known (for a preview or readable copy), and a new original must fit the quota. Run
    /// on the blocking pool, before anything is streamed.
    pub fn pre_upload(
        &self,
        part: Part,
        client_id: &str,
        album: Option<&str>,
        source_client: i64,
        declared: u64,
    ) -> Result<PreCheck, String> {
        let conn = self.lock();
        if let Some(id) = album {
            if !album_exists(&conn, id).map_err(|e| e.to_string())? {
                return Ok(PreCheck::BadAlbum);
            }
        }
        let existing =
            item_by_client(&conn, source_client, client_id).map_err(|e| e.to_string())?;
        match part {
            Part::Original => match existing {
                // A re-upload of a known id: its bytes are compared, and the quota does not grow.
                Some(_) => Ok(PreCheck::Existing),
                None => {
                    let used = used_bytes(&conn).map_err(|e| e.to_string())?;
                    if (used as u128) + (declared as u128) > self.limits.quota_bytes as u128 {
                        Ok(PreCheck::Full)
                    } else {
                        Ok(PreCheck::New)
                    }
                }
            },
            Part::Preview | Part::Readable => Ok(if existing.is_some() {
                PreCheck::New
            } else {
                PreCheck::UnknownClient
            }),
        }
    }

    /// Store an upload that has arrived: judge its type, check it, move its bytes into `blobs/`,
    /// and write its row. The temporary file is removed on every way out of here. Run on the
    /// blocking pool.
    pub fn finish_upload(&self, r: &FinishUpload) -> Result<UploadOutcome, String> {
        let limit = self.limits.part_limit(r.part);
        // Only the first 64 KiB is judged; the file is never held whole in memory.
        let mut head = Vec::new();
        {
            use std::io::Read;
            std::fs::File::open(&r.tmp)
                .and_then(|f| f.take(64 * 1024).read_to_end(&mut head))
                .map_err(|e| format!("cannot read the uploaded file: {e}"))?;
        }
        let judged = judge_type(&head, r.declared.as_deref());
        // A preview is what a machine shows: it must be a picture it can draw.
        if r.part == Part::Preview
            && !matches!(
                images::sniff_any(&head),
                Some(Found::Jpeg | Found::Png | Found::Webp)
            )
        {
            let _ = std::fs::remove_file(&r.tmp);
            return Ok(UploadOutcome::BadPreview);
        }
        // The real size, in case the declared one was a lie.
        if r.size > limit {
            let _ = std::fs::remove_file(&r.tmp);
            return Ok(UploadOutcome::TooBig);
        }
        let mut conn = self.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("cannot open a transaction: {e}"))?;
        let existing =
            item_by_client(&tx, r.source_client, &r.client_id).map_err(|e| e.to_string())?;
        match r.part {
            Part::Original => {
                if let Some(row) = existing {
                    let outcome = if row.sha256 == r.sha {
                        UploadOutcome::Already { item: row.json() }
                    } else {
                        UploadOutcome::Conflict
                    };
                    drop(tx);
                    let _ = std::fs::remove_file(&r.tmp);
                    return Ok(outcome);
                }
                // A new item: the quota again with the real size, then the bytes, then the row.
                let used = used_bytes(&tx).map_err(|e| e.to_string())?;
                if (used as u128) + (r.size as u128) > self.limits.quota_bytes as u128 {
                    drop(tx);
                    let _ = std::fs::remove_file(&r.tmp);
                    return Ok(UploadOutcome::Full);
                }
                move_blob(&self.dir, &r.sha, &r.tmp)?;
                // The album: the one named, the one named by name (made if no live album has it),
                // or — for a phone — the built-in one. A PC that names no album goes in no album.
                let album_id = match (&r.album, &r.album_name) {
                    (Some(id), _) => Some(id.clone()),
                    (None, Some(name)) => Some(find_or_make_album(&tx, name, r.owner_person)?),
                    (None, None) if r.source_kind == "phone" => Some(INBOX_ALBUM.to_owned()),
                    (None, None) => None,
                };
                let item_id = uuid::Uuid::new_v4().to_string();
                let seq = next_seq(&tx).map_err(|e| e.to_string())?;
                let inserted = tx.execute(
                    &format!(
                        "INSERT INTO lib_items (id, owner_person, scope, caption, name, mime, size, \
                         sha256, width, height, taken_at, created_at, source_kind, source_client, \
                         source_label, source_chat, client_id, preview_sha, readable_sha, seq, \
                         deleted_at, purged, changed_by, updated_at) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, {NOW}, ?12, ?13, \
                         ?14, ?15, ?16, NULL, NULL, ?17, NULL, 0, ?18, {NOW})"
                    ),
                    params![
                        item_id,
                        r.owner_person,
                        r.scope.label(),
                        r.caption.as_deref().unwrap_or(""),
                        r.name,
                        judged.mime,
                        r.size as i64,
                        r.sha,
                        judged.width.map(i64::from),
                        judged.height.map(i64::from),
                        r.taken_at,
                        r.source_kind,
                        r.source_client,
                        r.source_label,
                        r.source_chat,
                        r.client_id,
                        seq,
                        r.changed_by,
                    ],
                );
                // The id was taken between the check above and this insert: answer it as it is.
                if inserted.is_err() {
                    let row = item_by_client(&tx, r.source_client, &r.client_id)
                        .map_err(|e| e.to_string())?;
                    drop(tx);
                    let _ = std::fs::remove_file(&r.tmp);
                    return Ok(match row {
                        Some(row) if row.sha256 == r.sha => {
                            UploadOutcome::Already { item: row.json() }
                        }
                        _ => UploadOutcome::Conflict,
                    });
                }
                if let Some(a) = &album_id {
                    add_membership(&tx, &item_id, a)?;
                }
                tx.commit().map_err(|e| e.to_string())?;
                let row = item_by_id(&conn, &item_id)
                    .map_err(|e| e.to_string())?
                    .ok_or("the item vanished")?;
                let seq = row.seq;
                Ok(UploadOutcome::Created {
                    item: row.json(),
                    seq,
                })
            }
            Part::Preview | Part::Readable => {
                let Some(row) = existing else {
                    drop(tx);
                    let _ = std::fs::remove_file(&r.tmp);
                    return Ok(UploadOutcome::UnknownClient);
                };
                let current = match r.part {
                    Part::Preview => row.preview_sha.clone(),
                    _ => row.readable_sha.clone(),
                };
                if current.as_deref() == Some(r.sha.as_str()) {
                    drop(tx);
                    let _ = std::fs::remove_file(&r.tmp);
                    return Ok(UploadOutcome::Unchanged { item: row.json() });
                }
                move_blob(&self.dir, &r.sha, &r.tmp)?;
                let seq = next_seq(&tx).map_err(|e| e.to_string())?;
                let column = if r.part == Part::Preview {
                    "preview_sha"
                } else {
                    "readable_sha"
                };
                tx.execute(
                    &format!(
                        "UPDATE lib_items SET {column} = ?2, seq = ?3, changed_by = ?4, \
                         updated_at = {NOW} WHERE id = ?1"
                    ),
                    params![row.id, r.sha, seq, r.changed_by],
                )
                .map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
                let row = item_by_id(&conn, &row.id)
                    .map_err(|e| e.to_string())?
                    .ok_or("the item vanished")?;
                Ok(UploadOutcome::Updated {
                    item: row.json(),
                    seq,
                })
            }
        }
    }
}

impl Library {
    /// The albums the caller sees by default: Shared ones plus their own Personal ones, each with
    /// how many live items it holds.
    pub fn albums_view(&self, caller: i64) -> Result<Vec<Value>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT a.id, a.name, a.builtin, a.scope, a.owner_person,
                        (SELECT COUNT(*) FROM lib_item_albums m
                          JOIN lib_items i ON i.id = m.item_id
                          WHERE m.album_id = a.id AND m.deleted = 0 AND i.deleted_at IS NULL)
                 FROM lib_albums a
                 WHERE a.deleted_at IS NULL AND (a.scope = 'everyone' OR a.owner_person = ?1)
                 ORDER BY a.name COLLATE NOCASE",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![caller], |r| {
                Ok((
                    r.get::<_, String>("id")?,
                    r.get::<_, String>("name")?,
                    r.get::<_, Option<String>>("builtin")?,
                    r.get::<_, String>("scope")?,
                    r.get::<_, Option<i64>>("owner_person")?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let (id, name, builtin, scope, owner, count) = row.map_err(|e| e.to_string())?;
            out.push(json!({
                "id": id,
                "name": name,
                "builtin": builtin,
                "scope": scope,
                "owner": owner,
                "mine": owner == Some(caller),
                "count": count,
            }));
        }
        Ok(out)
    }

    /// Everything that changed since `since`, in seq order: items, albums and memberships, a page
    /// of at most [`MAX_FEED_LIMIT`]. Deleted rows come as `{id, deleted: true}` (and, once
    /// purged, `purged: true`); a membership that was taken back says `deleted: true` too. Every
    /// row for every person, unfiltered: the default view is applied by the machine, never here.
    pub fn changes(&self, since: i64, limit: usize) -> Result<Value, String> {
        let conn = self.lock();
        let limit = limit.min(MAX_FEED_LIMIT);
        let want = limit + 1;
        let since = since.max(0);
        let mut rows: Vec<(i64, FeedKind, Value)> = Vec::new();
        {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {ITEM_COLS} FROM lib_items WHERE seq > ?1 ORDER BY seq LIMIT ?2"
                ))
                .map_err(|e| e.to_string())?;
            let found = stmt
                .query_map(params![since, want], ItemRow::from_row)
                .map_err(|e| e.to_string())?;
            for row in found {
                let row = row.map_err(|e| e.to_string())?;
                rows.push((row.seq, FeedKind::Item, item_feed(row)));
            }
        }
        {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {ALBUM_COLS} FROM lib_albums WHERE seq > ?1 ORDER BY seq LIMIT ?2"
                ))
                .map_err(|e| e.to_string())?;
            let found = stmt
                .query_map(params![since, want], AlbumRow::from_row)
                .map_err(|e| e.to_string())?;
            for row in found {
                let row = row.map_err(|e| e.to_string())?;
                rows.push((row.seq, FeedKind::Album, album_feed(row)));
            }
        }
        {
            let mut stmt = conn
                .prepare(
                    "SELECT item_id, album_id, seq, deleted FROM lib_item_albums \
                     WHERE seq > ?1 ORDER BY seq LIMIT ?2",
                )
                .map_err(|e| e.to_string())?;
            let found = stmt
                .query_map(params![since, want], |r| {
                    Ok((
                        r.get::<_, i64>("seq")?,
                        json!({
                            "item": r.get::<_, String>("item_id")?,
                            "album": r.get::<_, String>("album_id")?,
                            "seq": r.get::<_, i64>("seq")?,
                            "deleted": r.get::<_, bool>("deleted")?,
                        }),
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in found {
                let (seq, v) = row.map_err(|e| e.to_string())?;
                rows.push((seq, FeedKind::Membership, v));
            }
        }
        rows.sort_by_key(|(seq, _, _)| *seq);
        let more = rows.len() > limit;
        rows.truncate(limit);
        // The number the next page carries on from: the last row of this one, or — when the page
        // is empty — the hub's number now, so the next poll starts from here.
        let seq = match rows.last() {
            Some((seq, _, _)) => *seq,
            None => conn
                .query_row("SELECT seq FROM lib_seq WHERE id = 1", [], |r| r.get(0))
                .map_err(|e| e.to_string())?,
        };
        let mut items = Vec::new();
        let mut albums = Vec::new();
        let mut memberships = Vec::new();
        for (_, kind, v) in rows {
            match kind {
                FeedKind::Item => items.push(v),
                FeedKind::Album => albums.push(v),
                FeedKind::Membership => memberships.push(v),
            }
        }
        Ok(json!({
            "items": items,
            "albums": albums,
            "memberships": memberships,
            "seq": seq,
            "more": more,
        }))
    }
}

/// Which kind of row a page of `changes` carries, so the page can be sorted as one and split
/// back into its three lists.
enum FeedKind {
    Item,
    Album,
    Membership,
}

/// An item row as the changes feed carries it: a live one in full, a deleted one as a tombstone
/// (and a purged one says so too).
fn item_feed(row: ItemRow) -> Value {
    if row.purged {
        json!({ "id": row.id, "deleted": true, "purged": true, "seq": row.seq })
    } else if row.deleted_at.is_some() {
        json!({ "id": row.id, "deleted": true, "seq": row.seq })
    } else {
        row.json()
    }
}

/// An album row as the changes feed carries it.
fn album_feed(row: AlbumRow) -> Value {
    if row.deleted_at.is_some() {
        json!({ "id": row.id, "deleted": true, "seq": row.seq })
    } else {
        row.json()
    }
}

/// How [`Library::patch_item`] ended.
pub enum PatchOutcome {
    Updated { item: Value, seq: i64 },
    Unchanged { item: Value },
    NotFound,
    AlreadyDeleted,
    BadAlbum,
}

/// How [`Library::delete_item`] ended.
pub enum ItemDeleteOutcome {
    Deleted { seq: i64 },
    NotFound,
    AlreadyDeleted,
}

/// How [`Library::restore_item`] ended.
pub enum ItemRestoreOutcome {
    Restored { seq: i64 },
    NotFound,
    NotDeleted,
    Purged,
}

impl Library {
    /// Change an item: its caption, its scope, or the albums it is in. A change that changes
    /// nothing takes no number.
    #[allow(clippy::too_many_arguments)]
    pub fn patch_item(
        &self,
        id: &str,
        caption: Option<&str>,
        scope: Option<ItemScope>,
        set: Option<Vec<String>>,
        add: Vec<String>,
        remove: Vec<String>,
        changed_by: i64,
    ) -> Result<PatchOutcome, String> {
        let mut conn = self.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("cannot open a transaction: {e}"))?;
        let Some(row) = item_by_id(&tx, id).map_err(|e| e.to_string())? else {
            return Ok(PatchOutcome::NotFound);
        };
        if row.deleted_at.is_some() {
            return Ok(PatchOutcome::AlreadyDeleted);
        }
        let set_slice: &[String] = set.as_deref().unwrap_or(&[]);
        for album in set_slice.iter().chain(add.iter()).chain(remove.iter()) {
            if !album_exists(&tx, album).map_err(|e| e.to_string())? {
                return Ok(PatchOutcome::BadAlbum);
            }
        }
        let mut changed = false;
        if let Some(c) = caption {
            let c = clamp_chars(c, MAX_CAPTION_CHARS);
            if c != row.caption {
                tx.execute(
                    "UPDATE lib_items SET caption = ?2 WHERE id = ?1",
                    params![row.id, c],
                )
                .map_err(|e| e.to_string())?;
                changed = true;
            }
        }
        if let Some(s) = scope {
            if s.label() != row.scope {
                tx.execute(
                    "UPDATE lib_items SET scope = ?2 WHERE id = ?1",
                    params![row.id, s.label()],
                )
                .map_err(|e| e.to_string())?;
                changed = true;
            }
        }
        if let Some(set) = set {
            let current = live_members_of(&tx, &row.id)?;
            for album in &current {
                if !set.contains(album) {
                    let seq = next_seq(&tx).map_err(|e| e.to_string())?;
                    tombstone_membership(&tx, &row.id, album, seq)?;
                    changed = true;
                }
            }
            for album in set {
                if !current.contains(&album) {
                    add_membership(&tx, &row.id, &album)?;
                    changed = true;
                }
            }
        }
        for album in &add {
            if !live_membership(&tx, &row.id, album).map_err(|e| e.to_string())? {
                add_membership(&tx, &row.id, album)?;
                changed = true;
            }
        }
        for album in &remove {
            if live_membership(&tx, &row.id, album).map_err(|e| e.to_string())? {
                let seq = next_seq(&tx).map_err(|e| e.to_string())?;
                tombstone_membership(&tx, &row.id, album, seq)?;
                changed = true;
            }
        }
        if !changed {
            return Ok(PatchOutcome::Unchanged { item: row.json() });
        }
        let seq = next_seq(&tx).map_err(|e| e.to_string())?;
        tx.execute(
            &format!(
                "UPDATE lib_items SET seq = ?2, changed_by = ?3, updated_at = {NOW} WHERE id = ?1"
            ),
            params![row.id, seq, changed_by],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        let row = item_by_id(&conn, &row.id)
            .map_err(|e| e.to_string())?
            .ok_or("the item vanished")?;
        Ok(PatchOutcome::Updated {
            item: row.json(),
            seq,
        })
    }

    /// Take an item out of the library (it can be brought back for [`RETENTION_DAYS`] days).
    pub fn delete_item(&self, id: &str, changed_by: i64) -> Result<ItemDeleteOutcome, String> {
        let mut conn = self.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("cannot open a transaction: {e}"))?;
        let Some(row) = item_by_id(&tx, id).map_err(|e| e.to_string())? else {
            return Ok(ItemDeleteOutcome::NotFound);
        };
        if row.deleted_at.is_some() {
            return Ok(ItemDeleteOutcome::AlreadyDeleted);
        }
        let seq = next_seq(&tx).map_err(|e| e.to_string())?;
        tx.execute(
            &format!(
                "UPDATE lib_items SET deleted_at = {NOW}, seq = ?2, changed_by = ?3, \
                 updated_at = {NOW} WHERE id = ?1"
            ),
            params![row.id, seq, changed_by],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(ItemDeleteOutcome::Deleted { seq })
    }

    /// Bring a deleted item back, while its rows are still kept.
    pub fn restore_item(&self, id: &str, changed_by: i64) -> Result<ItemRestoreOutcome, String> {
        let mut conn = self.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("cannot open a transaction: {e}"))?;
        let Some(row) = item_by_id(&tx, id).map_err(|e| e.to_string())? else {
            return Ok(ItemRestoreOutcome::NotFound);
        };
        if row.purged {
            return Ok(ItemRestoreOutcome::Purged);
        }
        if row.deleted_at.is_none() {
            return Ok(ItemRestoreOutcome::NotDeleted);
        }
        let seq = next_seq(&tx).map_err(|e| e.to_string())?;
        tx.execute(
            &format!(
                "UPDATE lib_items SET deleted_at = NULL, seq = ?2, changed_by = ?3, \
                 updated_at = {NOW} WHERE id = ?1"
            ),
            params![row.id, seq, changed_by],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(ItemRestoreOutcome::Restored { seq })
    }
}

/// How an album call ended.
pub enum AlbumOutcome {
    Created { album: Value, seq: i64 },
    Updated { album: Value, seq: i64 },
    Unchanged { album: Value },
    NotFound,
    NameTaken,
    BadName,
    Builtin,
    Deleted { seq: i64 },
}

impl Library {
    /// Make an album. Live names are unique per scope and owner, ignoring case.
    pub fn create_album(
        &self,
        name: &str,
        scope: ItemScope,
        owner: i64,
    ) -> Result<AlbumOutcome, String> {
        let Some(name) = clean_album_name(name) else {
            return Ok(AlbumOutcome::BadName);
        };
        let mut conn = self.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("cannot open a transaction: {e}"))?;
        if album_with_name(&tx, &name, scope.label(), Some(owner)).map_err(|e| e.to_string())? {
            return Ok(AlbumOutcome::NameTaken);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let seq = next_seq(&tx).map_err(|e| e.to_string())?;
        tx.execute(
            &format!(
                "INSERT INTO lib_albums (id, name, builtin, owner_person, scope, created_at, \
                 seq, deleted_at) VALUES (?1, ?2, NULL, ?3, ?4, {NOW}, ?5, NULL)"
            ),
            params![id, name, owner, scope.label(), seq],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        let row = album_by_id(&conn, &id)
            .map_err(|e| e.to_string())?
            .ok_or("the album vanished")?;
        Ok(AlbumOutcome::Created {
            album: row.json(),
            seq,
        })
    }

    /// Rename or rescope an album. The built-in one cannot be changed.
    pub fn patch_album(
        &self,
        id: &str,
        name: Option<&str>,
        scope: Option<ItemScope>,
    ) -> Result<AlbumOutcome, String> {
        let mut conn = self.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("cannot open a transaction: {e}"))?;
        let Some(row) = album_by_id(&tx, id).map_err(|e| e.to_string())? else {
            return Ok(AlbumOutcome::NotFound);
        };
        if row.builtin.is_some() {
            return Ok(AlbumOutcome::Builtin);
        }
        let name = match name {
            Some(n) => match clean_album_name(n) {
                Some(n) => n,
                None => return Ok(AlbumOutcome::BadName),
            },
            None => row.name.clone(),
        };
        let scope = scope
            .map(|s| s.label().to_owned())
            .unwrap_or(row.scope.clone());
        if name == row.name && scope == row.scope {
            return Ok(AlbumOutcome::Unchanged { album: row.json() });
        }
        let taken: bool = tx
            .query_row(
                "SELECT COUNT(*) > 0 FROM lib_albums WHERE deleted_at IS NULL AND id != ?4 \
                 AND name COLLATE NOCASE = ?1 AND scope = ?2 \
                 AND COALESCE(owner_person, -1) = COALESCE(?3, -1)",
                params![name, scope, row.owner_person, row.id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if taken {
            return Ok(AlbumOutcome::NameTaken);
        }
        let seq = next_seq(&tx).map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE lib_albums SET name = ?2, scope = ?3, seq = ?4 WHERE id = ?1",
            params![row.id, name, scope, seq],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        let row = album_by_id(&conn, &row.id)
            .map_err(|e| e.to_string())?
            .ok_or("the album vanished")?;
        Ok(AlbumOutcome::Updated {
            album: row.json(),
            seq,
        })
    }

    /// Take an album out (its items stay; the memberships are taken back, so a mirror learns the
    /// items are no longer in it). The built-in one cannot be deleted.
    pub fn delete_album(&self, id: &str) -> Result<AlbumOutcome, String> {
        let mut conn = self.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("cannot open a transaction: {e}"))?;
        let Some(row) = album_by_id(&tx, id).map_err(|e| e.to_string())? else {
            return Ok(AlbumOutcome::NotFound);
        };
        if row.builtin.is_some() {
            return Ok(AlbumOutcome::Builtin);
        }
        let seq = next_seq(&tx).map_err(|e| e.to_string())?;
        tx.execute(
            &format!("UPDATE lib_albums SET deleted_at = {NOW}, seq = ?2 WHERE id = ?1"),
            params![row.id, seq],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE lib_item_albums SET deleted = 1, seq = ?2 \
             WHERE album_id = ?1 AND deleted = 0",
            params![row.id, seq],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(AlbumOutcome::Deleted { seq })
    }
}

/// The EXPIRE query: live items whose only album is the built-in one and that are older than the
/// cutoff (`?1`).
const EXPIRE_SQL: &str = "SELECT i.id FROM lib_items i \
     WHERE i.deleted_at IS NULL AND i.purged = 0 \
       AND EXISTS (SELECT 1 FROM lib_item_albums m \
                    WHERE m.item_id = i.id AND m.deleted = 0 AND m.album_id = 'inbox') \
       AND NOT EXISTS (SELECT 1 FROM lib_item_albums m \
                    WHERE m.item_id = i.id AND m.deleted = 0 AND m.album_id != 'inbox') \
       AND i.created_at < ?1";

/// What one sweep did.
#[derive(Debug, Default)]
pub struct SweepReport {
    pub expired: usize,
    pub purged: usize,
    pub blobs: usize,
    pub tmp: usize,
    /// The last number a sweep took, or 0 when it changed nothing (so a caller knows whether to
    /// tell the machines anything changed).
    pub last_seq: i64,
}

impl Library {
    /// Items that have sat only in the built-in album past their days are taken out; items kept
    /// past the retention are purged; blobs no row references any more are removed; and the
    /// leftovers of uploads that never finished are cleared. `now_ms` is the hub's clock, passed
    /// in so a test can sweep against any time. Run on the blocking pool.
    pub fn sweep(&self, now_ms: i64) -> Result<SweepReport, String> {
        let mut report = SweepReport::default();
        let now_iso = iso_utc(now_ms);
        let mut conn = self.lock();
        // Out of date in the built-in album: past the days it may sit there.
        if self.limits.inbox_days > 0 {
            let cutoff = iso_utc(
                now_ms.saturating_sub(i64::from(self.limits.inbox_days).saturating_mul(86_400_000)),
            );
            let ids: Vec<String> = conn
                .prepare(EXPIRE_SQL)
                .map_err(|e| e.to_string())?
                .query_map(params![cutoff], |r| r.get(0))
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .collect();
            for id in ids {
                let tx = conn
                    .transaction()
                    .map_err(|e| format!("cannot open a transaction: {e}"))?;
                let seq = next_seq(&tx).map_err(|e| e.to_string())?;
                tx.execute(
                    "UPDATE lib_items SET deleted_at = ?2, seq = ?3, changed_by = NULL, \
                     updated_at = ?2 WHERE id = ?1",
                    params![id, now_iso, seq],
                )
                .map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
                report.expired += 1;
                report.last_seq = seq;
            }
        }
        // Items kept past the retention are purged: their rows stay as tombstones that say so,
        // their memberships go, and their blobs become removable.
        let cutoff = iso_utc(now_ms.saturating_sub(RETENTION_DAYS * 86_400_000));
        let ids: Vec<String> = conn
            .prepare(
                "SELECT id FROM lib_items WHERE deleted_at IS NOT NULL AND purged = 0 \
                 AND deleted_at < ?1",
            )
            .map_err(|e| e.to_string())?
            .query_map(params![cutoff], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .collect();
        for id in ids {
            let tx = conn
                .transaction()
                .map_err(|e| format!("cannot open a transaction: {e}"))?;
            let seq = next_seq(&tx).map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM lib_item_albums WHERE item_id = ?1",
                params![id],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "UPDATE lib_items SET purged = 1, seq = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, seq, now_iso],
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            report.purged += 1;
            report.last_seq = seq;
        }
        // Blobs no row references any more (live or kept), older than the sweep's hour, go. A
        // moment-old blob is left for the next sweep, in case an upload referencing it is arriving.
        let referenced: HashSet<String> = {
            let mut set = HashSet::new();
            let mut stmt = conn
                .prepare(
                    "SELECT sha256 FROM lib_items WHERE purged = 0 \
                     UNION SELECT preview_sha FROM lib_items WHERE purged = 0 AND preview_sha IS NOT NULL \
                     UNION SELECT readable_sha FROM lib_items WHERE purged = 0 AND readable_sha IS NOT NULL",
                )
                .map_err(|e| e.to_string())?;
            let found = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            for sha in found {
                set.insert(sha.map_err(|e| e.to_string())?);
            }
            set
        };
        let older = SystemTime::UNIX_EPOCH
            + Duration::from_millis(now_ms.saturating_sub(SWEEP_AGE_MS).max(0) as u64);
        if let Ok(families) = std::fs::read_dir(self.dir.join("blobs")) {
            for aa in families.filter_map(Result::ok) {
                report.blobs += sweep_files(&aa.path(), &older, |name| !referenced.contains(name));
            }
        }
        report.tmp += sweep_files(&self.dir.join("tmp"), &older, |_| true);
        Ok(report)
    }
}

/// Remove the files in `dir` that `goes` says go and that are older than `older`, and say how
/// many went.
fn sweep_files(dir: &Path, older: &SystemTime, goes: impl Fn(&str) -> bool) -> usize {
    let mut removed = 0;
    let Ok(files) = std::fs::read_dir(dir) else {
        return 0;
    };
    for file in files.filter_map(Result::ok) {
        let Ok(md) = file.metadata() else {
            continue;
        };
        let name = file.file_name().to_string_lossy().into_owned();
        if !goes(&name) {
            continue;
        }
        let Ok(modified) = md.modified() else {
            continue;
        };
        if modified < *older && std::fs::remove_file(file.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// The next number every change takes.
fn next_seq(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row(
        "UPDATE lib_seq SET seq = seq + 1 WHERE id = 1 RETURNING seq",
        [],
        |r| r.get(0),
    )
}

fn item_by_id(conn: &Connection, id: &str) -> rusqlite::Result<Option<ItemRow>> {
    conn.prepare(&format!("SELECT {ITEM_COLS} FROM lib_items WHERE id = ?1"))?
        .query_row(params![id], ItemRow::from_row)
        .optional()
}

fn item_by_client(
    conn: &Connection,
    source_client: i64,
    client_id: &str,
) -> rusqlite::Result<Option<ItemRow>> {
    conn.prepare(&format!(
        "SELECT {ITEM_COLS} FROM lib_items WHERE source_client = ?1 AND client_id = ?2"
    ))?
    .query_row(params![source_client, client_id], ItemRow::from_row)
    .optional()
}

fn album_by_id(conn: &Connection, id: &str) -> rusqlite::Result<Option<AlbumRow>> {
    conn.prepare(&format!(
        "SELECT {ALBUM_COLS} FROM lib_albums WHERE id = ?1"
    ))?
    .query_row(params![id], AlbumRow::from_row)
    .optional()
}

fn album_exists(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT COUNT(*) > 0 FROM lib_albums WHERE id = ?1 AND deleted_at IS NULL",
        params![id],
        |r| r.get(0),
    )
}

fn album_with_name(
    conn: &Connection,
    name: &str,
    scope: &str,
    owner: Option<i64>,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT COUNT(*) > 0 FROM lib_albums WHERE deleted_at IS NULL \
         AND name COLLATE NOCASE = ?1 AND scope = ?2 AND COALESCE(owner_person, -1) = COALESCE(?3, -1)",
        params![name, scope, owner],
        |r| r.get(0),
    )
}

/// The album `albumName` names: the first live one with that name (any owner), or a new Shared
/// one owned by `owner` when no live album has it.
fn find_or_make_album(conn: &Connection, name: &str, owner: i64) -> Result<String, String> {
    let Some(name) = clean_album_name(name) else {
        return Err("That album name cannot be stored.".to_owned());
    };
    let found: Option<String> = conn
        .prepare(
            "SELECT id FROM lib_albums WHERE deleted_at IS NULL AND name COLLATE NOCASE = ?1 \
             ORDER BY created_at, id LIMIT 1",
        )
        .map_err(|e| e.to_string())?
        .query_row(params![name], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some(id) = found {
        return Ok(id);
    }
    let id = uuid::Uuid::new_v4().to_string();
    let seq = next_seq(conn).map_err(|e| e.to_string())?;
    conn.execute(
        &format!(
            "INSERT INTO lib_albums (id, name, builtin, owner_person, scope, created_at, seq, \
             deleted_at) VALUES (?1, ?2, NULL, ?3, 'everyone', {NOW}, ?4, NULL)"
        ),
        params![id, name, owner, seq],
    )
    .map_err(|e| e.to_string())?;
    Ok(id)
}

/// The albums an item is live in.
fn live_members_of(conn: &Connection, item_id: &str) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT album_id FROM lib_item_albums WHERE item_id = ?1 AND deleted = 0")
        .map_err(|e| e.to_string())?;
    let found = stmt
        .query_map(params![item_id], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for album in found {
        out.push(album.map_err(|e| e.to_string())?);
    }
    Ok(out)
}

fn live_membership(conn: &Connection, item_id: &str, album_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT COUNT(*) > 0 FROM lib_item_albums WHERE item_id = ?1 AND album_id = ?2 AND deleted = 0",
        params![item_id, album_id],
        |r| r.get(0),
    )
}

/// Put an item in an album: make the membership, or bring a taken-back one back.
fn add_membership(conn: &Connection, item_id: &str, album_id: &str) -> Result<(), String> {
    if live_membership(conn, item_id, album_id).map_err(|e| e.to_string())? {
        return Ok(());
    }
    let exists: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM lib_item_albums WHERE item_id = ?1 AND album_id = ?2",
            params![item_id, album_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let seq = next_seq(conn).map_err(|e| e.to_string())?;
    if exists {
        conn.execute(
            "UPDATE lib_item_albums SET deleted = 0, seq = ?3 WHERE item_id = ?1 AND album_id = ?2",
            params![item_id, album_id, seq],
        )
        .map_err(|e| e.to_string())?;
    } else {
        conn.execute(
            &format!(
                "INSERT INTO lib_item_albums (item_id, album_id, added_at, seq, deleted) \
                 VALUES (?1, ?2, {NOW}, ?3, 0)"
            ),
            params![item_id, album_id, seq],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn tombstone_membership(
    conn: &Connection,
    item_id: &str,
    album_id: &str,
    seq: i64,
) -> Result<(), String> {
    conn.execute(
        "UPDATE lib_item_albums SET deleted = 1, seq = ?3 WHERE item_id = ?1 AND album_id = ?2 \
         AND deleted = 0",
        params![item_id, album_id, seq],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// How much the library holds: the distinct original blobs of its live items.
fn used_bytes(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT COALESCE(SUM(sz), 0) FROM (SELECT MAX(size) AS sz FROM lib_items \
         WHERE deleted_at IS NULL GROUP BY sha256)",
        [],
        |r| r.get(0),
    )
}

/// Move a streamed file to its blob's place, keeping the blob when one is already there.
fn move_blob(dir: &Path, sha: &str, tmp: &Path) -> Result<(), String> {
    let prefix = sha.get(..2).unwrap_or("");
    let blob = dir.join("blobs").join(prefix).join(sha);
    if blob.exists() {
        let _ = std::fs::remove_file(tmp);
        return Ok(());
    }
    if let Some(parent) = blob.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::rename(tmp, &blob).map_err(|e| format!("cannot store the file: {e}"))?;
    Ok(())
}

/// An ISO-8601 UTC timestamp from milliseconds since the epoch, in the shape the database's own
/// `strftime('%Y-%m-%dT%H:%M:%fZ','now')` writes, so the two compare as plain text.
pub fn iso_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60,
        millis
    )
}

/// The calendar date of a day count since the Unix epoch (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

/// A file name made safe to store and to show: the last path component on either separator style,
/// no control characters, no Windows device name, no trailing dots or spaces, and at most 120
/// bytes, cut on a character boundary with the extension kept when it fits. Empty when nothing is
/// left to store.
pub fn clean_name(raw: &str) -> String {
    let mut name = raw.rsplit(['/', '\\']).next().unwrap_or("").to_owned();
    name.retain(|c| !c.is_control());
    while name.ends_with('.') || name.ends_with(' ') {
        name.pop();
    }
    const DEVICES: [&str; 22] = [
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
        "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    let stem = name.split('.').next().unwrap_or("").to_ascii_lowercase();
    if DEVICES.contains(&stem.as_str()) {
        name.insert(0, '_');
    }
    cut_bytes(&name, MAX_NAME_BYTES)
}

/// An album name made safe to store: no control characters, trimmed, at most 120 characters.
/// `None` when nothing is left.
pub fn clean_album_name(raw: &str) -> Option<String> {
    let collected: String = raw.chars().filter(|c| !c.is_control()).collect();
    let cut: String = collected
        .trim()
        .chars()
        .take(MAX_ALBUM_NAME_CHARS)
        .collect();
    let name = cut.trim_end();
    if name.is_empty() {
        None
    } else {
        Some(name.to_owned())
    }
}

/// Cut `s` to at most `max` bytes on a character boundary, keeping the extension when the
/// extension itself fits.
fn cut_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    if let Some(dot) = s.rfind('.').filter(|d| *d > 0) {
        let ext = &s[dot..];
        if ext.len() < max {
            let mut end = max - ext.len();
            while end > 0 && !s.is_char_boundary(end) {
                end -= 1;
            }
            return format!("{}{}", &s[..end], ext);
        }
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// The first `n` characters of `s`.
pub fn clamp_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// What the first bytes of a file say about it: its type, and its size in pixels when the header
/// carries one.
pub struct Judged {
    pub mime: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// The type to store for an uploaded file. The bytes decide: when [`images::sniff_any`] knows the
/// file (a picture, HEIC, HEIF, AVIF, a PDF) that wins over whatever the uploader declared. When
/// the bytes say nothing, the declared type is kept only if it is a plain document type; a
/// declared picture the bytes do not confirm, or anything that could run in a browser (HTML, SVG,
/// a script), is stored as `application/octet-stream` so no browser ever renders it from the hub.
pub fn judge_type(head: &[u8], declared: Option<&str>) -> Judged {
    if let Some(found) = images::sniff_any(head) {
        let dims = found.kind().and_then(|k| images::dimensions(k, head));
        return Judged {
            mime: found.mime().to_owned(),
            width: dims.map(|d| d.0),
            height: dims.map(|d| d.1),
        };
    }
    let plain = |t: &str| {
        !t.is_empty()
            && t.len() <= 100
            && t.chars().all(|c| c.is_ascii_graphic())
            && !t.starts_with("image/")
            && !["html", "svg", "javascript", "xhtml"]
                .iter()
                .any(|bad| t.contains(bad))
    };
    let mime = match declared.map(str::trim) {
        Some(t) if plain(t) => t.to_owned(),
        _ => "application/octet-stream".to_owned(),
    };
    Judged {
        mime,
        width: None,
        height: None,
    }
}

/// Whether an item or album with this scope shows in a list that names nobody: everything shared
/// does, and a personal one shows to its owner only. A list that names a person (or `any`) shows
/// everyone's, which is what `named` says.
pub fn visible_by_default(scope: ItemScope, owner: i64, viewer: i64, named: bool) -> bool {
    match scope {
        ItemScope::Everyone => true,
        ItemScope::Me => named || owner == viewer,
    }
}

/// Whether a phone of `viewer` may read this item's bytes: it is still in the library, and the
/// person sees it by default. An item whose scope is not known is shown to nobody.
pub fn readable_on_phone(row: &ItemRow, viewer: i64) -> bool {
    row.deleted_at.is_none()
        && ItemScope::parse(&row.scope)
            .is_some_and(|scope| visible_by_default(scope, row.owner_person, viewer, false))
}

/// Whether an item has been promoted: in any album other than the built-in one. `in_inbox` is,
/// for each album the item is live in, whether that album is the built-in one.
pub fn is_promoted(in_inbox: &[bool]) -> bool {
    in_inbox.iter().any(|inbox| !inbox)
}

/// Whether an item that has lived `age_ms` and sits only in the built-in album is old enough for
/// the sweep to take out: past `inbox_days` (strictly), with 0 meaning never. An item in no album,
/// or in any album but the built-in one, never expires.
pub fn is_expired(age_ms: i64, in_inbox: &[bool], inbox_days: i64) -> bool {
    inbox_days > 0
        && !in_inbox.is_empty()
        && in_inbox.iter().all(|inbox| *inbox)
        && age_ms > inbox_days.saturating_mul(86_400_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG head: the signature, then an IHDR chunk whose data begins with the width and height.
    fn png_head(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
        b.extend_from_slice(&13u32.to_be_bytes());
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b
    }

    /// A JPEG head: SOI, then a start-of-frame segment (marker, length, precision, the two sizes),
    /// then a pad byte so the walk's window fits.
    fn jpeg_head(w: u16, h: u16) -> Vec<u8> {
        let mut b = vec![0xff, 0xd8, 0xff, 0xc0];
        b.extend_from_slice(&9u16.to_be_bytes());
        b.push(8);
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.push(0);
        b
    }

    /// A WebP head: RIFF, WEBP, then the VP8X chunk whose payload is the flags, three reserved
    /// bytes, and the width and height minus one.
    fn webp_head(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"RIFF".to_vec();
        b.extend_from_slice(&22u32.to_le_bytes());
        b.extend_from_slice(b"WEBP");
        b.extend_from_slice(b"VP8X");
        b.extend_from_slice(&10u32.to_le_bytes());
        b.push(0);
        b.extend_from_slice(&[0, 0, 0]);
        let wm1 = (w - 1).to_le_bytes();
        b.extend_from_slice(&wm1[..3]);
        let hm1 = (h - 1).to_le_bytes();
        b.extend_from_slice(&hm1[..3]);
        b
    }

    /// A GIF head: the signature, then the width and the height.
    fn gif_head(w: u16, h: u16) -> Vec<u8> {
        let mut b = b"GIF89a".to_vec();
        b.extend_from_slice(&w.to_le_bytes());
        b.extend_from_slice(&h.to_le_bytes());
        b
    }

    /// An ISO base-media head: a size placeholder, "ftyp", the major brand, the compatible brands.
    fn ftyp_head(major: &[u8; 4], brands: &[&[u8; 4]]) -> Vec<u8> {
        let mut b = vec![0, 0, 0, 0];
        b.extend_from_slice(b"ftyp");
        b.extend_from_slice(major);
        for brand in brands {
            b.extend_from_slice(*brand);
        }
        b
    }

    #[test]
    fn type_is_judged_by_the_bytes() {
        let png = png_head(640, 480);
        let jpeg = jpeg_head(640, 480);
        let webp = webp_head(320, 240);
        let gif = gif_head(120, 100);
        let pdf = b"%PDF-1.7\n%\x00\x00\n".to_vec();
        let junk = b"not anything a browser would draw".to_vec();
        type Case<'a> = (
            &'static str,
            &'a [u8],
            Option<&'static str>,
            &'static str,
            Option<(u32, u32)>,
        );
        let cases: &[Case] = &[
            ("png", &png, None, "image/png", Some((640, 480))),
            (
                "the bytes beat the declared type",
                &png,
                Some("text/plain"),
                "image/png",
                Some((640, 480)),
            ),
            ("jpeg", &jpeg, None, "image/jpeg", Some((640, 480))),
            ("webp", &webp, None, "image/webp", Some((320, 240))),
            ("gif", &gif, None, "image/gif", Some((120, 100))),
            (
                "heic",
                &ftyp_head(b"heic", &[b"mif1"]),
                None,
                "image/heic",
                None,
            ),
            (
                "heif",
                &ftyp_head(b"mif1", &[b"msf1"]),
                None,
                "image/heif",
                None,
            ),
            (
                "avif",
                &ftyp_head(b"avif", &[b"avis"]),
                None,
                "image/avif",
                None,
            ),
            ("pdf", &pdf, None, "application/pdf", None),
            (
                "a declared picture the bytes do not confirm",
                &junk,
                Some("image/png"),
                "application/octet-stream",
                None,
            ),
            (
                "nothing declared",
                &junk,
                None,
                "application/octet-stream",
                None,
            ),
            (
                "html",
                &junk,
                Some("text/html"),
                "application/octet-stream",
                None,
            ),
            (
                "svg",
                &junk,
                Some("image/svg+xml"),
                "application/octet-stream",
                None,
            ),
            (
                "a script",
                &junk,
                Some("text/javascript"),
                "application/octet-stream",
                None,
            ),
            (
                "a document type the bytes do not know is kept",
                &junk,
                Some("application/pdf"),
                "application/pdf",
                None,
            ),
            (
                "a type with a space in it is not",
                &junk,
                Some("application/x  zip"),
                "application/octet-stream",
                None,
            ),
        ];
        for (label, head, declared, mime, dims) in cases {
            let judged = judge_type(head, *declared);
            assert_eq!(judged.mime.as_str(), *mime, "{label}");
            let got = match (judged.width, judged.height) {
                (Some(w), Some(h)) => Some((w, h)),
                _ => None,
            };
            assert_eq!(got, *dims, "{label}");
        }
    }

    #[test]
    fn visibility_promotion_and_expiry() {
        // A list that names nobody shows shared things and the caller's own personal ones; naming
        // a person shows everyone's.
        assert!(visible_by_default(ItemScope::Everyone, 1, 2, false));
        assert!(visible_by_default(ItemScope::Me, 2, 2, false));
        assert!(!visible_by_default(ItemScope::Me, 1, 2, false));
        assert!(visible_by_default(ItemScope::Me, 1, 2, true));

        // Promoted means in any album but the built-in one.
        assert!(!is_promoted(&[]));
        assert!(!is_promoted(&[true]));
        assert!(!is_promoted(&[true, true]));
        assert!(is_promoted(&[true, false]));
        assert!(is_promoted(&[false]));

        // Expiry: only an item whose every album is the built-in one, strictly past the days;
        // 0 means never, and an item in no album or in a real album never expires.
        let day = 86_400_000i64;
        assert!(!is_expired(29 * day, &[true], 30));
        assert!(!is_expired(30 * day, &[true], 30));
        assert!(is_expired(30 * day + 1, &[true], 30));
        assert!(!is_expired(365 * day, &[], 30));
        assert!(!is_expired(365 * day, &[true, false], 30));
        assert!(!is_expired(365 * day, &[true], 0));
        assert!(is_expired(day + 1, &[true], 1));
    }
}
