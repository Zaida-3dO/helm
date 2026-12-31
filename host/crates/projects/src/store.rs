//! Reads and writes behind the project and sidebar ops. Every function takes the caller's
//! transaction, so an op is one atomic
//! write or one consistent snapshot.

use crate::schema::{ARCHIVED_REFUSAL, CLOSED_REFUSAL};
use crate::types::*;
use helm_chats::types::ChatStatus;
use rusqlite::{named_params, params, OptionalExtension, Row, Transaction};
use std::collections::{HashMap, HashSet};

/// Rows per sidebar page.
pub const PAGE_ROWS: usize = 500;
/// Most chat ids one `sidebar_rows` call may name.
pub const MAX_ROW_IDS: usize = 200;
/// Deepest nesting index for projects (three levels).
pub const MAX_PROJECT_DEPTH: usize = 2;
/// Deepest nesting index for chats (five levels): the one limit a chat started by another chat
/// and a chat moved by hand share.
pub const MAX_CHAT_DEPTH: usize = helm_chats::tools::MAX_DEPTH;
/// Name limit in bytes.
pub const MAX_NAME_BYTES: usize = 120;

#[derive(Debug)]
pub enum Refusal {
    BadArgs(String),
    NotFound(String),
    Conflict(String),
    Refused(String),
    Sql(rusqlite::Error),
}

impl From<rusqlite::Error> for Refusal {
    fn from(e: rusqlite::Error) -> Self {
        // The archived-project triggers surface as a plain refusal, not an internal error.
        if let rusqlite::Error::SqliteFailure(_, Some(msg)) = &e {
            if msg.contains(ARCHIVED_REFUSAL) {
                return Refusal::Refused(ARCHIVED_REFUSAL.into());
            }
            if msg.contains(CLOSED_REFUSAL) {
                return Refusal::Refused(CLOSED_REFUSAL.into());
            }
        }
        Refusal::Sql(e)
    }
}

pub type Res<T> = Result<T, Refusal>;

fn bad(msg: &str) -> Refusal {
    Refusal::BadArgs(msg.into())
}

// ---- names ----------------------------------------------------------------------------------

/// The trimmed name, or why it is refused: 1–120 bytes, not `.`/`..`, no control, invisible or
/// direction-changing characters, and none of `/ \:`.
pub fn validate_name(raw: &str) -> Res<String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(bad("A project name cannot be blank."));
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(bad("A project name can be at most 120 bytes."));
    }
    if name == "." || name == ".." {
        return Err(bad("A project cannot be named . or .."));
    }
    if helm_core::hidden::has_hidden(name) || name.chars().any(|c| matches!(c, '/' | '\\' | ':')) {
        return Err(bad(
            "A project name cannot contain / \\ : or control, invisible or direction-changing characters.",
        ));
    }
    Ok(name.to_owned())
}

/// A colour is one of the eight named colours or `#rrggbb`, stored lowercase.
pub fn validate_colour(raw: &str) -> Res<String> {
    const NAMED: [&str; 8] = [
        "red", "orange", "yellow", "green", "teal", "blue", "purple", "pink",
    ];
    let c = raw.trim().to_ascii_lowercase();
    let hex = c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|ch| ch.is_ascii_hexdigit());
    if NAMED.contains(&c.as_str()) || hex {
        Ok(c)
    } else {
        Err(bad("A colour is a named colour or #rrggbb."))
    }
}

/// The library icons a project can use, as `lib:<name>`. The picture for each is drawn by the
/// renderer (`ui/src/projects/iconLibrary.tsx`), which lists exactly these names; a test keeps the
/// two lists the same.
pub const ICON_LIBRARY: [&str; 48] = [
    "anchor",
    "compass",
    "book",
    "briefcase",
    "code",
    "terminal",
    "bug",
    "flask",
    "leaf",
    "house",
    "car",
    "money",
    "chart",
    "camera",
    "music",
    "heart",
    "star",
    "globe",
    "map",
    "mail",
    "chat",
    "calendar",
    "clock",
    "gift",
    "cart",
    "tool",
    "gear",
    "shield",
    "key",
    "lock",
    "cloud",
    "server",
    "database",
    "phone",
    "laptop",
    "game",
    "paint",
    "pen",
    "puzzle",
    "rocket",
    "school",
    "baby",
    "dog",
    "plant",
    "sun",
    "moon",
    "flag",
    "sparkle",
];

/// The icon value that means "the picture the user chose" (kept as bytes beside the project).
pub const IMAGE_ICON: &str = "img";
/// The largest stored icon picture, in bytes once decoded.
pub const MAX_ICON_IMAGE_BYTES: usize = 64 * 1024;

/// An icon is one emoji grapheme (at most 128 bytes, no ASCII letters or digits), a library icon
/// `lib:<name>` that is in [`ICON_LIBRARY`], or `img`. `img` is only meaningful with a stored
/// picture: [`update_project`] refuses it when there is none, and chats may not ask for it.
pub fn validate_icon(raw: &str) -> Res<String> {
    let s = raw.trim();
    if s == IMAGE_ICON {
        return Ok(s.to_owned());
    }
    if let Some(name) = s.strip_prefix("lib:") {
        if ICON_LIBRARY.contains(&name) {
            return Ok(s.to_owned());
        }
        return Err(bad("Unknown library icon."));
    }
    if s.is_empty()
        || s.len() > 128
        || s.chars()
            .any(|c| c.is_ascii_alphanumeric() || c.is_control())
    {
        return Err(bad("An icon is a single emoji or a library icon."));
    }
    Ok(s.to_owned())
}

/// A description is one line of at most [`MAX_DESCRIPTION_CHARS`] characters; blank means none.
pub fn validate_description(raw: &str) -> Res<Option<String>> {
    let d = raw.trim();
    if d.is_empty() {
        return Ok(None);
    }
    if d.chars().count() > MAX_DESCRIPTION_CHARS || helm_core::hidden::has_hidden(d) {
        return Err(bad("A description is one line of at most 200 characters."));
    }
    Ok(Some(d.to_owned()))
}

/// Startup instructions are plain text over several lines, at most [`MAX_STARTUP_CHARS`]
/// characters, with no control or hidden characters besides line breaks and tabs; blank means none.
pub fn validate_startup(raw: &str) -> Res<Option<String>> {
    let t = raw.replace("\r\n", "\n");
    let t = t.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if t.chars().count() > MAX_STARTUP_CHARS
        || t.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
        || helm_core::hidden::hides(t)
    {
        return Err(bad(
            "Startup instructions are plain text of at most 4000 characters.",
        ));
    }
    Ok(Some(t.to_owned()))
}

/// The context files of a startup set: at most [`MAX_STARTUP_LIST`] absolute paths, each plain text.
pub fn validate_startup_files(list: &[String]) -> Res<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for raw in list {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        let absolute = std::path::Path::new(t).is_absolute()
            || t.starts_with('/')
            || t.get(1..3) == Some(":\\")
            || t.get(1..3) == Some(":/");
        if t.chars().count() > MAX_STARTUP_PATH_CHARS
            || t.chars().any(char::is_control)
            || helm_core::hidden::hides(t)
            || !absolute
        {
            return Err(bad(
                "A context file is an absolute path of at most 300 characters.",
            ));
        }
        if !out.iter().any(|p| p == t) {
            out.push(t.to_owned());
        }
    }
    if out.len() > MAX_STARTUP_LIST {
        return Err(bad("A project lists at most 20 context files."));
    }
    Ok(out)
}

