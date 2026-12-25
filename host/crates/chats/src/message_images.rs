//! Images in the user's own bubble.
//!
//! An image attached in the composer is stored by `attachment_put` and linked to the submission
//! that sent it ([`crate::attachments`]). This module lets the transcript show it afterwards:
//!
//! - [`for_submission`] lists a submission's images (id, name, mime, size) for the user row's
//!   `details.images`. The actor writes them when it writes the row, so they survive a restart.
//! - `attachment_get {chatId, attachmentId, thumb?}` answers `{mime, bytes}` (base64) for one
//!   image of that chat. With `thumb: true` the bytes are a small cached copy ([`crate::thumbs`])
//!   for the bubble; without it they are the stored file, for the full-size view. Every image
//!   belonging to the chat is served, sent or still staged in the composer (a reopened chat
//!   shows its staged pictures too); no other chat's image ever is. A chat that rolled over is
//!   one window over several sessions, and each picture stays with the session that sent it, so
//!   the transcript asks under the row's own session, not the window's.
//! - To let the user find a sent picture on disk, [`attachment_view_file`] copies it out, named like
//!   the original, to a folder of the computer's temporary files; [`sweep_view_copies`] removes those
//!   copies when the host starts once they are a day old or their picture is gone.
//! - A chat that carries a message over from another one (a fork copies the history, an edit sends
//!   the message again) gets its own copy of the message's images, made by [`copy_file`] and
//!   [`insert_copy`]: a new attachment row owned by the new chat, and a hard link to the stored file
//!   (a plain copy where links are not possible). So its thumbnails resolve on their own, and
//!   deleting either chat leaves the other's images.

use crate::ops::{not_found, sql};
use crate::types::MessageImage;
use base64::Engine as _;
use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::io::Read as _;
use std::path::Path;

pub fn register(reg: &mut OpRegistry) {
    reg.blocking("attachment_get", OpClass::Blocking, attachment_get)
        .blocking("local_image_get", OpClass::Blocking, local_image_get);
}

/// The largest picture a reply or a tool card will show from disk.
const LOCAL_IMAGE_MAX: u64 = 12 * 1024 * 1024;

/// The type of a picture from its first bytes; `None` for anything that is not PNG, JPEG, GIF or WebP.
pub(crate) fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("image/png")
    } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if b.len() > 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// `local_image_get {path}` answers `{mime, bytes}` (base64) for a picture on this computer that a
/// reply or a tool card points at. The path must be absolute and the file a regular one (a link
/// is not followed), at most 12 MiB, and its first bytes must be a PNG, JPEG, GIF or WebP: nothing
/// else is ever read back, whatever its name.
fn local_image_get(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_args("path is required."))?;
    let path = admit_path(ctx, path)?;
    let (mime, bytes) = read_local_image(&path)?;
    Ok(json!({
        "mime": mime,
        "bytes": base64::engine::general_purpose::STANDARD.encode(bytes),
    }))
}

/// The path a picture may be read from, or the refusal. Nothing is read here.
///
/// The side panel's checks come first, before the disk is touched: the lexical gate (no shares,
/// device paths, reserved names or alternate streams: opening a share would offer the user's
/// credentials to that server), then no links along the path, then the app's own folders.
pub(crate) fn admit_path(ctx: &OpCtx, raw: &str) -> Result<std::path::PathBuf, ApiError> {
    admit_path_kind(ctx, raw).map_err(|(e, _)| e)
}

/// [`admit_path`], also saying whether the refusal is only that the path is gone (the gate found
/// nothing there, and no link on the way), so a deleted picture can be told from a refused one.
fn admit_path_kind(ctx: &OpCtx, raw: &str) -> Result<std::path::PathBuf, (ApiError, bool)> {
    let mut private = Vec::new();
    if let Some(p) = ctx.services.get::<Profile>() {
        private.push(p.dir.clone());
    }
    if let Ok(d) = helm_core::profile::default_profile_dir() {
        private.push(d);
    }
    admit_local_path_kind(raw, &helm_platform::private::PrivateRoots::new(&private))
}

