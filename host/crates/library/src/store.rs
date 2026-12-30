//! The mirror: the hub's library rows kept on this PC, and the queries the ops run over them.
//!
//! Every person's rows live here — shared and personal, live and deleted — because the default
//! view ("Shared items, plus this person's own personal ones") is decided by the machine, never
//! by the hub: a personal item is a default view, never a permission, so any person can name
//! another and see theirs. The file bytes are not here: the sync announces what arrived and the
//! fetch layer brings the originals; `library_files` records what landed.
//!
//! The tables are created by [`init`], registered with the app's migrations.

use rusqlite::{params, types::Value};
use serde_json::{json, Value as Json};

use helm_core::db::Database;

/// The built-in album's id, as the hub names it ("Sent from mobile").
pub const INBOX: &str = "inbox";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS library_items (
  id           TEXT PRIMARY KEY,
  owner        INTEGER NOT NULL,
  scope        TEXT NOT NULL DEFAULT 'everyone',
  caption      TEXT NOT NULL DEFAULT '',
  name         TEXT NOT NULL DEFAULT '',
  mime         TEXT NOT NULL DEFAULT '',
  size         INTEGER NOT NULL DEFAULT 0,
  sha256       TEXT NOT NULL DEFAULT '',
  width        INTEGER,
  height       INTEGER,
  taken_at     TEXT,
  created_at   TEXT NOT NULL DEFAULT '',
  source_kind  TEXT NOT NULL DEFAULT '',
  source_client INTEGER NOT NULL DEFAULT 0,
  source_label TEXT NOT NULL DEFAULT '',
  source_chat  TEXT,
  client_id    TEXT NOT NULL DEFAULT '',
  preview_sha  TEXT,
  readable_sha TEXT,
  seq          INTEGER NOT NULL DEFAULT 0,
  deleted_at   TEXT,
  updated_at   TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS library_items_seq ON library_items(seq);
CREATE INDEX IF NOT EXISTS library_items_created ON library_items(created_at);
CREATE TABLE IF NOT EXISTS library_albums (
  id         TEXT PRIMARY KEY,
  name       TEXT NOT NULL DEFAULT '',
  builtin    TEXT,
  scope      TEXT NOT NULL DEFAULT 'everyone',
  owner      INTEGER,
  created_at TEXT NOT NULL DEFAULT '',
  seq        INTEGER NOT NULL DEFAULT 0,
  deleted_at TEXT
);
CREATE TABLE IF NOT EXISTS library_item_albums (
  item_id  TEXT NOT NULL,
  album_id TEXT NOT NULL,
  seq      INTEGER NOT NULL DEFAULT 0,
  deleted  INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (item_id, album_id)
);
CREATE TABLE IF NOT EXISTS library_state (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS library_files (
  item_id      TEXT NOT NULL,
  kind         TEXT NOT NULL,
  path         TEXT NOT NULL,
  sha256       TEXT NOT NULL DEFAULT '',
  size         INTEGER NOT NULL DEFAULT 0,
  fetched_at   INTEGER NOT NULL DEFAULT 0,
  last_used_at INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (item_id, kind)
);
CREATE TABLE IF NOT EXISTS library_undo (
  token      TEXT PRIMARY KEY,
  kind       TEXT NOT NULL DEFAULT '',
  payload    TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL DEFAULT 0
);
";

/// Create the mirror's tables (an initializer: runs on every start, creates what is missing).
pub fn init(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(SCHEMA)
}

// ---------------------------------------------------------------- state

const K_SEQ: &str = "synced_seq";
const K_UNSEEN: &str = "unseen";
const K_LAST_SEEN: &str = "last_seen_seq";
const K_INBOX_DAYS: &str = "inbox_days";
/// 1 while the pages of an empty mirror's history are still coming in.
const K_HISTORY: &str = "history_pending";

fn state_i(tx: &rusqlite::Transaction<'_>, key: &str) -> rusqlite::Result<i64> {
    let value: String = tx
        .query_row(
            "SELECT value FROM library_state WHERE key = ?1",
            [key],
            |r| r.get(0),
        )
        .unwrap_or_default();
    Ok(value.parse().unwrap_or(0))
}

fn set_state(tx: &rusqlite::Transaction<'_>, key: &str, value: i64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO library_state (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value.to_string()],
    )?;
    Ok(())
}

/// The seq the mirror is synced up to.
pub fn seq(db: &Database) -> i64 {
    db.snapshot(|tx| state_i(tx, K_SEQ)).unwrap_or(0).max(0)
}

/// Whether the first sync of an empty mirror stopped before its last page.
pub fn history_pending(db: &Database) -> bool {
    db.snapshot(|tx| state_i(tx, K_HISTORY)).unwrap_or(0) != 0
}

/// Items that arrived since the Library was last opened.
pub fn unseen(db: &Database) -> i64 {
    db.snapshot(|tx| state_i(tx, K_UNSEEN)).unwrap_or(0).max(0)
}

/// The Library was opened: the unseen count goes back to nothing.
pub fn mark_seen(db: &Database) {
    let _ = db.write(|tx| {
        let seen = state_i(tx, K_SEQ)?;
        set_state(tx, K_UNSEEN, 0)?;
        set_state(tx, K_LAST_SEEN, seen)
    });
}

/// The hub's inbox-days knob, remembered when its status was last read.
pub fn inbox_days(db: &Database) -> i64 {
    db.snapshot(|tx| state_i(tx, K_INBOX_DAYS))
        .unwrap_or(0)
        .max(0)
}

pub fn set_inbox_days(db: &Database, days: i64) {
    let _ = db.write(|tx| set_state(tx, K_INBOX_DAYS, days.max(0)));
}

// ---------------------------------------------------------------- applying a page

/// One applied changes page, as the fetch and arrival layers see it.
pub struct Applied {
    /// The mirror's seq after the page.
    pub seq: i64,
    /// Items that arrived for the first time with this page (live rows, as the hub sent them).
    pub fresh: Vec<Json>,
    /// Item ids the hub removed for good.
    pub purged: Vec<String>,
    /// True while an empty mirror takes its history in: that is not new arrivals.
    pub first_sync: bool,
}

/// Apply one changes-feed page — items, albums and memberships — in this one transaction, then
/// move the synced seq on and count the new arrivals. `count_fresh` is false on the first sync of
/// an empty mirror: its history is not new arrivals. That is remembered until its last page, so a
/// sync that stops half way does not count the rest.
pub fn apply_page(
    tx: &rusqlite::Transaction<'_>,
    feed: &Json,
    count_fresh: bool,
) -> rusqlite::Result<Applied> {
    let mut fresh = Vec::new();
    let mut purged = Vec::new();

    for row in feed
        .get("items")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = row.get("id").and_then(Json::as_str) else {
            continue;
        };
        if row.get("deleted").and_then(Json::as_bool).unwrap_or(false) {
            if row.get("purged").and_then(Json::as_bool).unwrap_or(false) {
                tx.execute("DELETE FROM library_items WHERE id = ?1", [id])?;
                tx.execute("DELETE FROM library_item_albums WHERE item_id = ?1", [id])?;
                purged.push(id.to_owned());
            } else {
                // Soft-deleted: the hub keeps it for its undo window, so the mirror keeps the
                // row and marks it gone; a restore sends the full row again.
                tx.execute(
                    "UPDATE library_items SET deleted_at = COALESCE(deleted_at, ''), seq = ?2 \
                     WHERE id = ?1",
                    params![id, seq_of(row)],
                )?;
            }
            continue;
        }
        let existed: bool = tx
            .query_row("SELECT 1 FROM library_items WHERE id = ?1", [id], |_| {
                Ok(true)
            })
            .unwrap_or(false);
        upsert_item(tx, row)?;
        // Fresh is what the page brought for the first time, whether or not the unseen count
        // takes it: the first sync of an empty mirror is history for the badge, but the fetch
        // layer still wants to know what is there to bring down.
        if !existed {
            fresh.push(row.clone());
        }
    }

    for row in feed
        .get("albums")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = row.get("id").and_then(Json::as_str) else {
            continue;
        };
        if row.get("deleted").and_then(Json::as_bool).unwrap_or(false) {
            tx.execute("DELETE FROM library_albums WHERE id = ?1", [id])?;
            tx.execute("DELETE FROM library_item_albums WHERE album_id = ?1", [id])?;
            continue;
        }
        tx.execute(
            "INSERT INTO library_albums (id, name, builtin, scope, owner, created_at, seq, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, builtin = excluded.builtin,
               scope = excluded.scope, owner = excluded.owner, seq = excluded.seq, deleted_at = NULL",
            params![
                id,
                row.get("name").and_then(Json::as_str).unwrap_or(""),
                row.get("builtin").and_then(Json::as_str),
                row.get("scope").and_then(Json::as_str).unwrap_or("everyone"),
                row.get("owner").and_then(Json::as_i64),
                row.get("createdAt").and_then(Json::as_str).unwrap_or(""),
                seq_of(row),
            ],
        )?;
    }

    for row in feed
        .get("memberships")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
    {
        let (Some(item), Some(album)) = (
            row.get("item").and_then(Json::as_str),
            row.get("album").and_then(Json::as_str),
        ) else {
            continue;
        };
        if row.get("deleted").and_then(Json::as_bool).unwrap_or(false) {
            tx.execute(
                "DELETE FROM library_item_albums WHERE item_id = ?1 AND album_id = ?2",
                params![item, album],
            )?;
        } else {
            tx.execute(
                "INSERT INTO library_item_albums (item_id, album_id, seq, deleted)
                 VALUES (?1, ?2, ?3, 0)
                 ON CONFLICT(item_id, album_id) DO UPDATE SET seq = excluded.seq, deleted = 0",
                params![item, album, seq_of(row)],
            )?;
        }
    }

    // The seq never goes backwards: the page's own number, or the mirror's, whichever is newer.
    let feed_seq = seq_of(feed);
    let current = state_i(tx, K_SEQ)?;
    set_state(tx, K_SEQ, feed_seq.max(current))?;
    if !count_fresh {
        let more = feed.get("more").and_then(Json::as_bool).unwrap_or(false);
        set_state(tx, K_HISTORY, i64::from(more))?;
    }
    if count_fresh && !fresh.is_empty() {
        let seen = state_i(tx, K_UNSEEN)?;
        set_state(tx, K_UNSEEN, seen + fresh.len() as i64)?;
    }

    Ok(Applied {
        seq: feed_seq.max(current),
        fresh,
        purged,
        first_sync: !count_fresh,
    })
}