/// The MCP servers of a startup set: at most [`MAX_STARTUP_LIST`] server ids, each plain text.
pub fn validate_startup_servers(list: &[String]) -> Res<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for raw in list {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if t.chars().count() > 128 || t.chars().any(char::is_control) || helm_core::hidden::hides(t)
        {
            return Err(bad(
                "An MCP server is named by its id, at most 128 characters.",
            ));
        }
        if !out.iter().any(|p| p == t) {
            out.push(t.to_owned());
        }
    }
    if out.len() > MAX_STARTUP_LIST {
        return Err(bad("A project names at most 20 MCP servers."));
    }
    Ok(out)
}

/// Check a picture for a project icon: base64 of a PNG, at most [`MAX_ICON_IMAGE_BYTES`] decoded.
pub fn validate_icon_image(png_base64: &str) -> Res<Vec<u8>> {
    use base64::Engine;
    if png_base64.len() > MAX_ICON_IMAGE_BYTES * 4 / 3 + 8 {
        return Err(bad("That picture is too large for an icon."));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(png_base64.trim())
        .map_err(|_| bad("The icon picture is not valid base64."))?;
    if bytes.is_empty() || bytes.len() > MAX_ICON_IMAGE_BYTES {
        return Err(bad("An icon picture is at most 64 KB."));
    }
    if !bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Err(bad("An icon picture must be a PNG."));
    }
    Ok(bytes)
}

// ---- projects -------------------------------------------------------------------------------

/// Whether a project reads as pinned (`l` is its `project_local` row): pinned by the profile the
/// sidebar shows, or by none recorded. With every profile shown (`:pin_profile` is empty, see
/// [`pin_scope`]) any pin counts. Each profile keeps its own pins (a row of `project_pins` each),
/// so a board one person pinned never sits empty in another's sidebar.
macro_rules! pinned_sql {
    () => {
        "EXISTS (SELECT 1 FROM project_pins pn WHERE pn.project_id = l.project_id
                   AND (:pin_profile = '' OR pn.profile_id IN ('', :pin_profile)))"
    };
}

/// Where a pinned project sits among the pins of the profile the sidebar shows (null: after those
/// with a place).
macro_rules! pin_sort_sql {
    () => {
        "(SELECT pn.sort FROM project_pins pn WHERE pn.project_id = l.project_id
            AND (:pin_profile = '' OR pn.profile_id IN ('', :pin_profile))
          ORDER BY pn.profile_id = :pin_profile DESC, pn.sort IS NULL, pn.sort LIMIT 1)"
    };
}

/// The place a project is ordered by within its pin group: the profile's own pin order for a pinned
/// project, the shared position for any other.
macro_rules! slot_sql {
    () => {
        concat!(
            "CASE WHEN ",
            pinned_sql!(),
            " THEN ",
            pin_sort_sql!(),
            " ELSE l.position END"
        )
    };
}

const PROJECT_SELECT: &str = concat!(
    "SELECT p.id, p.kind, p.name, p.path, p.color, p.created_at, ",
    pinned_sql!(),
    ", l.position, COALESCE(l.collapsed, 0), l.icon, COALESCE(l.archived, 0),
        l.title_override, l.primary_folder_project_id, COALESCE(l.revision, 0),
        pp.parent_id, pp.source,
        b.board_url, b.board_project_id, b.title, b.headline, b.area, b.repo, b.priority,
        b.last_activity, b.stale, b.completed, COALESCE(l.closed, 0),
        l.description, COALESCE(l.title_pending, 0), l.startup_instructions,
        l.startup_files, l.startup_servers, l.default_device
     FROM projects p
     LEFT JOIN project_local l ON l.project_id = p.id
     LEFT JOIN project_parents pp ON pp.project_id = p.id
     LEFT JOIN board_projects b ON b.project_id = p.id"
);

/// Sidebar order of projects: pinned first, then position (unset sorts after set), newest
/// creation first, then id.
const PROJECT_ORDER: &str = concat!(
    "ORDER BY ",
    pinned_sql!(),
    " DESC, ",
    slot_sql!(),
    " IS NULL, ",
    slot_sql!(),
    ", p.created_at DESC, p.id"
);

/// The profile whose pins the sidebar shows, as `:pin_profile`: the active one, or empty when it
/// shows every profile (or the store has no profiles yet).
fn pin_scope(tx: &Transaction<'_>) -> String {
    active_scope(tx).map(|(id, _)| id).unwrap_or_default()
}

/// The profile a new pin is recorded for: the active one, else the home profile (the one every
/// unowned thing belongs to), else none.
fn pin_owner(tx: &Transaction<'_>) -> String {
    match active_scope(tx) {
        Some((id, _)) => id,
        None => helm_profiles::store::home(tx)
            .ok()
            .flatten()
            .map(|p| p.id)
            .unwrap_or_default(),
    }
}

/// The profile a pin operation is for, as (the pins it reads, the owner a new pin gets): the
/// profile named, when another PC's person pins here, else the one the sidebar shows.
fn pin_target(tx: &Transaction<'_>, named: Option<&str>) -> Res<(String, String)> {
    match named.filter(|n| !n.is_empty()) {
        Some(id) => {
            if helm_profiles::store::get(tx, id)?.is_none() {
                return Err(bad("That profile does not exist."));
            }
            Ok((id.to_owned(), id.to_owned()))
        }
        None => Ok((pin_scope(tx), pin_owner(tx))),
    }
}

/// Whether `id` is pinned as `scope` sees it (see [`pinned_sql`]).
fn is_pinned(tx: &Transaction<'_>, id: &str, scope: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM project_pins
                        WHERE project_id = ?1 AND (?2 = '' OR profile_id IN ('', ?2)))",
        params![id, scope],
        |r| r.get(0),
    )
}