#[cfg(test)]
fn admit_local_path(
    raw: &str,
    roots: &helm_platform::private::PrivateRoots,
) -> Result<std::path::PathBuf, ApiError> {
    admit_local_path_kind(raw, roots).map_err(|(e, _)| e)
}

fn admit_local_path_kind(
    raw: &str,
    roots: &helm_platform::private::PrivateRoots,
) -> Result<std::path::PathBuf, (ApiError, bool)> {
    let path = helm_platform::pathgate::check(raw)
        .map_err(|r| (ApiError::new("refused", r.message()), false))?;
    helm_platform::fs::refuse_links_along(&path).map_err(|e| {
        (
            ApiError::new("refused", e.to_string()),
            e.kind() == std::io::ErrorKind::NotFound,
        )
    })?;
    if roots.contains(&path) {
        return Err((
            ApiError::new("refused", "Helm's own data is not shown."),
            false,
        ));
    }
    Ok(path)
}

/// The file name endings that name each picture type, the first being the one Helm writes.
const PICTURE_EXTENSIONS: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("jpe", "image/jpeg"),
    ("jfif", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
];

/// Whether the file's name ends the way a picture of type `mime` does (case does not matter), so
/// the PC's default app for that ending is a picture app.
pub fn has_picture_extension(path: &Path, mime: &str) -> bool {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    PICTURE_EXTENSIONS
        .iter()
        .any(|(e, m)| *e == ext && *m == mime)
}

/// A picture file on this computer that Helm itself knows about, checked afresh and with the same
/// gate as the other local-picture reads ([`admit_path`]): an absolute path, no shares, devices or
/// links, outside Helm's own folders, a regular file whose first bytes are a PNG, JPEG, GIF or
/// WebP. Answers the path and the type; nothing but the first bytes is read.
pub fn checked_picture_file(
    ctx: &OpCtx,
    raw: &str,
) -> Result<(std::path::PathBuf, &'static str), ApiError> {
    // The gate (lexical, then no links along the way, then Helm's own folders) runs before any
    // other look at the disk, so a link swapped in after the picture was shown can never make
    // this contact a share; a path the gate found nothing at is "not found", not a refusal.
    let path = admit_path_kind(ctx, raw.trim()).map_err(|(e, gone)| {
        if gone {
            ApiError::new(
                "not_found",
                "That picture is no longer at its place on disk.",
            )
        } else {
            e
        }
    })?;
    if !path.is_absolute() {
        return Err(ApiError::bad_args("The path must be absolute."));
    }
    let meta = std::fs::symlink_metadata(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ApiError::new(
                "not_found",
                "That picture is no longer at its place on disk.",
            )
        } else {
            ApiError::new("unavailable", "That picture could not be read.")
        }
    })?;
    if !meta.is_file() {
        return Err(ApiError::new("refused", "That is not a picture file."));
    }
    let mut head = Vec::with_capacity(16);
    helm_platform::fs::open_regular_no_follow(&path)
        .and_then(|f| f.take(16).read_to_end(&mut head))
        .map_err(|_| ApiError::new("unavailable", "That picture could not be read."))?;
    let mime =
        sniff(&head).ok_or_else(|| ApiError::new("refused", "That file is not a picture."))?;
    Ok((path, mime))
}

/// A readable copy of a picture the user sent, named like the original with the ending its type
/// needs, in a folder of the computer's temporary files (outside Helm's own data, which no other
/// app is shown). The stored file has only an id for a name, which neither Explorer nor a picture
/// app could do anything with. The attachment is found by chat and id, never by a path from the
/// caller; a copy made earlier is reused.
pub fn attachment_view_file(
    ctx: &OpCtx,
    chat_id: &str,
    attachment_id: &str,
) -> Result<(std::path::PathBuf, &'static str), ApiError> {
    let db = ctx.services.need::<Database>()?;
    let profile = ctx.services.need::<Profile>()?;
    let to = view_copy(&db, &profile.path("attachments"), chat_id, attachment_id)?;
    checked_picture_file(ctx, &to.to_string_lossy())
}