fn seq_of(row: &Json) -> i64 {
    row.get("seq").and_then(Json::as_i64).unwrap_or(0)
}

fn upsert_item(tx: &rusqlite::Transaction<'_>, row: &Json) -> rusqlite::Result<()> {
    let id = row.get("id").and_then(Json::as_str).unwrap_or("");
    tx.execute(
        "INSERT INTO library_items (id, owner, scope, caption, name, mime, size, sha256, width,
             height, taken_at, created_at, source_kind, source_client, source_label, source_chat,
             client_id, preview_sha, readable_sha, seq, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                 ?18, ?19, ?20, ?21)
         ON CONFLICT(id) DO UPDATE SET scope = excluded.scope, caption = excluded.caption,
           name = excluded.name, mime = excluded.mime, size = excluded.size,
           sha256 = excluded.sha256, width = excluded.width, height = excluded.height,
           taken_at = excluded.taken_at, created_at = excluded.created_at,
           source_kind = excluded.source_kind, source_client = excluded.source_client,
           source_label = excluded.source_label, source_chat = excluded.source_chat,
           client_id = excluded.client_id, preview_sha = excluded.preview_sha,
           readable_sha = excluded.readable_sha, seq = excluded.seq, deleted_at = NULL,
           updated_at = excluded.updated_at",
        params![
            id,
            row.get("owner").and_then(Json::as_i64).unwrap_or(0),
            row.get("scope")
                .and_then(Json::as_str)
                .unwrap_or("everyone"),
            row.get("caption").and_then(Json::as_str).unwrap_or(""),
            row.get("name").and_then(Json::as_str).unwrap_or(""),
            row.get("mime").and_then(Json::as_str).unwrap_or(""),
            row.get("size").and_then(Json::as_i64).unwrap_or(0),
            row.get("sha256").and_then(Json::as_str).unwrap_or(""),
            row.get("width").and_then(Json::as_i64),
            row.get("height").and_then(Json::as_i64),
            row.get("takenAt").and_then(Json::as_str),
            row.get("createdAt").and_then(Json::as_str).unwrap_or(""),
            row.get("sourceKind").and_then(Json::as_str).unwrap_or(""),
            row.get("sourceClient").and_then(Json::as_i64).unwrap_or(0),
            row.get("sourceLabel").and_then(Json::as_str).unwrap_or(""),
            row.get("sourceChat").and_then(Json::as_str),
            row.get("clientId").and_then(Json::as_str).unwrap_or(""),
            row.get("previewSha").and_then(Json::as_str),
            row.get("readableSha").and_then(Json::as_str),
            seq_of(row),
            row.get("updatedAt").and_then(Json::as_str).unwrap_or(""),
        ],
    )?;
    Ok(())
}