/// A list stored as JSON text; anything unreadable is an empty list.
pub(crate) fn json_list(raw: Option<String>) -> Vec<String> {
    raw.and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn project_from_row(r: &Row<'_>, counts: &HashMap<String, i64>) -> rusqlite::Result<ProjectNode> {
    let id: String = r.get(0)?;
    let kind = ProjectKind::parse(&r.get::<_, String>(1)?);
    let name: String = r.get(2)?;
    let icon: Option<String> = r.get(9)?;
    let title_override: Option<String> = r.get(11)?;
    let board = match r.get::<_, Option<String>>(16)? {
        Some(url) => Some(BoardInfo {
            board_project_id: r.get(17)?,
            url,
            title: r.get(18)?,
            headline: r.get(19)?,
            area: r.get(20)?,
            repo: r.get(21)?,
            priority: r.get(22)?,
            last_activity: r.get(23)?,
            stale: r.get::<_, i64>(24)? != 0,
            completed: r.get::<_, i64>(25)? != 0,
            edited_locally: title_override.is_some() || icon.is_some(),
            title_pending: r.get::<_, i64>(28)? != 0,
        }),
        None => None,
    };
    let shown = match (&board, &title_override) {
        (_, Some(t)) => t.clone(),
        (Some(b), None) => b.title.clone(),
        _ => name,
    };
    Ok(ProjectNode {
        chat_count: counts.get(&id).copied().unwrap_or(0),
        id,
        kind,
        name: shown,
        path: r.get(3)?,
        colour: r.get(4)?,
        created_at: r.get(5)?,
        pinned: r.get::<_, i64>(6)? != 0,
        position: r.get(7)?,
        collapsed: r.get::<_, i64>(8)? != 0,
        icon,
        description: r.get(27)?,
        startup_instructions: r.get(29)?,
        startup_files: json_list(r.get(30)?),
        startup_servers: json_list(r.get(31)?),
        default_device: r.get(32)?,
        archived: r.get::<_, i64>(10)? != 0,
        closed: r.get::<_, i64>(26)? != 0,
        primary_folder_project_id: r.get(12)?,
        revision: r.get(13)?,
        parent_id: r.get(14)?,
        parent_source: r.get::<_, Option<String>>(15)?.map(|s| {
            if s == "board" {
                ParentSource::Board
            } else {
                ParentSource::Local
            }
        }),
        board,
    })
}

/// The profile the counts follow: the one the sidebar shows, or `None` when it shows every
/// profile. An unset or vanished choice means the home profile; a database with no profiles
/// yet (a bare test store) counts everything.
fn active_scope(tx: &Transaction<'_>) -> Option<(String, bool)> {
    let id = helm_profiles::store::active_id(tx)?;
    let is_home = helm_profiles::store::get(tx, &id)
        .ok()?
        .is_some_and(|p| p.is_home);
    Some((id, is_home))
}

/// Non-archived, non-side chats the list may show, per shown group, that the profile on show can
/// see (its own, those shared with it, and for the home profile any without an owner), in one
/// grouped read. A board holding none of them reads 0 and the sidebar hides it.
fn chat_counts(tx: &Transaction<'_>) -> rusqlite::Result<HashMap<String, i64>> {
    let scope = active_scope(tx);
    let (profile, is_home): (Option<&str>, i64) = match &scope {
        Some((id, home)) => (Some(id.as_str()), *home as i64),
        None => (None, 0),
    };
    let mut st = tx.prepare(
        "SELECT COALESCE(g.project_id, c.project_id), count(*) FROM chats c
         LEFT JOIN chat_groups g ON g.chat_id = c.id
         WHERE c.archived = 0 AND c.side_source_id IS NULL AND c.list_hidden = 0
           AND (?1 IS NULL
                OR c.profile_id = ?1
                OR EXISTS (SELECT 1 FROM chat_shares s WHERE s.chat_id = c.id AND s.profile_id = ?1)
                OR (?2 = 1 AND c.profile_id = ''))
         GROUP BY 1",
    )?;
    let rows = st.query_map(rusqlite::params![profile, is_home], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?;
    rows.collect()
}

/// The projects in sidebar order. Archived ones come only with `include_archived`, closed ones
/// only with `include_closed`.
pub fn list_projects(
    tx: &Transaction<'_>,
    include_archived: bool,
    include_closed: bool,
) -> Res<Vec<ProjectNode>> {
    let counts = chat_counts(tx)?;
    let mut conds = Vec::new();
    if !include_archived {
        conds.push("COALESCE(l.archived, 0) = 0");
    }
    if !include_closed {
        conds.push("COALESCE(l.closed, 0) = 0");
    }
    let filter = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let mut st = tx.prepare(&format!("{PROJECT_SELECT} {filter} {PROJECT_ORDER}"))?;
    let rows = st.query_map(named_params! {":pin_profile": pin_scope(tx)}, |r| {
        project_from_row(r, &counts)
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn get_project(tx: &Transaction<'_>, id: &str) -> Res<ProjectNode> {
    let counts = chat_counts(tx)?;
    tx.query_row(
        &format!("{PROJECT_SELECT} WHERE p.id = :id"),
        named_params! {":id": id, ":pin_profile": pin_scope(tx)},
        |r| project_from_row(r, &counts),
    )
    .optional()?
    .ok_or_else(|| Refusal::NotFound("That project does not exist.".into()))
}

fn ensure_local(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO project_local(project_id) VALUES (?1)",
        [id],
    )?;
    Ok(())
}

fn is_archived(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<bool> {
    Ok(tx
        .query_row(
            "SELECT archived FROM project_local WHERE project_id = ?1",
            [id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0)
        != 0)
}

pub(crate) fn is_closed(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<bool> {
    Ok(tx
        .query_row(
            "SELECT closed FROM project_local WHERE project_id = ?1",
            [id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0)
        != 0)
}

/// Refuse a write that targets or places something in a closed project.
fn refuse_if_closed(tx: &Transaction<'_>, id: &str) -> Res<()> {
    if is_closed(tx, id)? {
        return Err(Refusal::Refused(CLOSED_REFUSAL.into()));
    }
    Ok(())
}

/// Close a project: hidden from listings and pickers, and nothing new goes into it until it is
/// reopened. Chats already in it are untouched. Closing twice is fine.
pub fn close_project(tx: &Transaction<'_>, id: &str) -> Res<()> {
    set_closed(tx, id, true)
}

/// Reopen a closed project. The one way out of closed.
pub fn reopen_project(tx: &Transaction<'_>, id: &str) -> Res<()> {
    set_closed(tx, id, false)
}

fn set_closed(tx: &Transaction<'_>, id: &str, closed: bool) -> Res<()> {
    if !exists(tx, id)? {
        return Err(Refusal::NotFound("That project does not exist.".into()));
    }
    ensure_local(tx, id)?;
    tx.execute(
        "UPDATE project_local SET closed = ?2, revision = revision + 1
         WHERE project_id = ?1 AND closed != ?2",
        params![id, closed],
    )?;
    Ok(())
}

fn exists(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<bool> {
    Ok(tx
        .query_row("SELECT 1 FROM projects WHERE id = ?1", [id], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Validate a folder path: absolute and an existing directory.
fn validate_path(raw: &str) -> Res<String> {
    let p = raw.trim();
    let path = std::path::Path::new(p);
    if p.is_empty() || !path.is_absolute() {
        return Err(bad("The folder must be an absolute path."));
    }
    if !path.is_dir() {
        return Err(bad("That folder does not exist."));
    }
    Ok(p.to_owned())
}

/// Create a folder project. With a path it points at that folder (several projects
/// may share one); without one it is a local group with no folder of its own.
/// A new project goes to the top of the unpinned group.
pub fn create_project(tx: &Transaction<'_>, a: &ProjectCreateArgs, now: i64) -> Res<String> {
    let name = validate_name(&a.name)?;
    let path = match a.path.as_deref() {
        Some(p) if !p.trim().is_empty() => Some(validate_path(p)?),
        _ => None,
    };
    let id = uuid::Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO projects(id, kind, name, path, created_at) VALUES (?1, 'folder', ?2, ?3, ?4)",
        params![id, name, path, now],
    )?;
    if let Some(parent) = a.parent_id.as_deref() {
        set_parent(tx, &id, Some(parent))?;
    }
    let parent = parent_of(tx, &id)?;
    let top: Option<i64> = tx.query_row(
        concat!(
            "SELECT min(l.position) FROM project_local l
             LEFT JOIN project_parents pp ON pp.project_id = l.project_id
             WHERE NOT ",
            pinned_sql!(),
            " AND l.project_id != :id AND pp.parent_id IS :parent"
        ),
        named_params! {":id": id, ":parent": parent, ":pin_profile": pin_scope(tx)},
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO project_local(project_id, position) VALUES (?1, ?2)",
        params![id, top.map(|t| t - 1).unwrap_or(0)],
    )?;
    Ok(id)
}

fn parent_of(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT parent_id FROM project_parents WHERE project_id = ?1",
        [id],
        |r| r.get(0),
    )
    .optional()
}

/// Ancestors of `id`, nearest first, stopping at a cycle (which nothing should ever write).
fn project_ancestors(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut out = Vec::new();
    let mut seen = HashSet::from([id.to_owned()]);
    let mut cur = id.to_owned();
    while let Some(p) = parent_of(tx, &cur)? {
        if !seen.insert(p.clone()) || out.len() > 16 {
            break;
        }
        out.push(p.clone());
        cur = p;
    }
    Ok(out)
}

/// How many levels sit below `id` (0 = no children).
fn project_height(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<usize> {
    let mut st =
        tx.prepare_cached("SELECT project_id FROM project_parents WHERE parent_id = ?1")?;
    let mut level = vec![id.to_owned()];
    let mut seen = HashSet::from([id.to_owned()]);
    let mut height = 0;
    loop {
        let mut next = Vec::new();
        for p in &level {
            for c in st.query_map([p], |r| r.get::<_, String>(0))? {
                let c = c?;
                if seen.insert(c.clone()) {
                    next.push(c);
                }
            }
        }
        if next.is_empty() || height > 16 {
            return Ok(height);
        }
        height += 1;
        level = next;
    }
}

/// Nest `id` under `parent` (or move it to the top level), as a local edit. Refuses
/// self-nesting, cycles and anything that would put the project or its subtree past depth index 2.
pub fn set_parent(tx: &Transaction<'_>, id: &str, parent: Option<&str>) -> Res<()> {
    let Some(parent) = parent else {
        // Moving to the top level is itself a local edit: it wins over any board parent later.
        tx.execute("DELETE FROM project_parents WHERE project_id = ?1", [id])?;
        tx.execute(
            "INSERT OR IGNORE INTO project_top_level(project_id) VALUES (?1)",
            [id],
        )?;
        return Ok(());
    };
    if parent == id {
        return Err(bad("A project cannot be nested under itself."));
    }
    if !exists(tx, parent)? {
        return Err(Refusal::NotFound(
            "That parent project does not exist.".into(),
        ));
    }
    refuse_if_closed(tx, parent)?;
    let ancestors = project_ancestors(tx, parent)?;
    if ancestors.iter().any(|a| a == id) {
        return Err(bad(
            "A project cannot be nested under one of its own subprojects.",
        ));
    }
    let depth = ancestors.len() + 1;
    if depth + project_height(tx, id)? > MAX_PROJECT_DEPTH {
        return Err(bad("Projects nest at most three levels deep."));
    }
    tx.execute("DELETE FROM project_top_level WHERE project_id = ?1", [id])?;
    tx.execute(
        "INSERT INTO project_parents(project_id, parent_id, source) VALUES (?1, ?2, 'local')
         ON CONFLICT(project_id) DO UPDATE SET parent_id = excluded.parent_id, source = 'local'",
        [id, parent],
    )?;
    Ok(())
}

/// The ids of `id`'s siblings in its pin group, in sidebar order (including `id`), and whether
/// that group is the pinned one, as the profile `scope` sees them.
pub(crate) fn project_siblings(
    tx: &Transaction<'_>,
    id: &str,
    scope: &str,
) -> rusqlite::Result<(Vec<String>, bool)> {
    let parent = parent_of(tx, id)?;
    let pinned = is_pinned(tx, id, scope)? as i64;
    let mut st = tx.prepare(&format!(
        "SELECT p.id FROM projects p
         LEFT JOIN project_local l ON l.project_id = p.id
         LEFT JOIN project_parents pp ON pp.project_id = p.id
         WHERE pp.parent_id IS :parent AND {} = :pinned AND COALESCE(l.archived, 0) = 0
         {PROJECT_ORDER}",
        pinned_sql!()
    ))?;
    let rows = st.query_map(
        named_params! {":parent": parent, ":pinned": pinned, ":pin_profile": scope},
        |r| r.get(0),
    )?;
    Ok((
        rows.collect::<rusqlite::Result<Vec<String>>>()?,
        pinned != 0,
    ))
}

/// Move `id` before `before` (or last) within its sibling pin group. A move that changes nothing
/// writes nothing; otherwise every place in the group is rewritten 0..n: the position of an
/// unpinned project, the order of the pins `scope` sees for a pinned one.
fn reorder_project(tx: &Transaction<'_>, id: &str, before: Option<&str>, scope: &str) -> Res<bool> {
    let (current, pinned) = project_siblings(tx, id, scope)?;
    let next = reorder(&current, id, before)
        .ok_or_else(|| bad("A project can only move within its own pin group."))?;
    if next == current {
        return Ok(false);
    }
    for (i, p) in next.iter().enumerate() {
        ensure_local(tx, p)?;
        if pinned {
            tx.execute(
                "UPDATE project_pins SET sort = ?2
                 WHERE project_id = ?1 AND (?3 = '' OR profile_id IN ('', ?3))",
                params![p, i as i64, scope],
            )?;
        } else {
            tx.execute(
                "UPDATE project_local SET position = ?2 WHERE project_id = ?1",
                params![p, i as i64],
            )?;
        }
    }
    Ok(true)
}

/// `items` with `id` moved before `before` (or to the end). `None` when `id` or `before` is not in
/// the list.
pub fn reorder(items: &[String], id: &str, before: Option<&str>) -> Option<Vec<String>> {
    if !items.iter().any(|x| x == id) {
        return None;
    }
    let mut out: Vec<String> = items.iter().filter(|x| *x != id).cloned().collect();
    match before {
        Some(b) if b == id => return Some(items.to_vec()),
        Some(b) => {
            let at = out.iter().position(|x| x == b)?;
            out.insert(at, id.to_owned());
        }
        None => out.push(id.to_owned()),
    }
    Some(out)
}

/// Whether a chat that runs in this project's folder is working.
fn any_busy_chat(tx: &Transaction<'_>, project_id: &str) -> rusqlite::Result<bool> {
    Ok(tx
        .query_row(
            "SELECT 1 FROM chats c WHERE c.project_id = ?1
               AND c.status IN ('starting', 'running', 'stopping') LIMIT 1",
            [project_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Apply a `project_update` (compare-and-set on the project's revision). Returns the new revision.
pub fn update_project(tx: &Transaction<'_>, a: &ProjectUpdateArgs) -> Res<i64> {
    let node = get_project(tx, &a.project_id)?;
    if node.revision != a.revision {
        return Err(Refusal::Conflict(
            "This project changed meanwhile; reload and try again.".into(),
        ));
    }
    let id = a.project_id.as_str();
    refuse_if_closed(tx, id)?;
    ensure_local(tx, id)?;
    if let Some(name) = &a.name {
        let name = validate_name(name)?;
        match node.kind {
            // Local edits to a board project stay local: the board title is untouched.
            ProjectKind::Board => {
                let title = node.board.as_ref().map(|b| b.title.as_str());
                let over = if title == Some(name.as_str()) {
                    None
                } else {
                    Some(name)
                };
                // A name that differs from the board's is also owed to the board: the op that
                // called this sends it, and the flag stays set until the board has it.
                tx.execute(
                    "UPDATE project_local SET title_override = ?2, title_pending = ?3
                     WHERE project_id = ?1",
                    params![id, over, over.is_some()],
                )?;
            }
            ProjectKind::Folder => {
                tx.execute(
                    "UPDATE projects SET name = ?2 WHERE id = ?1",
                    params![id, name],
                )?;
            }
        }
    }
    if let Some(icon) = &a.icon {
        let icon = icon.as_deref().map(validate_icon).transpose()?;
        if icon.as_deref() == Some(IMAGE_ICON) {
            let has_image: bool = tx.query_row(
                "SELECT icon_image IS NOT NULL FROM project_local WHERE project_id = ?1",
                [id],
                |r| r.get(0),
            )?;
            if !has_image {
                return Err(bad("Choose a picture for the icon first."));
            }
        }
        // Any other icon makes the stored picture dead weight.
        tx.execute(
            "UPDATE project_local SET icon = ?2,
                 icon_image = CASE WHEN ?2 = ?3 THEN icon_image ELSE NULL END
             WHERE project_id = ?1",
            params![id, icon, IMAGE_ICON],
        )?;
    }
    if let Some(description) = &a.description {
        let description = match description.as_deref() {
            Some(d) => validate_description(d)?,
            None => None,
        };
        tx.execute(
            "UPDATE project_local SET description = ?2 WHERE project_id = ?1",
            params![id, description],
        )?;
    }
    if let Some(startup) = &a.startup_instructions {
        let startup = match startup.as_deref() {
            Some(t) => validate_startup(t)?,
            None => None,
        };
        tx.execute(
            "UPDATE project_local SET startup_instructions = ?2 WHERE project_id = ?1",
            params![id, startup],
        )?;
    }
    if let Some(files) = &a.startup_files {
        let files = validate_startup_files(files)?;
        tx.execute(
            "UPDATE project_local SET startup_files = ?2 WHERE project_id = ?1",
            params![
                id,
                (!files.is_empty()).then(|| serde_json::json!(files).to_string())
            ],
        )?;
    }
    if let Some(servers) = &a.startup_servers {
        let servers = validate_startup_servers(servers)?;
        tx.execute(
            "UPDATE project_local SET startup_servers = ?2 WHERE project_id = ?1",
            params![
                id,
                (!servers.is_empty()).then(|| serde_json::json!(servers).to_string())
            ],
        )?;
    }
    if let Some(device) = &a.default_device {
        let device = device.as_deref().map(str::trim).filter(|d| !d.is_empty());
        if device.is_some_and(|d| d.len() > 128 || d.chars().any(char::is_control)) {
            return Err(bad("That is not a device's id."));
        }
        tx.execute(
            "UPDATE project_local SET default_device = ?2 WHERE project_id = ?1",
            params![id, device],
        )?;
    }
    if let Some(colour) = &a.colour {
        let colour = colour.as_deref().map(validate_colour).transpose()?;
        tx.execute(
            "UPDATE projects SET color = ?2 WHERE id = ?1",
            params![id, colour],
        )?;
    }
    if let Some(c) = a.collapsed {
        tx.execute(
            "UPDATE project_local SET collapsed = ?2 WHERE project_id = ?1",
            params![id, c as i64],
        )?;
    }
    if let Some(parent) = &a.parent_id {
        set_parent(tx, id, parent.as_deref())?;
    }
    let (scope, owner) = pin_target(tx, a.pin_profile_id.as_deref())?;
    if let Some(p) = a.pinned {
        if p != is_pinned(tx, id, &scope)? {
            // Pinning puts the project at the end of that profile's pins. A pin belongs to the
            // profile that made it, so unpinning takes away that profile's pin (and one made
            // before profiles) and leaves the others. With every profile shown, that is the
            // profile a pin made there goes to (the home profile), so another person's pin stays.
            if p {
                tx.execute(
                    "INSERT INTO project_pins(project_id, profile_id, sort, pinned_at)
                     VALUES (?1, ?2, NULL, ?3)
                     ON CONFLICT(project_id, profile_id) DO UPDATE SET sort = NULL",
                    params![id, owner, helm_core::now_ms()],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM project_pins
                     WHERE project_id = ?1 AND (?2 = '' OR profile_id IN ('', ?2))",
                    params![id, owner],
                )?;
                tx.execute(
                    "UPDATE project_local SET position = NULL WHERE project_id = ?1",
                    [id],
                )?;
            }
        }
    }
    if let Some(before) = &a.before_project_id {
        reorder_project(tx, id, before.as_deref(), &scope)?;
    }
    if let Some(path) = &a.path {
        if node.kind == ProjectKind::Board {
            return Err(bad(
                "A board project has no folder of its own; set its primary folder.",
            ));
        }
        let path = path.as_deref().map(validate_path).transpose()?;
        if path != node.path {
            // The run location changes, so every chat that runs here must be idle.
            if any_busy_chat(tx, id)? {
                return Err(Refusal::Refused(
                    "Stop all tasks in this project first.".into(),
                ));
            }
            if path.is_none() && has_chats_running_here(tx, id)? {
                return Err(bad("Chats run in this folder, so it cannot be cleared."));
            }
            tx.execute(
                "UPDATE projects SET path = ?2 WHERE id = ?1",
                params![id, path],
            )?;
        }
    }
    if let Some(pf) = &a.primary_folder_project_id {
        if let Some(pf) = pf.as_deref() {
            let k: Option<(String, Option<String>)> = tx
                .query_row("SELECT kind, path FROM projects WHERE id = ?1", [pf], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            match k {
                Some((kind, Some(_))) if kind == "folder" => {}
                _ => {
                    return Err(bad(
                        "The primary folder must be a folder project with a folder.",
                    ))
                }
            }
        }
        tx.execute(
            "UPDATE project_local SET primary_folder_project_id = ?2 WHERE project_id = ?1",
            params![id, pf],
        )?;
    }
    let rev: i64 = tx.query_row(
        "UPDATE project_local SET revision = revision + 1 WHERE project_id = ?1 RETURNING revision",
        [id],
        |r| r.get(0),
    )?;
    Ok(rev)
}

/// Keep the picture the user chose as the project's icon (`project_icon_image_set`): the icon
/// becomes `img` and the revision moves on. The bytes are checked by [`validate_icon_image`].
pub fn set_icon_image(tx: &Transaction<'_>, id: &str, png: &[u8]) -> Res<()> {
    if !exists(tx, id)? {
        return Err(Refusal::NotFound("That project does not exist.".into()));
    }
    refuse_if_closed(tx, id)?;
    ensure_local(tx, id)?;
    tx.execute(
        "UPDATE project_local SET icon = ?2, icon_image = ?3, revision = revision + 1
         WHERE project_id = ?1",
        params![id, IMAGE_ICON, png],
    )?;
    Ok(())
}

/// The stored icon picture (PNG bytes), if the project has one.
pub fn icon_image(tx: &Transaction<'_>, id: &str) -> Res<Option<Vec<u8>>> {
    if !exists(tx, id)? {
        return Err(Refusal::NotFound("That project does not exist.".into()));
    }
    Ok(tx
        .query_row(
            "SELECT icon_image FROM project_local WHERE project_id = ?1",
            [id],
            |r| r.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()?
        .flatten())
}

/// A rename of a board project that the board has not heard yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingTitle {
    pub project_id: String,
    pub board_url: String,
    pub board_project_id: String,
    pub title: String,
}

/// Board projects renamed in Helm whose new name is still owed to the board, oldest id first.
/// `only` limits the answer to one project.
pub fn pending_titles(
    tx: &Transaction<'_>,
    only: Option<&str>,
) -> rusqlite::Result<Vec<PendingTitle>> {
    let mut st = tx.prepare(
        "SELECT l.project_id, b.board_url, b.board_project_id, l.title_override
         FROM project_local l JOIN board_projects b ON b.project_id = l.project_id
         WHERE l.title_pending = 1 AND l.title_override IS NOT NULL AND b.stale = 0
           AND (?1 IS NULL OR l.project_id = ?1)
         ORDER BY l.project_id",
    )?;
    let rows = st.query_map([only], |r| {
        Ok(PendingTitle {
            project_id: r.get(0)?,
            board_url: r.get(1)?,
            board_project_id: r.get(2)?,
            title: r.get(3)?,
        })
    })?;
    rows.collect()
}

/// The board took the rename: its title is now the local name, so the local override is dropped
/// and the project reads as the board's again. Does nothing when the name was changed again
/// meanwhile (the newer one is still owed).
pub fn title_sent(tx: &Transaction<'_>, id: &str, title: &str) -> rusqlite::Result<()> {
    let done = tx.execute(
        "UPDATE project_local SET title_override = NULL, title_pending = 0, revision = revision + 1
         WHERE project_id = ?1 AND title_pending = 1 AND title_override = ?2",
        params![id, title],
    )?;
    if done > 0 {
        tx.execute(
            "UPDATE board_projects SET title = ?2 WHERE project_id = ?1",
            params![id, title],
        )?;
    }
    Ok(())
}

/// The board refused the title for good (it answered that the request itself is wrong): stop
/// owing it. The local name stays.
pub fn title_refused(tx: &Transaction<'_>, id: &str, title: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE project_local SET title_pending = 0, revision = revision + 1
         WHERE project_id = ?1 AND title_pending = 1 AND title_override = ?2",
        params![id, title],
    )?;
    Ok(())
}

fn has_chats_running_here(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<bool> {
    Ok(tx
        .query_row(
            "SELECT 1 FROM chats WHERE project_id = ?1 LIMIT 1",
            [id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Archive a project and every chat shown under it, recording exactly which chats this archived.
/// Running chats are archived too; the caller stops them in the background. Returns the chat ids
/// it archived.
pub fn archive_project(tx: &Transaction<'_>, id: &str) -> Res<Vec<String>> {
    if !exists(tx, id)? {
        return Err(Refusal::NotFound("That project does not exist.".into()));
    }
    refuse_if_closed(tx, id)?;
    if is_archived(tx, id)? {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = {
        let mut st = tx.prepare(
            "SELECT c.id FROM chats c LEFT JOIN chat_groups g ON g.chat_id = c.id
             WHERE COALESCE(g.project_id, c.project_id) = ?1 AND c.archived = 0",
        )?;
        let rows = st.query_map([id], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let now = helm_core::now_ms();
    for c in &ids {
        // The chats crate's own archive step.
        if let Err(r) = helm_chats::archive::archive_in_tx(tx, c, now)? {
            return Err(Refusal::Refused(r.message));
        }
        tx.execute(
            "INSERT OR IGNORE INTO project_archive_members(project_id, chat_id) VALUES (?1, ?2)",
            [id, c],
        )?;
    }
    ensure_local(tx, id)?;
    tx.execute(
        "UPDATE project_local SET archived = 1, revision = revision + 1 WHERE project_id = ?1",
        [id],
    )?;
    Ok(ids)
}

/// Restore a project and exactly the chats its archive archived; chats archived on their own
/// beforehand stay archived. A chat that also belongs to another archived project stays archived.
pub fn restore_project(tx: &Transaction<'_>, id: &str) -> Res<Vec<String>> {
    if !exists(tx, id)? {
        return Err(Refusal::NotFound("That project does not exist.".into()));
    }
    refuse_if_closed(tx, id)?;
    ensure_local(tx, id)?;
    tx.execute(
        "UPDATE project_local SET archived = 0, revision = revision + 1 WHERE project_id = ?1",
        [id],
    )?;
    let ids: Vec<String> = {
        let mut st = tx.prepare(
            "SELECT m.chat_id FROM project_archive_members m
             JOIN chats c ON c.id = m.chat_id
             LEFT JOIN chat_groups g ON g.chat_id = c.id
             WHERE m.project_id = ?1 AND c.archived = 1
               AND NOT EXISTS (SELECT 1 FROM project_local l WHERE l.archived = 1
                               AND l.project_id IN (c.project_id, g.project_id))",
        )?;
        let rows = st.query_map([id], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let now = helm_core::now_ms();
    for c in &ids {
        if let Err(r) = helm_chats::archive::restore_in_tx(tx, c, now)? {
            return Err(Refusal::Refused(r.message));
        }
    }
    tx.execute(
        "DELETE FROM project_archive_members WHERE project_id = ?1",
        [id],
    )?;
    Ok(ids)
}

// ---- sidebar rows ---------------------------------------------------------------------------

const ROW_SELECT: &str = concat!(
    "SELECT c.id, c.title, COALESCE(g.project_id, c.project_id), c.project_id,
        COALESCE(p.path, ''), ",
    helm_chats::parent_id_sql!(),
    ", c.status, c.pinned, c.archived, c.position,
        c.created_at, c.updated_at,
        EXISTS (SELECT 1 FROM chats k WHERE k.parent_chat_id = c.id AND k.archived = c.archived
                AND k.side_source_id IS NULL)
     FROM chats c
     JOIN projects p ON p.id = c.project_id
     LEFT JOIN chat_groups g ON g.chat_id = c.id"
);

/// Chat order inside a group: pinned, then position (unset after set, newest
/// first), then id.
const CHAT_ORDER: &str = "c.pinned DESC, c.position IS NULL, c.position, c.created_at DESC, c.id";

struct RawRow {
    row: SidebarRow,
}

fn row_from(r: &Row<'_>, revision: i64) -> rusqlite::Result<RawRow> {
    let status = ChatStatus::parse(&r.get::<_, String>(6)?);
    let pinned = r.get::<_, i64>(7)? != 0;
    Ok(RawRow {
        row: SidebarRow {
            chat_id: r.get(0)?,
            title: r.get(1)?,
            group_project_id: r.get(2)?,
            folder_project_id: r.get(3)?,
            folder_path: r.get(4)?,
            depth: 0,
            parent_chat_id: r.get(5)?,
            has_children: r.get::<_, i64>(12)? != 0,
            // The real value rides in from the chat record in `finish`; the page query has
            // no reason to parse JSON here.
            expanded: None,
            status,
            // Unread and lingering come from the attention summary and the live thread;
            // the host fills what the database knows.
            attention: row_attention(status, false, false, pinned),
            pinned,
            unread: false,
            muted: false,
            tags: Vec::new(),
            stalled: false,
            local: false,
            local_ahead: None,
            state: None,
            has_draft: false,
            profile_id: None,
            shared_with: None,
            last_activity_at: 0,
            archived: r.get::<_, i64>(8)? != 0,
            position: r.get(9)?,
            created_at: r.get(10)?,
            updated_at: r.get(11)?,
            revision,
            preview: None,
            summary: None,
            summary_at: None,
        },
    })
}

/// Characters of the last reply the hover preview shows.
pub const EXCERPT_CHARS: usize = 280;

/// The last reply's opening, whitespace folded, cut at [`EXCERPT_CHARS`] with an ellipsis.
pub fn excerpt_of(text: &str) -> String {
    let folded = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.chars().count() <= EXCERPT_CHARS {
        return folded;
    }
    let cut: String = folded.chars().take(EXCERPT_CHARS).collect();
    format!("{}…", cut.trim_end())
}

/// What a busy chat is doing, from its newest active message. A running tool is the host's
/// streaming `toolResult` row (it carries the tool name); a finished one means the model is
/// thinking about its output.
fn step_of(role: &str, status: &str, tool: Option<&str>, text: &str, thinking: &str) -> String {
    match (role, tool) {
        ("toolResult", Some(t)) if status == "streaming" && !t.is_empty() => format!("Running {t}"),
        ("toolResult", _) => "Thinking…".to_owned(),
        ("assistant", _) if text.is_empty() && !thinking.is_empty() => "Thinking…".to_owned(),
        ("assistant", _) if !text.is_empty() => "Writing a reply".to_owned(),
        _ => "Working".to_owned(),
    }
}

/// One chat's hover preview: the last reply and, while busy, the current step.
pub fn row_preview(
    tx: &Transaction<'_>,
    chat_id: &str,
    status: ChatStatus,
) -> rusqlite::Result<RowPreview> {
    let excerpt = tx
        .prepare_cached(
            "SELECT text FROM messages WHERE chat_id = ?1 AND role = 'assistant' AND active = 1
             AND text != '' ORDER BY timestamp DESC, id DESC LIMIT 1",
        )?
        .query_row([chat_id], |r| r.get::<_, String>(0))
        .optional()?
        .map(|t| excerpt_of(&t));
    let step = if status.is_busy() {
        let last = tx
            .prepare_cached(
                "SELECT role, status, tool_name, text, thinking FROM messages WHERE chat_id = ?1 AND active = 1
                 ORDER BY timestamp DESC, id DESC LIMIT 1",
            )?
            .query_row([chat_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .optional()?;
        Some(match last {
            Some((role, status, tool, text, thinking)) => {
                step_of(&role, &status, tool.as_deref(), &text, &thinking)
            }
            None => "Working".to_owned(),
        })
    } else {
        None
    };
    Ok(RowPreview { excerpt, step })
}

struct ChatLink {
    parent: Option<String>,
    group: String,
    archived: bool,
    /// Whether the chat runs on this PC.
    here: bool,
}

/// A chat's place in the tree, wherever it runs: from its own row, else from this PC's copy of
/// the other PCs' chats, with its project as this PC knows it.
fn chat_link(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<ChatLink>> {
    let own = tx
        .prepare_cached(concat!(
            "SELECT ",
            helm_chats::parent_id_sql!(),
            ", COALESCE(g.project_id, c.project_id), c.archived
             FROM chats c LEFT JOIN chat_groups g ON g.chat_id = c.id WHERE c.id = ?1"
        ))?
        .query_row([id], |r| {
            Ok(ChatLink {
                parent: r.get(0)?,
                group: r.get(1)?,
                archived: r.get::<_, i64>(2)? != 0,
                here: true,
            })
        })
        .optional()?;
    if own.is_some() {
        return Ok(own);
    }
    // The copy belongs to the devices crate; a database without it knows no other PC.
    let Ok(Some(mut chat)) = helm_devices::mirror::chat_value(tx, id) else {
        return Ok(None);
    };
    let joined = helm_devices::joined::JoinedProjects::load(tx)?;
    helm_devices::mirror::file_under_shown(&mut chat, &joined);
    let text = |k: &str| chat[k].as_str().map(str::to_owned);
    Ok(Some(ChatLink {
        parent: text("parentChatId"),
        group: text("boardId")
            .or_else(|| text("projectId"))
            .unwrap_or_default(),
        archived: chat["archived"].as_bool().unwrap_or(false),
        here: false,
    }))
}

/// A chat of another PC, for the chats crate; `None` for one that runs here or is not known.
pub fn chat_elsewhere(
    tx: &Transaction<'_>,
    id: &str,
) -> rusqlite::Result<Option<helm_chats::seams::ChatElsewhere>> {
    Ok(chat_link(tx, id)?
        .filter(|l| !l.here)
        .map(|l| helm_chats::seams::ChatElsewhere {
            parent: l.parent,
            project: l.group,
            archived: l.archived,
        }))
}

/// Ancestors of a chat that it is drawn under: same group and same archived state, nearest first,
/// cut at a cycle and at `limit`.
fn chat_ancestors(tx: &Transaction<'_>, id: &str, limit: usize) -> rusqlite::Result<Vec<String>> {
    let Some(me) = chat_link(tx, id)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut seen = HashSet::from([id.to_owned()]);
    let mut next = me.parent.clone();
    while let Some(p) = next {
        if out.len() >= limit || !seen.insert(p.clone()) {
            break;
        }
        match chat_link(tx, &p)? {
            Some(l) if l.group == me.group && l.archived == me.archived => {
                out.push(p);
                next = l.parent;
            }
            _ => break,
        }
    }
    Ok(out)
}

fn chat_height(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<usize> {
    let own = "SELECT id FROM chats WHERE parent_chat_id = ?1
         UNION SELECT chat_id FROM chat_parents_elsewhere WHERE parent_chat_id = ?1";
    // With the children other PCs run, when this database holds a copy of their chats.
    let mut st = tx
        .prepare_cached(&format!(
            "{own} UNION SELECT chat_id FROM mirror_chats
             WHERE json_extract(record, '$.parentChatId') = ?1"
        ))
        .or_else(|_| tx.prepare_cached(own))?;
    let mut level = vec![id.to_owned()];
    let mut seen = HashSet::from([id.to_owned()]);
    let mut height = 0;
    loop {
        let mut next = Vec::new();
        for p in &level {
            for c in st.query_map([p], |r| r.get::<_, String>(0))? {
                let c = c?;
                if seen.insert(c.clone()) {
                    next.push(c);
                }
            }
        }
        if next.is_empty() || height > 16 {
            return Ok(height);
        }
        height += 1;
        level = next;
    }
}

fn finish(
    tx: &Transaction<'_>,
    raw: Vec<RawRow>,
    with_preview: bool,
) -> rusqlite::Result<Vec<SidebarRow>> {
    raw.into_iter()
        .map(|mut r| {
            r.row.depth = chat_ancestors(tx, &r.row.chat_id, MAX_CHAT_DEPTH)?.len() as u8;
            // Unread, mute and stall come from the chats crate's own record (one source of truth).
            if let Some(c) = helm_chats::archive::chat_record(tx, &r.row.chat_id, r.row.revision)? {
                r.row.unread = c.unread.mark_token.is_some() || c.unread.completion_id.is_some();
                r.row.muted = c.muted;
                r.row.tags = c.tags;
                // The row's own open item: expanded for every PC that views the chat.
                // Folded stays left out rather than written as false.
                r.row.expanded = c
                    .sidebar_state
                    .as_ref()
                    .is_some_and(|s| s.expanded == Some(true))
                    .then_some(true);
                r.row.stalled = c.stalled;
                r.row.local = c.model.as_deref().is_some_and(|m| m.starts_with("local/"));
                r.row.local_ahead = c.local_ahead;
                r.row.state = c.state.as_deref().cloned();
                r.row.has_draft = !c.draft.trim().is_empty();
                if !c.profile_id.is_empty() {
                    r.row.profile_id = Some(c.profile_id.clone());
                    r.row.shared_with = Some(c.shared_with.clone());
                }
                r.row.last_activity_at = c.last_activity_at;
                r.row.attention = row_attention(r.row.status, r.row.unread, false, r.row.pinned);
                // The hover card's summary rides the chat record, pages included, so the copy of
                // a chat watched from another PC has it too.
                r.row.summary = c.summary;
                r.row.summary_at = c.summary_at;
            }
            if with_preview {
                r.row.preview = Some(row_preview(tx, &r.row.chat_id, r.row.status)?);
            }
            Ok(r.row)
        })
        .collect()
}

/// One page of a sidebar view: at most [`PAGE_ROWS`] rows and the cursor of the next page.
pub fn sidebar_page(tx: &Transaction<'_>, a: &SidebarPageArgs, revision: i64) -> Res<SidebarPage> {
    let offset: usize = match a.cursor.as_deref() {
        None => 0,
        Some(c) => c.parse().map_err(|_| bad("Unknown sidebar cursor."))?,
    };
    // A chat in a closed project is left out of every view, keyed on the project it is shown
    // under (its board when it has one, else its folder): a chat on an open board whose folder
    // project is closed still shows. The attention summary and inbox still list such chats.
    const SHOWN_OPEN: &str = "NOT EXISTS (SELECT 1 FROM project_local l WHERE l.closed = 1
                 AND l.project_id = COALESCE(g.project_id, c.project_id))";
    let (filter, order) = match a.view {
        SidebarView::Projects => (format!("c.archived = 0 AND {SHOWN_OPEN}"), CHAT_ORDER),
        // One entry per roll-over stack: an archived session that has a newer one is history the
        // successor's transcript already reads as one chat, so it never gets its own row (a chain
        // of automated chats must not clog the archive). When the newest session is still open,
        // the whole stack lives in the Projects view; when the person put that away too, this row
        // is its single entry. Deleting a session clears its predecessor's forward link with it
        // (see the chats delete), so after a deleted tail the previous session reads as the
        // newest again — every reader can trust "no successor" outright.
        SidebarView::Archived => (
            format!("c.archived = 1 AND c.next_session_id IS NULL AND {SHOWN_OPEN}"),
            CHAT_ORDER,
        ),
        // Activity: newest activity first, across every non-archived, open project.
        SidebarView::Activity => (
            format!(
                "c.archived = 0 AND {SHOWN_OPEN} AND NOT EXISTS (SELECT 1 FROM project_local l
                 WHERE l.archived = 1 AND l.project_id IN (c.project_id, g.project_id))"
            ),
            "c.updated_at DESC, c.id",
        ),
    };
    let group = if a.group_id.is_some() {
        "AND COALESCE(g.project_id, c.project_id) = ?3"
    } else {
        "AND ?3 IS NULL"
    };
    let mut st = tx.prepare(&format!(
        "{ROW_SELECT} WHERE c.side_source_id IS NULL AND c.list_hidden = 0 AND {filter} {group}
         ORDER BY {order} LIMIT ?1 OFFSET ?2"
    ))?;
    let raw: Vec<RawRow> = st
        .query_map(
            params![(PAGE_ROWS + 1) as i64, offset as i64, a.group_id],
            |r| row_from(r, revision),
        )?
        .collect::<rusqlite::Result<_>>()?;
    let more = raw.len() > PAGE_ROWS;
    let raw: Vec<RawRow> = raw.into_iter().take(PAGE_ROWS).collect();
    let next_cursor = more.then(|| (offset + PAGE_ROWS).to_string());
    Ok(SidebarPage {
        rows: finish(tx, raw, false)?,
        next_cursor,
    })
}

/// The rows for `ids`, in the order given; unknown ids and chats kept out of every list are
/// skipped.
pub fn sidebar_rows(tx: &Transaction<'_>, ids: &[String], revision: i64) -> Res<Vec<SidebarRow>> {
    if ids.len() > MAX_ROW_IDS {
        return Err(bad("At most 200 chat ids per call."));
    }
    let mut st = tx.prepare(&format!(
        "{ROW_SELECT} WHERE c.id = ?1 AND c.list_hidden = 0"
    ))?;
    let mut raw = Vec::new();
    for id in ids {
        if let Some(r) = st.query_row([id], |r| row_from(r, revision)).optional()? {
            raw.push(r);
        }
    }
    Ok(finish(tx, raw, true)?)
}

// ---- chat organisation ----------------------------------------------------------------------

struct ChatBasics {
    pinned: bool,
    side: bool,
}

fn chat_basics(tx: &Transaction<'_>, id: &str) -> Res<ChatBasics> {
    tx.query_row(
        "SELECT pinned, side_source_id IS NOT NULL FROM chats WHERE id = ?1",
        [id],
        |r| {
            Ok(ChatBasics {
                pinned: r.get::<_, i64>(0)? != 0,
                side: r.get(1)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| Refusal::NotFound("That chat does not exist.".into()))
}

/// Siblings of a chat for ordering: same group, same pin state, same parent, same archived state.
fn chat_siblings(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = tx.prepare(&format!(
        "SELECT c.id FROM chats c LEFT JOIN chat_groups g ON g.chat_id = c.id,
             (SELECT COALESCE(g2.project_id, c2.project_id) AS grp, c2.pinned AS pin,
                     COALESCE(c2.parent_chat_id, e2.parent_chat_id) AS par, c2.archived AS arc
              FROM chats c2 LEFT JOIN chat_groups g2 ON g2.chat_id = c2.id
              LEFT JOIN chat_parents_elsewhere e2 ON e2.chat_id = c2.id WHERE c2.id = ?1) me
         WHERE COALESCE(g.project_id, c.project_id) = me.grp AND c.pinned = me.pin
           AND {} IS me.par AND c.archived = me.arc AND c.side_source_id IS NULL
         ORDER BY {CHAT_ORDER}",
        helm_chats::parent_id_sql!()
    ))?;
    let rows = st.query_map([id], |r| r.get(0))?;
    rows.collect()
}

/// Apply `chat_organize`. Returns every chat id whose row
/// changed, the organised chat first.
pub fn organize(tx: &Transaction<'_>, a: &ChatOrganizeArgs) -> Res<Vec<String>> {
    let me = chat_basics(tx, &a.chat_id)?;
    if me.side {
        return Err(bad("A side chat is not shown in the sidebar."));
    }
    let id = a.chat_id.as_str();
    let mut changed = vec![id.to_owned()];
    if let Some(group) = a.group_project_id.as_deref() {
        if !exists(tx, group)? {
            return Err(Refusal::NotFound("That project does not exist.".into()));
        }
        if is_archived(tx, group)? {
            return Err(Refusal::Refused(ARCHIVED_REFUSAL.into()));
        }
        // Chats are shown on boards only. Naming the group a chat is already shown under (a
        // reorder does) changes nothing, so a chat not yet on a board can still be reordered.
        let shown: String = tx.query_row(
            "SELECT COALESCE(g.project_id, c.project_id) FROM chats c
             LEFT JOIN chat_groups g ON g.chat_id = c.id WHERE c.id = ?1",
            [id],
            |r| r.get(0),
        )?;
        if group != shown {
            refuse_if_closed(tx, group)?;
            let kind: String =
                tx.query_row("SELECT kind FROM projects WHERE id = ?1", [group], |r| {
                    r.get(0)
                })?;
            if kind != "board" {
                return Err(bad(
                    "Pick a board; folders are where chats run, not where they are shown.",
                ));
            }
            tx.execute(
                "INSERT INTO chat_groups(chat_id, project_id) VALUES (?1, ?2)
                 ON CONFLICT(chat_id) DO UPDATE SET project_id = excluded.project_id",
                [id, group],
            )?;
            // A move through here is the user's own (a chat's tool says so afterwards, if it
            // made the move), so a placement another chat made no longer holds. The table is
            // the gatekeeper's: absent when it is not installed.
            let _ = tx.execute("DELETE FROM chat_agent_moves WHERE chat_id = ?1", [id]);
        }
    }
    if let Some(parent) = &a.parent_chat_id {
        match parent.as_deref() {
            None => helm_chats::store::set_parent(tx, id, None, true)?,
            Some(p) => {
                if p == id {
                    return Err(bad("A chat cannot be nested under itself."));
                }
                let pl = chat_link(tx, p)?
                    .ok_or_else(|| Refusal::NotFound("That parent chat does not exist.".into()))?;
                let ml = chat_link(tx, id)?.expect("checked above");
                if pl.group != ml.group || pl.archived != ml.archived {
                    return Err(bad(
                        "A chat can only nest under a chat in the same project.",
                    ));
                }
                let ancestors = chat_ancestors(tx, p, 16)?;
                if ancestors.iter().any(|x| x == id) {
                    return Err(bad(
                        "A chat cannot be nested under one of its own started chats.",
                    ));
                }
                if ancestors.len() + 1 + chat_height(tx, id)? > MAX_CHAT_DEPTH {
                    return Err(bad("Chats nest at most five levels deep."));
                }
                helm_chats::store::set_parent(tx, id, Some(p), pl.here)?;
                changed.push(p.to_owned());
            }
        }
    }
    if let Some(p) = a.pinned {
        if p != me.pinned {
            tx.execute(
                "UPDATE chats SET pinned = ?2, position = NULL WHERE id = ?1",
                params![id, p as i64],
            )?;
        }
    }
    if a.before_chat_id.is_some() || a.to_end == Some(true) {
        let current = chat_siblings(tx, id)?;
        let next = reorder(&current, id, a.before_chat_id.as_deref()).ok_or_else(|| {
            bad("A chat can only be reordered among chats of its own project and pin state.")
        })?;
        if next != current {
            for (i, c) in next.iter().enumerate() {
                tx.execute(
                    "UPDATE chats SET position = ?2 WHERE id = ?1",
                    params![c, i as i64],
                )?;
                if c != id {
                    changed.push(c.clone());
                }
            }
        }
    }
    changed.dedup();
    Ok(changed)
}