/// [`attachment_view_file`] without the final check of the copy: the path of the readable copy,
/// made when it is not there yet. `dir` is the folder the stored pictures are in. A message to a
/// model that cannot view pictures names this path ([`cannot_view_note`]).
pub fn view_copy(
    db: &Database,
    dir: &Path,
    chat_id: &str,
    attachment_id: &str,
) -> Result<std::path::PathBuf, ApiError> {
    let (id, mime) = db
        .snapshot(|t| sent_image(t, chat_id, attachment_id))
        .map_err(sql)?
        .ok_or_else(not_found)?;
    let name: String = db
        .snapshot(|t| {
            t.query_row(
                "SELECT name FROM chat_attachments WHERE id = ?1",
                [&id],
                |r| r.get(0),
            )
        })
        .map_err(sql)?;
    let from = dir.join(&id);
    let root = view_copies_dir();
    let dir = root.join(&id);
    let to = dir.join(view_name(&name, &mime));
    let taken = || {
        ApiError::new(
            "refused",
            "The place for that picture's copy is not usable.",
        )
    };
    // Nothing on the way to the copy may be a link, and the copy itself is only ever made as a new
    // file, so a folder or link put there by someone else is never written through.
    for p in [&root, &dir, &to] {
        match std::fs::symlink_metadata(p) {
            Ok(m) if helm_platform::fs::is_link_like(&m) => return Err(taken()),
            Ok(m) if p == &to && !m.is_file() => return Err(taken()),
            _ => {}
        }
    }
    // A copy made earlier is kept as it is (the user may have the file open or have edited it),
    // so only a missing one is made.
    if !to.exists() {
        helm_core::privfs::create_private_dir_all(&dir)
            .and_then(|()| {
                let mut src = std::fs::File::open(&from)?;
                let mut dst = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&to)?;
                std::io::copy(&mut src, &mut dst).map(|_| ())
            })
            .map_err(|_| ApiError::new("unavailable", "That picture could not be copied out."))?;
    }
    Ok(to)
}

/// The line a message carries in place of its pictures when the model it goes to cannot view
/// them: how many there were, where each was saved, and that the model cannot see them, so it
/// can carry on in text and reach for the files if a tool of its own can read them. `saved` holds
/// the path of every picture that could be written out, in order.
pub fn cannot_view_note(total: usize, saved: &[String]) -> String {
    let what = if total == 1 {
        "A picture was".to_owned()
    } else {
        format!("{total} pictures were")
    };
    let paths = saved.join(", ");
    if saved.is_empty() {
        format!(
            "{what} attached, but could not be saved as a file; this model cannot view pictures."
        )
    } else if saved.len() < total {
        format!("{what} attached at {paths} (the others could not be saved as files); this model cannot view pictures.")
    } else {
        format!("{what} attached at {paths}; this model cannot view pictures.")
    }
}

/// The folder in the computer's temporary files that holds the copies of sent pictures.
fn view_copies_dir() -> std::path::PathBuf {
    // A test run sweeps the folder it uses, so it never uses an installed Helm's or another run's.
    #[cfg(test)]
    return std::env::temp_dir().join(format!("Helm-images-test-{}", std::process::id()));
    #[cfg(not(test))]
    std::env::temp_dir().join("Helm-images")
}

/// A copy lives at most this long.
const VIEW_COPY_LIFE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Remove the copies of sent pictures that are no longer wanted: those older than a day, and those
/// whose picture is gone from the database (its chat was deleted), so deleting a chat leaves none
/// of its pictures behind. Run when the host starts; failures are skipped, never reported.
pub fn sweep_view_copies(db: &Database) {
    sweep_view_copies_in(db, &view_copies_dir(), VIEW_COPY_LIFE);
}