// ---------------------------------------------------------------- views

/// Whom a list or album query shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// Shared items, plus this person's own personal ones. `None`: no person is linked yet, so
    /// only the shared ones.
    Default(Option<i64>),
    /// One person's items, every scope (naming a person lists theirs).
    Person(i64),
    /// Everything, every scope.
    All,
}

impl View {
    /// The SQL that limits rows to this view, with `?1` as its one placeholder (empty when the
    /// view needs no value). `item`: the rows are items (`i.`), else albums (`a.`).
    fn sql(&self, item: bool) -> &'static str {
        match self {
            View::Default(Some(_)) => {
                if item {
                    "(i.scope = 'everyone' OR i.owner = ?1)"
                } else {
                    "(a.scope = 'everyone' OR a.owner = ?1)"
                }
            }
            View::Default(None) => {
                if item {
                    "i.scope = 'everyone'"
                } else {
                    "a.scope = 'everyone'"
                }
            }
            View::Person(_) => {
                if item {
                    "i.owner = ?1"
                } else {
                    "a.owner = ?1"
                }
            }
            View::All => "1 = 1",
        }
    }

    /// The one bind value the view's SQL needs, if any.
    fn param(&self) -> Option<i64> {
        match self {
            View::Default(Some(me)) | View::Person(me) => Some(*me),
            _ => None,
        }
    }

    /// This person's own id when the view is about one person (for the `mine` mark).
    fn own(&self) -> Option<i64> {
        match self {
            View::Default(me) => *me,
            View::Person(p) => Some(*p),
            View::All => None,
        }
    }
}

