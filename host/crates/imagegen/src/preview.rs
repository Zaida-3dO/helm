//! ComfyUI's live preview frames, while a round's pictures are made.
//!
//! ComfyUI tells the client that posted a job how it is going over a websocket
//! (`/ws?clientId=<id>`): text messages say which job runs, and, when its preview method is on
//! (for example started with `--preview-method auto`), binary messages carry a rough frame of the
//! picture at each sampling step. A round opens the socket under its own client id before its first
//! job goes in, and a thread beside the jobs passes each frame to the chat with the picture it
//! belongs to. The chat sends at most a couple a second to the window.
//!
//! Nothing here decides whether a picture is done: the job's history is still the one source of
//! truth. A ComfyUI that sends no frames (previews off) or refuses the socket costs nothing: the
//! card shows its waiting places until the pictures land.
//!
//! A binary message starts with its kind as a big-endian 32-bit number. Kind 1 is a frame: a
//! 32-bit image kind, then the picture's bytes, for the job that runs. Kind 4 is a frame with its
//! own metadata: a 32-bit length, that many bytes of JSON naming the job (`prompt_id`), then the
//! picture's bytes. Any other kind is ignored, and the picture's format is read from its first
//! bytes rather than trusted from the header.

use crate::picture::picture_kind;
use helm_chats::pictures::PictureEvents;
use serde_json::Value;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub(crate) type Socket = tungstenite::WebSocket<TcpStream>;

/// How long one read waits before the thread looks whether the round is over.
const READ_STEP: Duration = Duration::from_millis(200);
/// The largest frame passed on (ComfyUI's previews are small, at most a few hundred pixels).
const MAX_FRAME: usize = 2 * 1024 * 1024;

/// Open ComfyUI's websocket at `base` (`http://host:port`) for `client_id`, within `reach`.
/// `None` when it cannot be opened: the round goes on without previews.
pub(crate) fn connect(base: &str, client_id: &str, reach: Duration) -> Option<Socket> {
    let authority = base.strip_prefix("http://")?.split('/').next()?;
    if authority.is_empty() {
        return None;
    }
    let with_port = if authority
        .rsplit_once(':')
        .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
    {
        authority.to_owned()
    } else {
        format!("{authority}:80")
    };
    let addr = with_port.to_socket_addrs().ok()?.next()?;
    let stream = TcpStream::connect_timeout(&addr, reach).ok()?;
    stream.set_read_timeout(Some(reach)).ok()?;
    stream.set_write_timeout(Some(reach)).ok()?;
    let url = format!("ws://{authority}/ws?clientId={client_id}");
    let (socket, _) = tungstenite::client(url.as_str(), stream).ok()?;
    socket.get_ref().set_read_timeout(Some(READ_STEP)).ok()?;
    Some(socket)
}

/// Pass each frame to `events` as the preview of the picture whose job it is (`ids` lists the
/// round's jobs in order, as they are posted), until `done` is set or the socket closes.
pub(crate) fn read(
    mut socket: Socket,
    ids: &Mutex<Vec<String>>,
    done: &AtomicBool,
    events: &dyn PictureEvents,
) {
    let mut running: Option<String> = None;
    while !done.load(Ordering::SeqCst) {
        match socket.read() {
            Ok(tungstenite::Message::Text(t)) => {
                if let Some(now) = running_job(t.as_str()) {
                    running = now;
                }
            }
            Ok(tungstenite::Message::Binary(b)) => {
                let Some((job, bytes)) = frame(&b, running.as_deref()) else {
                    continue;
                };
                let index = ids
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .iter()
                    .position(|id| *id == job);
                if let (Some(i), Some(mime)) = (index, mime_of(bytes)) {
                    events.preview(i, mime, bytes);
                }
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return,
        }
    }
}

/// What a text message says about the job that runs: `Some(Some(id))` a job started or is
/// running, `Some(None)` the job finished, `None` nothing about it.
pub(crate) fn running_job(text: &str) -> Option<Option<String>> {
    let v: Value = serde_json::from_str(text).ok()?;
    let data = &v["data"];
    let id = data["prompt_id"].as_str().map(str::to_owned);
    match v["type"].as_str()? {
        // `executing` with no node is ComfyUI saying the job is done.
        "executing" if data["node"].is_null() => Some(None),
        "execution_start" | "executing" | "progress" => id.map(Some),
        _ => None,
    }
}

/// A binary message as `(job, picture bytes)`, or `None` when it is not a frame. A frame with no
/// job of its own belongs to `running`.
pub(crate) fn frame<'a>(b: &'a [u8], running: Option<&str>) -> Option<(String, &'a [u8])> {
    let word = |at: usize| -> Option<usize> {
        let w: [u8; 4] = b.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_be_bytes(w) as usize)
    };
    let (job, bytes) = match word(0)? {
        1 => (running?.to_owned(), b.get(8..)?),
        4 => {
            let len = word(4)?;
            let meta: Value = serde_json::from_slice(b.get(8..8usize.checked_add(len)?)?).ok()?;
            let job = meta["prompt_id"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| running.map(str::to_owned))?;
            (job, b.get(8 + len..)?)
        }
        _ => return None,
    };
    (!bytes.is_empty() && bytes.len() <= MAX_FRAME).then_some((job, bytes))
}

/// The picture's type by its first bytes, for the window.
pub(crate) fn mime_of(bytes: &[u8]) -> Option<&'static str> {
    Some(match picture_kind(bytes)? {
        "png" => "image/png",
        "jpg" => "image/jpeg",
        _ => "image/webp",
    })
}