fn sweep_view_copies_in(db: &Database, root: &Path, life: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        // Only plain folders named by an attachment id are ours; a link is never followed.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || helm_platform::fs::is_link_like(&meta) {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        let known = db
            .snapshot(|t| {
                t.query_row(
                    "SELECT EXISTS(SELECT 1 FROM chat_attachments WHERE id = ?1)",
                    [&id],
                    |r| r.get::<_, bool>(0),
                )
            })
            .unwrap_or(true);
        let old = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age >= life);
        if old || !known {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// A file name for a sent picture: the original's name without folders or characters Windows
/// refuses or reserves, ending the way its type does.
fn view_name(name: &str, mime: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let clean: String = base
        .chars()
        .filter(|c| !c.is_control() && !"<>:\"|?*".contains(*c))
        .collect();
    let clean = clean.trim().trim_end_matches('.').trim().to_owned();
    let path = Path::new(&clean);
    let mut stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let upper = stem.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.ends_with(|c: char| c.is_ascii_digit()));
    if stem.is_empty() {
        stem = "image".to_owned();
    } else if reserved {
        stem = format!("image-{stem}");
    }
    let stem: String = stem.chars().take(80).collect();
    let ext = if has_picture_extension(path, mime) {
        path.extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        PICTURE_EXTENSIONS
            .iter()
            .find(|(_, m)| *m == mime)
            .map_or("png", |(e, _)| *e)
            .to_owned()
    };
    format!("{stem}.{ext}")
}

fn read_local_image(path: &Path) -> Result<(&'static str, Vec<u8>), ApiError> {
    if !path.is_absolute() {
        return Err(ApiError::bad_args("The path must be absolute."));
    }
    let bytes = helm_core::privfs::read_capped(path, LOCAL_IMAGE_MAX).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            not_found()
        } else {
            ApiError::new("unavailable", "That picture could not be read.")
        }
    })?;
    let mime = sniff(&bytes).ok_or_else(|| ApiError::bad_args("That file is not a picture."))?;
    Ok((mime, bytes))
}