// ---------------------------------------------------------------- the list

/// One page of the list.
pub struct ListPage {
    /// The items, as the ops answer them.
    pub items: Vec<Json>,
    /// Pass back as `cursor` for the next page; `None` when there is none.
    pub cursor: Option<String>,
}

/// What a `library_list` call asks for.
pub struct ListQuery<'a> {
    /// The album, by id or name.
    pub album: Option<&'a str>,
    /// A search over caption, file name and album name.
    pub query: Option<&'a str>,
    /// `image` or `file`.
    pub kind: Option<&'a str>,
    /// Where the items came from: `phone`, `pc` or `chat`.
    pub source: Option<&'a str>,
    /// Only items created after this time (an ISO 8601 time).
    pub since: Option<&'a str>,
    /// How many items the page holds (clamped to 1..=100).
    pub limit: i64,
    /// Where the page starts (a cursor from a previous page).
    pub offset: i64,
}

/// One page of items, newest first.
pub fn list(db: &Database, view: &View, q: &ListQuery) -> rusqlite::Result<ListPage> {
    db.snapshot(|tx| list_tx(tx, view, q))
}

fn list_tx(
    tx: &rusqlite::Transaction<'_>,
    view: &View,
    q: &ListQuery,
) -> rusqlite::Result<ListPage> {
    let limit = q.limit.clamp(1, 100);
    let offset = q.offset.max(0);

    let mut values: Vec<Value> = Vec::new();
    let mut conds: Vec<String> = Vec::new();
    let push = |list: &mut Vec<Value>, value: Value| -> String {
        list.push(value);
        format!("?{}", list.len())
    };

    let view_sql = view.sql(true);
    if let Some(p) = view.param() {
        let ph = push(&mut values, Value::Integer(p));
        conds.push(view_sql.replace("?1", &ph));
    } else {
        conds.push(view_sql.to_owned());
    }
    if let Some(album) = q.album.map(str::trim).filter(|s| !s.is_empty()) {
        let p = push(&mut values, Value::Text(album.to_owned()));
        conds.push(format!(
            "EXISTS (SELECT 1 FROM library_item_albums m \
             JOIN library_albums a ON a.id = m.album_id \
             WHERE m.item_id = i.id AND m.deleted = 0 AND a.deleted_at IS NULL \
               AND (a.id = {p} OR lower(a.name) = lower({p})))"
        ));
    }
    if let Some(query) = q.query.map(str::trim).filter(|s| !s.is_empty()) {
        let p = push(&mut values, Value::Text(like_pattern(query)));
        conds.push(format!(
            "(i.caption LIKE {p} ESCAPE '\\' OR i.name LIKE {p} ESCAPE '\\' \
             OR EXISTS (SELECT 1 FROM library_item_albums m \
             JOIN library_albums a ON a.id = m.album_id \
             WHERE m.item_id = i.id AND m.deleted = 0 AND a.name LIKE {p} ESCAPE '\\'))"
        ));
    }
    match q.kind.map(str::to_ascii_lowercase).as_deref() {
        Some("image") => conds.push("i.mime LIKE 'image/%'".to_owned()),
        Some("file") => conds.push("i.mime NOT LIKE 'image/%'".to_owned()),
        _ => {}
    }
    if let Some(source) = q.source.map(str::trim).filter(|s| !s.is_empty()) {
        let p = push(&mut values, Value::Text(source.to_owned()));
        conds.push(format!("i.source_kind = {p}"));
    }
    if let Some(since) = q.since.map(str::trim).filter(|s| !s.is_empty()) {
        let p = push(&mut values, Value::Text(since.to_owned()));
        conds.push(format!("created_at > {p}"));
    }

    let sql = format!(
        "SELECT {ITEM_COLS} FROM library_items i \
         WHERE i.deleted_at IS NULL AND {} \
         ORDER BY i.created_at DESC, i.id ASC LIMIT ?{} OFFSET ?{}",
        conds.join(" AND "),
        values.len() + 1,
        values.len() + 2,
    );
    // One row past the page tells whether another page follows.
    values.push(Value::Integer(limit + 1));
    values.push(Value::Integer(offset));

    let mut stmt = tx.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(values), |r| {
        Ok(ItemRow {
            id: r.get("id")?,
            owner: r.get("owner")?,
            scope: r.get("scope")?,
            caption: r.get("caption")?,
            name: r.get("name")?,
            mime: r.get("mime")?,
            size: r.get("size")?,
            width: r.get("width")?,
            height: r.get("height")?,
            created_at: r.get("created_at")?,
            source_kind: r.get("source_kind")?,
            source_label: r.get("source_label")?,
            source_chat: r.get("source_chat")?,
            preview_sha: r.get("preview_sha")?,
            readable_sha: r.get("readable_sha")?,
        })
    })?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row?);
    }
    let has_more = items.len() as i64 > limit;
    if has_more {
        items.truncate(limit as usize);
    }
    let me = view.own();
    let items = items
        .iter()
        .map(|r| item_json(tx, r, me))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ListPage {
        items,
        cursor: has_more.then(|| (offset + limit).to_string()),
    })
}