/// The images sent with a submission, oldest first; empty when it had none.
pub fn refs_for(conn: &Connection, submission_id: &str) -> rusqlite::Result<Vec<MessageImage>> {
    let mut st = conn.prepare(
        "SELECT id, name, mime, width, height FROM chat_attachments
         WHERE submission_id = ?1 ORDER BY created_at, id",
    )?;
    let rows = st
        .query_map([submission_id], |r| {
            Ok(MessageImage {
                id: r.get(0)?,
                name: r.get(1)?,
                mime: r.get(2)?,
                width: r.get::<_, i64>(3)?.clamp(0, i64::from(u32::MAX)) as u32,
                height: r.get::<_, i64>(4)?.clamp(0, i64::from(u32::MAX)) as u32,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// [`refs_for`] for the actor, which has only the database: a read failure shows no thumbnails
/// rather than failing the row.
pub fn for_submission(db: &Database, submission_id: &str) -> Vec<MessageImage> {
    db.snapshot(|t| refs_for(t, submission_id))
        .unwrap_or_default()
}

/// The `(id, mime)` of an image of the chat, sent or still staged in the composer; `None` when
/// the chat has no such image. The id is the stored one (a UUID the attachments module
/// generated), never the request's text.
pub(crate) fn sent_image(
    conn: &Connection,
    chat_id: &str,
    attachment_id: &str,
) -> rusqlite::Result<Option<(String, String)>> {
    conn.query_row(
        "SELECT id, mime FROM chat_attachments WHERE id = ?1 AND chat_id = ?2",
        params![attachment_id, chat_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// One image's type and bytes, or `None` when the chat has no such image (sent or staged).
pub fn read(
    conn: &Connection,
    dir: &Path,
    chat_id: &str,
    attachment_id: &str,
) -> rusqlite::Result<Option<(String, Vec<u8>)>> {
    let Some((id, mime)) = sent_image(conn, chat_id, attachment_id)? else {
        return Ok(None);
    };
    match std::fs::read(dir.join(&id)) {
        Ok(bytes) => Ok(Some((mime, bytes))),
        Err(e) => {
            log::warn!("attachment {id} could not be read: {e}");
            Ok(None)
        }
    }
}

/// Give the new attachment `new_id` the bytes of the stored image `old_id`: a hard link, or a copy
/// where the file system cannot link. The ids are the host's own UUIDs, never request text.
pub fn copy_file(dir: &Path, old_id: &str, new_id: &str) -> std::io::Result<()> {
    helm_core::privfs::create_private_dir_all(dir)?;
    let (from, to) = (dir.join(old_id), dir.join(new_id));
    std::fs::hard_link(&from, &to).or_else(|_| std::fs::copy(&from, &to).map(|_| ()))?;
    // A link keeps the old file's time: mark it new, so the sweep of unclaimed files does not
    // take it for an old orphan before its row is written.
    std::fs::File::options()
        .write(true)
        .open(&to)?
        .set_modified(std::time::SystemTime::now())
}

/// Record `new_id` as `to_chat`'s own sent image, a copy of the row of `old_id` that is a sent image
/// of `from_chat`. `holder` fills the row's submission column: the submission the copy is sent with
/// (an edit), or a marker naming the chat it was carried into (a fork). Returns whether the source
/// image existed.
pub fn insert_copy(
    tx: &rusqlite::Transaction<'_>,
    old_id: &str,
    from_chat: &str,
    new_id: &str,
    to_chat: &str,
    holder: &str,
) -> rusqlite::Result<bool> {
    let n = tx.execute(
        "INSERT INTO chat_attachments(id, chat_id, name, mime, bytes, width, height, submission_id, created_at)
         SELECT ?1, ?2, name, mime, bytes, width, height, ?3, created_at FROM chat_attachments
         WHERE id = ?4 AND chat_id = ?5 AND submission_id IS NOT NULL",
        params![new_id, to_chat, holder, old_id, from_chat],
    )?;
    Ok(n > 0)
}

/// Record `new_id` as `to_chat`'s own unstaged image (composer-staged, not sent), a copy of the
/// sent image row of `old_id` owned by `from_chat`: what `attachment_recover` gives back to the
/// composer. Returns whether the source image existed.
pub fn insert_unsent_copy(
    tx: &rusqlite::Transaction<'_>,
    old_id: &str,
    from_chat: &str,
    new_id: &str,
    to_chat: &str,
) -> rusqlite::Result<bool> {
    let n = tx.execute(
        "INSERT INTO chat_attachments(id, chat_id, name, mime, bytes, width, height, created_at)
         SELECT ?1, ?2, name, mime, bytes, width, height, created_at FROM chat_attachments
         WHERE id = ?3 AND chat_id = ?4 AND submission_id IS NOT NULL",
        params![new_id, to_chat, old_id, from_chat],
    )?;
    Ok(n > 0)
}

/// The image ids a row's or entry's `details` lists.
pub fn ids_in(details: &Value) -> Vec<String> {
    details
        .get("images")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|i| i.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn field(args: &Value, k: &str) -> Result<String, ApiError> {
    args.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ApiError::bad_args(format!("{k} is required.")))
}

fn attachment_get(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    let chat_id = field(&args, "chatId")?;
    let attachment_id = field(&args, "attachmentId")?;
    let db = ctx.services.need::<Database>()?;
    let profile = ctx.services.need::<Profile>()?;
    let dir = profile.path("attachments");
    let (mime, bytes) = if args.get("thumb").and_then(Value::as_bool) == Some(true) {
        let (id, mime) = db
            .snapshot(|t| sent_image(t, &chat_id, &attachment_id))
            .map_err(sql)?
            .ok_or_else(not_found)?;
        crate::thumbs::get(&dir, &profile.path("thumbs"), &id, &mime).ok_or_else(not_found)?
    } else {
        db.snapshot(|t| read(t, &dir, &chat_id, &attachment_id))
            .map_err(sql)?
            .ok_or_else(not_found)?
    };
    Ok(json!({
        "mime": mime,
        "bytes": base64::engine::general_purpose::STANDARD.encode(bytes),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 6, 0, 0, 0]);
        b
    }

    /// The side panel's gate runs before anything is read: shares (which would make Windows offer
    /// credentials to the server), devices, alternate streams, links and the app's own folders.
    #[cfg(windows)]
    #[test]
    fn a_picture_path_passes_the_panel_gate_before_the_disk_is_touched() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("Helm");
        std::fs::create_dir_all(&profile).unwrap();
        let roots = helm_platform::private::PrivateRoots::new(std::slice::from_ref(&profile));
        let outside = dir.path().join("pic.png");
        std::fs::write(&outside, png(2, 2)).unwrap();
        let ok = outside.to_string_lossy().into_owned();
        assert!(admit_local_path(&ok, &roots).is_ok());
        let own = profile.join("attachments").join("x.png");
        let refused = [
            r"\host\share\a.png".to_owned(),
            "//host/share/a.png".to_owned(),
            r"\?\C:\a.png".to_owned(),
            r"\.\pipe\a.png".to_owned(),
            r"C:\x.txt:hidden.png".to_owned(),
            r"C:\x\nul.png".to_owned(),
            r"C:\a\..\b.png".to_owned(),
            own.to_string_lossy().into_owned(),
            "relative.png".to_owned(),
        ];
        for p in refused {
            assert_eq!(
                admit_local_path(&p, &roots).unwrap_err().code,
                "refused",
                "{p}"
            );
        }
    }

    #[test]
    fn a_local_picture_is_read_only_when_it_really_is_one() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, b: &[u8]| {
            let p = dir.path().join(name);
            std::fs::write(&p, b).unwrap();
            p
        };
        let ok = write("a.png", &png(4, 4));
        assert_eq!(read_local_image(&ok).unwrap().0, "image/png");
        // The name does not matter; the first bytes do.
        assert_eq!(
            read_local_image(&write("b.txt", &png(4, 4))).unwrap().0,
            "image/png"
        );
        assert_eq!(
            read_local_image(&write("c.jpg", &[0xff, 0xd8, 0xff, 0xe0, 0]))
                .unwrap()
                .0,
            "image/jpeg"
        );
        assert_eq!(
            read_local_image(&write("d.gif", b"GIF89a....")).unwrap().0,
            "image/gif"
        );
        assert_eq!(
            read_local_image(&write("e.webp", b"RIFF....WEBPVP8 "))
                .unwrap()
                .0,
            "image/webp"
        );
        let refused = [
            read_local_image(&write("notes.png", b"hello, not a picture")),
            read_local_image(&dir.path().join("missing.png")),
            read_local_image(dir.path()),
            read_local_image(Path::new("relative/a.png")),
        ];
        let codes: Vec<_> = refused.into_iter().map(|r| r.unwrap_err().code).collect();
        assert_eq!(codes[0], "bad_args");
        assert_eq!(codes[1], "not_found");
        assert_eq!(codes[3], "bad_args");
        assert!(codes[2] == "unavailable" || codes[2] == "bad_args");
    }

    /// A picture file is found for the user only when it is an absolute path to a real regular
    /// picture (by its first bytes, not its name), and a sent picture's copy gets a safe name that
    /// ends the way its type does.
    #[test]
    fn a_picture_file_is_checked_afresh_and_a_sent_name_is_made_safe() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = OpCtx {
            services: std::sync::Arc::new(helm_ipc::Services::new()),
            events: std::sync::Arc::new(helm_ipc::NullSink),
        };
        let write = |name: &str, b: &[u8]| {
            let p = dir.path().join(name);
            std::fs::write(&p, b).unwrap();
            p.to_string_lossy().into_owned()
        };
        let png_named_png = write("a.png", &png(4, 4));
        let png_named_dat = write("b.dat", &png(4, 4));
        let text_named_png = write("c.png", b"hello, not a picture at all");
        let missing = dir.path().join("none.png").to_string_lossy().into_owned();
        let folder = dir.path().to_string_lossy().into_owned();
        for (raw, want) in [
            (png_named_png.as_str(), Ok("image/png")),
            (png_named_dat.as_str(), Ok("image/png")),
            (text_named_png.as_str(), Err("refused")),
            (missing.as_str(), Err("not_found")),
            (folder.as_str(), Err("refused")),
            ("relative/a.png", Err("refused")),
            ("", Err("refused")),
        ] {
            let got = checked_picture_file(&ctx, raw)
                .map(|(_, mime)| mime)
                .map_err(|e| e.code);
            assert_eq!(got, want.map_err(str::to_owned), "{raw}");
        }
        // Only a name that ends like the picture's own type opens in a picture app.
        for (name, mime, opens) in [
            ("a.PNG", "image/png", true),
            ("a.jpeg", "image/jpeg", true),
            ("a.jfif", "image/jpeg", true),
            ("a.png", "image/jpeg", false),
            ("b.dat", "image/png", false),
            ("noext", "image/gif", false),
        ] {
            assert_eq!(
                has_picture_extension(Path::new(name), mime),
                opens,
                "{name}"
            );
        }
        for (name, mime, made) in [
            ("shot.png", "image/png", "shot.png"),
            ("My Photo.JPG", "image/jpeg", "My Photo.JPG"),
            ("image", "image/png", "image.png"),
            ("pasted.png", "image/webp", "pasted.webp"),
            ("..\\..\\evil/x:y?.png", "image/png", "xy.png"),
            ("nul.png", "image/png", "image-nul.png"),
            ("", "image/gif", "image.gif"),
            ("dots...", "image/png", "dots.png"),
        ] {
            assert_eq!(view_name(name, mime), made, "{name:?}");
        }
    }

    #[test]
    fn a_sent_image_is_listed_and_read_back_and_nothing_else_is() {
        let (dir, db) = crate::schema::tests::temp_db();
        let att = dir.path().join("attachments");
        let chat = db
            .write(|tx| crate::store::create_chat(tx, "C:/w", None, None, 1))
            .unwrap();
        let other = db
            .write(|tx| crate::store::create_chat(tx, "C:/w", None, None, 1))
            .unwrap();
        let bytes = png(64, 32);
        let id = db
            .write(|tx| {
                crate::attachments::put(tx, &att, &chat, "shot.png", "image/png", &bytes, 1)
            })
            .unwrap()
            .unwrap()
            .id;
        // Not sent yet: not listed under any submission, yet served to its own chat, which is
        // staging it; another chat cannot read it even then.
        let (mime0, got0) = db
            .snapshot(|t| read(t, &att, &chat, &id))
            .unwrap()
            .expect("a staged image is served to its own chat");
        assert_eq!(mime0, "image/png");
        assert_eq!(got0, bytes);
        assert!(
            db.snapshot(|t| read(t, &att, &other, &id))
                .unwrap()
                .is_none(),
            "another chat cannot read it, sent or not"
        );
        db.write(|tx| {
            tx.execute(
                "INSERT INTO submissions(id, chat_id, text, state, created_at) VALUES ('s1', ?1, 't', 'saved', 1)",
                [&chat],
            )
        })
        .unwrap();
        db.write(|tx| crate::attachments::link(tx, &chat, "s1", std::slice::from_ref(&id)))
            .unwrap()
            .unwrap();
        let refs = for_submission(&db, "s1");
        assert_eq!(
            refs,
            vec![MessageImage {
                id: id.clone(),
                name: "shot.png".into(),
                mime: "image/png".into(),
                width: 64,
                height: 32,
            }]
        );
        assert!(for_submission(&db, "nope").is_empty());
        let (mime, got) = db
            .snapshot(|t| read(t, &att, &chat, &id))
            .unwrap()
            .expect("a sent image is served to its own chat");
        assert_eq!(mime, "image/png");
        assert_eq!(got, bytes);
        assert!(
            db.snapshot(|t| read(t, &att, &other, &id))
                .unwrap()
                .is_none(),
            "another chat cannot read it"
        );
        // The user can find it on disk: a copy named like the original, outside the profile folder,
        // for the chat that sent it only.
        let mut services = helm_ipc::Services::new();
        services.insert(std::sync::Arc::new(db));
        services.insert(std::sync::Arc::new(Profile {
            dir: dir.path().to_path_buf(),
            hash: String::new(),
        }));
        let ctx = OpCtx {
            services: std::sync::Arc::new(services),
            events: std::sync::Arc::new(helm_ipc::NullSink),
        };
        let (copy, mime) = attachment_view_file(&ctx, &chat, &id).unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(copy.file_name().unwrap(), "shot.png");
        assert_eq!(std::fs::read(&copy).unwrap(), bytes);
        assert!(!copy.starts_with(dir.path()));
        assert_eq!(attachment_view_file(&ctx, &chat, &id).unwrap().0, copy);
        assert_eq!(
            attachment_view_file(&ctx, &other, &id).unwrap_err().code,
            "not_found"
        );
        // The sweep keeps a wanted copy, removes one whose picture is gone and anything past its
        // life, and leaves loose files alone.
        let root = copy.parent().unwrap().parent().unwrap().to_path_buf();
        let gone = root.join("not-an-attachment");
        std::fs::create_dir_all(&gone).unwrap();
        std::fs::write(gone.join("x.png"), png(1, 1)).unwrap();
        let db = ctx.services.need::<Database>().unwrap();
        sweep_view_copies_in(&db, &root, std::time::Duration::from_secs(3600));
        assert!(copy.exists() && !gone.exists());
        sweep_view_copies_in(&db, &root, std::time::Duration::ZERO);
        assert!(!copy.exists());
        // A swept copy is made again when it is asked for.
        let (again, _) = attachment_view_file(&ctx, &chat, &id).unwrap();
        assert_eq!(again, copy);
        std::fs::remove_dir_all(copy.parent().unwrap()).unwrap();
        let _ = std::fs::remove_dir(&root);
    }

    #[test]
    fn cannot_view_note_names_each_saved_file_and_says_the_model_cannot_see() {
        for (total, saved, want) in [
            (
                1,
                vec!["C:/temp/Helm-images/a/shot.png".to_string()],
                "A picture was attached at C:/temp/Helm-images/a/shot.png; this model cannot view pictures.",
            ),
            (
                2,
                vec![
                    "C:/temp/Helm-images/a/one.png".to_string(),
                    "C:/temp/Helm-images/b/two.png".to_string(),
                ],
                "2 pictures were attached at C:/temp/Helm-images/a/one.png, C:/temp/Helm-images/b/two.png; this model cannot view pictures.",
            ),
            (
                2,
                vec!["C:/temp/Helm-images/a/one.png".to_string()],
                "2 pictures were attached at C:/temp/Helm-images/a/one.png (the others could not be saved as files); this model cannot view pictures.",
            ),
            (
                1,
                Vec::new(),
                "A picture was attached, but could not be saved as a file; this model cannot view pictures.",
            ),
        ] {
            assert_eq!(cannot_view_note(total, &saved), want);
        }
    }
}