/// A LIKE pattern for a user's search text: `%` and `_` in it mean themselves, not wildcards.
fn like_pattern(query: &str) -> String {
    let mut out = String::with_capacity(query.len() + 2);
    out.push('%');
    for c in query.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// One item row as the mirror holds it.
struct ItemRow {
    id: String,
    owner: i64,
    scope: String,
    caption: String,
    name: String,
    mime: String,
    size: i64,
    width: Option<i64>,
    height: Option<i64>,
    created_at: String,
    source_kind: String,
    source_label: String,
    source_chat: Option<String>,
    preview_sha: Option<String>,
    readable_sha: Option<String>,
}

const ITEM_COLS: &str = "id, owner, scope, caption, name, mime, size, width, height, created_at, \
                         source_kind, source_label, source_chat, preview_sha, readable_sha";

fn item_row(r: &rusqlite::Row) -> rusqlite::Result<ItemRow> {
    Ok(ItemRow {
        id: r.get("id")?,
        owner: r.get("owner")?,
        scope: r.get("scope")?,
        caption: r.get("caption")?,
        name: r.get("name")?,
        mime: r.get("mime")?,
        size: r.get("size")?,
        width: r.get("width")?,
        height: r.get("height")?,
        created_at: r.get("created_at")?,
        source_kind: r.get("source_kind")?,
        source_label: r.get("source_label")?,
        source_chat: r.get("source_chat")?,
        preview_sha: r.get("preview_sha")?,
        readable_sha: r.get("readable_sha")?,
    })
}

/// One item as the ops answer it: the shape the window reads.
fn item_json(
    tx: &rusqlite::Transaction<'_>,
    r: &ItemRow,
    me: Option<i64>,
) -> rusqlite::Result<Json> {
    let owner_name = helm_profiles::store::profile_for_person(tx, &r.owner.to_string())
        .ok()
        .flatten()
        .map(|p| p.name)
        .unwrap_or_default();
    let albums: Vec<Json> = tx
        .prepare(
            "SELECT a.id, a.name, a.builtin FROM library_item_albums m \
             JOIN library_albums a ON a.id = m.album_id \
             WHERE m.item_id = ?1 AND m.deleted = 0 AND a.deleted_at IS NULL \
             ORDER BY a.name COLLATE NOCASE",
        )?
        .query_map([r.id.as_str()], |r| {
            Ok(json!({
                "id": r.get::<_, String>("id")?,
                "name": r.get::<_, String>("name")?,
                "builtin": r.get::<_, Option<String>>("builtin")?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let local: bool = tx
        .query_row(
            "SELECT 1 FROM library_files WHERE item_id = ?1 AND kind = 'original'",
            [r.id.as_str()],
            |_| Ok(true),
        )
        .unwrap_or(false);
    let readable_local: bool = tx
        .query_row(
            "SELECT 1 FROM library_files WHERE item_id = ?1 AND kind = 'readable'",
            [r.id.as_str()],
            |_| Ok(true),
        )
        .unwrap_or(false);
    // Readable means Read can show it: the original when no readable copy is needed, or the
    // readable copy once it has been fetched. Both light up when the fetch layer writes its
    // `library_files` rows; until then nothing of an item is on this PC.
    let readable = local && (r.readable_sha.is_none() || readable_local);
    // An item kept only in the inbox album expires with the hub's knob; any other album keeps it.
    let only_inbox = albums.len() == 1 && albums[0].get("id").and_then(Json::as_str) == Some(INBOX);
    let days = state_i(tx, K_INBOX_DAYS).unwrap_or(0);
    let expires = if only_inbox {
        expires_at(&r.created_at, days)
    } else {
        None
    };
    Ok(json!({
        "id": r.id,
        "name": r.name,
        "caption": r.caption,
        "albums": albums,
        "owner": {"personId": r.owner.to_string(), "name": owner_name},
        "mine": me == Some(r.owner),
        "scope": r.scope,
        "mime": r.mime,
        "size": r.size,
        "width": r.width,
        "height": r.height,
        "createdAt": r.created_at,
        "source": {"kind": r.source_kind, "label": r.source_label, "chatId": r.source_chat},
        "local": local,
        "readable": readable,
        // Without the hub's own preview, this PC makes one of the picture itself.
        "preview": r.preview_sha.is_some() || crate::fetch::drawable(&r.mime),
        "expiresAt": expires,
    }))
}

/// One item by id, as the ops answer it; `None` when the mirror has no live row for it.
pub fn one(db: &Database, id: &str, me: Option<i64>) -> rusqlite::Result<Option<Json>> {
    db.snapshot(|tx| {
        let sql =
            format!("SELECT {ITEM_COLS} FROM library_items WHERE id = ?1 AND deleted_at IS NULL");
        let row = tx.prepare(&sql)?.query_row([id], item_row).ok();
        match row {
            Some(r) => item_json(tx, &r, me).map(Some),
            None => Ok(None),
        }
    })
}

// ---------------------------------------------------------------- the albums

/// How many pictures a cover is made of.
const COVER_PICTURES: i64 = 3;

/// The newest pictures of an album, or of what came from one source, for its cover.
fn covers(
    tx: &rusqlite::Transaction<'_>,
    view: &View,
    album: Option<&str>,
    source: Option<&str>,
) -> rusqlite::Result<Vec<Json>> {
    let q = ListQuery {
        album,
        query: None,
        kind: Some("image"),
        source,
        since: None,
        limit: COVER_PICTURES,
        offset: 0,
    };
    let page = list_tx(tx, view, &q)?;
    Ok(page
        .items
        .iter()
        .map(|i| json!({"id": i["id"], "preview": i["preview"]}))
        .collect())
}

/// How many items a view shows, all of them or those from one source, with their cover.
pub fn summary(db: &Database, view: &View, source: Option<&str>) -> rusqlite::Result<Json> {
    db.snapshot(|tx| {
        // The view's own value, when it has one, is ?1; the source comes after it.
        let mut values: Vec<Value> = view.param().map(Value::Integer).into_iter().collect();
        let mut sql = format!(
            "SELECT COUNT(*) FROM library_items i WHERE i.deleted_at IS NULL AND {}",
            view.sql(true)
        );
        if let Some(source) = source {
            values.push(Value::Text(source.to_owned()));
            sql.push_str(&format!(" AND i.source_kind = ?{}", values.len()));
        }
        let count: i64 = tx.query_row(&sql, rusqlite::params_from_iter(values), |r| r.get(0))?;
        Ok(json!({"count": count, "covers": covers(tx, view, None, source)?}))
    })
}

/// The albums a view shows, each with its live item count and its cover, in name order.
pub fn albums(db: &Database, view: &View) -> rusqlite::Result<Vec<Json>> {
    db.snapshot(|tx| albums_tx(tx, view))
}

fn albums_tx(tx: &rusqlite::Transaction<'_>, view: &View) -> rusqlite::Result<Vec<Json>> {
    let sql = format!(
        "SELECT a.id, a.name, a.builtin, a.scope, a.owner, \
         (SELECT COUNT(*) FROM library_item_albums m \
          WHERE m.album_id = a.id AND m.deleted = 0 \
            AND EXISTS (SELECT 1 FROM library_items i WHERE i.id = m.item_id \
                        AND i.deleted_at IS NULL)) AS count \
         FROM library_albums a \
         WHERE a.deleted_at IS NULL AND {} \
         ORDER BY a.name COLLATE NOCASE",
        view.sql(false)
    );
    let mut stmt = tx.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(view.param()), |r| {
        Ok((
            r.get::<_, String>("id")?,
            r.get::<_, String>("name")?,
            r.get::<_, Option<String>>("builtin")?,
            r.get::<_, String>("scope")?,
            r.get::<_, Option<i64>>("owner")?,
            r.get::<_, i64>("count")?,
        ))
    })?;
    let me = view.own();
    let mut out = Vec::new();
    for row in rows {
        let (id, name, builtin, scope, owner, count) = row?;
        let owner_json = match owner {
            Some(o) => {
                let name = helm_profiles::store::profile_for_person(tx, &o.to_string())
                    .ok()
                    .flatten()
                    .map(|p| p.name)
                    .unwrap_or_default();
                json!({"personId": o.to_string(), "name": name})
            }
            None => json!({"personId": "", "name": ""}),
        };
        out.push(json!({
            "id": &id,
            "name": name,
            "builtin": builtin,
            "scope": scope,
            "owner": owner_json,
            "mine": owner.is_some_and(|o| me == Some(o)),
            "count": count,
            "covers": covers(tx, view, Some(&id), None)?,
        }));
    }
    Ok(out)
}

// ---------------------------------------------------------------- dates

/// An item's expiry: when it is kept only in the inbox album and the hub's knob says inbox items
/// go after `days`, that is `created_at + days`. `None` when it never expires.
fn expires_at(created_at: &str, days: i64) -> Option<String> {
    if days <= 0 {
        return None;
    }
    let (date, rest) = created_at.split_once('T')?;
    let mut parts = date.split('-');
    let (y, m, d) = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    let (ey, em, ed) = civil_from_days(days_from_civil(y, m, d) + days);
    Some(format!("{ey:04}-{em:02}-{ed:02}T{rest}"))
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, month: i64, day: i64) -> i64 {
    let y = y - i64::from(month <= 2);
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The civil date `days` days after 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_date_arithmetic_round_trips() {
        for (y, m, d) in [
            (1970, 1, 1),
            (2024, 2, 29),
            (2026, 12, 23),
            (2000, 1, 1),
            (1999, 12, 31),
        ] {
            let (ey, em, ed) = civil_from_days(days_from_civil(y, m, d));
            assert_eq!((y, m, d), (ey, em, ed), "{y}-{m}-{d}");
        }
        assert_eq!(days_from_civil(1970, 1, 2), 1);
        assert_eq!(
            days_from_civil(2026, 12, 23) + 30,
            days_from_civil(2027, 1, 22)
        );
    }

    #[test]
    fn an_expiry_is_the_creation_plus_the_knobs_days() {
        assert_eq!(
            expires_at("2026-12-23T10:20:30.123Z", 30).as_deref(),
            Some("2027-01-22T10:20:30.123Z")
        );
        assert_eq!(expires_at("2026-12-23T10:20:30.123Z", 0), None);
        assert_eq!(expires_at("not a date", 30), None);
    }

    #[test]
    fn a_search_texts_wildcards_mean_themselves() {
        assert_eq!(like_pattern("50%_off"), "%50\\%\\_off%");
        assert_eq!(like_pattern("café"), "%café%");
    }
}
