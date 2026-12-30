//! Moving a chat between two PCs of the household: who asks whom, and how far it has come.
//!
//! [`helm_chats::moving`] is what happens to the chat on each PC; this is the way between them. One
//! PC does the work, the one that takes the chat, whichever PC the person sits at:
//!
//! | step | asked of | what |
//! |---|---|---|
//! | `move_look`, `move_land` | the PC that has it, the one to take it | before anything happens: is it at rest, and where will it open |
//! | `move_take` | the PC to take it | sent when the person sits elsewhere; answers at once |
//! | `move_progress` | the PC taking it | how far it is, for the PC that asked |
//! | `move_pack`, `move_read` | the PC that has it | the parcel, then its files in chunks |
//! | `move_let_go` | the PC that has it | the last step there |
//!
//! The copy arrives in `moving-in/<move id>/` with a [`Record`] beside it. The record says `asked`
//! before `move_let_go` goes out, and that decides what a stop means ([`resume`]): without it the
//! other PC still has the chat, so the copy is dropped; with it the other PC may have let go, so
//! the question is asked again until it is answered, and only then does the copy open or go. For
//! the same reason a refusal of `move_let_go` comes back as an answer: a failed request says
//! nothing about the chat.

use crate::mirror::{self, Mirror, MirrorSlot};
use crate::wire::{
    code, DeviceInfo, MoveLandArgs, MoveLetGoArgs, MoveOp, MovePackArgs, MoveReadArgs,
    MoveTakeArgs, WireError, MAX_CHUNK_BYTES,
};
use base64::Engine as _;
use helm_chats::archive::Refusal;
use helm_chats::moving::{self, Landing, Look, Parcel};
use helm_chats::store::Boards;
use helm_core::db::Database;
use helm_core::privfs;
use helm_core::profile::Profile;
use helm_ipc::{ApiError, AppEvent, OpCtx};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;

/// Where copies wait on the PC that takes them, under the profile.
const ARRIVING: &str = "moving-in";
/// The most a parcel without its files may weigh.
const MAX_PARCEL_BYTES: u64 = 256 * 1024 * 1024;
/// How often a request the line lost is made again, and for how long while nothing is at stake.
const RETRY: Duration = Duration::from_secs(2);
const COPY_PATIENCE: Duration = Duration::from_secs(60);
/// How often a chat that went on while it was copied is copied again.
const COPIES: usize = 3;
/// How often the PC that asked reads how far the other one is.
const FOLLOW: Duration = Duration::from_millis(500);
/// How often the window hears of progress within one phase.
const NEWS: Duration = Duration::from_millis(250);
/// How long a parcel stays ready for a PC that has gone quiet.
const PACKED_TTL: Duration = Duration::from_secs(15 * 60);
/// How many moves are remembered for the window.
const KEPT: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    /// The files are on their way; the chat is still where it was.
    Copying,
    /// The copy is whole, and the PC that has the chat cannot be reached to let go of it.
    Waiting,
    /// The other PC has let go.
    Opening,
    Done,
    Failed,
}

/// One move, as the window sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveView {
    pub move_id: String,
    pub chat_id: String,
    pub title: String,
    pub from: String,
    pub from_name: String,
    pub to: String,
    pub to_name: String,
    /// Where it opens there.
    pub land: Land,
    pub phase: Phase,
    /// Bytes copied, of how many (0 until that is known).
    pub done: u64,
    pub total: u64,
    /// Why it failed, in words.
    pub problem: Option<String>,
    /// The chat whose agent asked for it.
    pub by_chat: Option<String>,
}

impl MoveView {
    fn over(&self) -> bool {
        matches!(self.phase, Phase::Done | Phase::Failed)
    }
}

/// Where a chat would open on the PC that takes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Land {
    pub folder: String,
    /// The folder's name there, and the name of the one the chat works in now.
    pub name: String,
    pub was: String,
    pub same: bool,
    pub board: Option<String>,
    /// What does not go along, a sentence each: schedules, and people without a profile there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_behind: Vec<String>,
}

/// Kept beside a copy that is on its way in.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    move_id: String,
    chat_id: String,
    title: String,
    from: String,
    from_name: String,
    /// The people the requests to the other PC act for; empty when that PC itself asked.
    act: Vec<String>,
    land: Land,
    /// What was typed here for these chats while they ran elsewhere: it never left this PC, and
    /// the copy that holds it goes as soon as the other PC says the chat is gone.
    drafts: Vec<(String, String)>,
    /// `move_let_go` may have gone out.
    asked: bool,
    /// The other PC said it has let go.
    gone: bool,
}

impl Record {
    fn new(view: &MoveView, act: Vec<String>) -> Record {
        Record {
            move_id: view.move_id.clone(),
            chat_id: view.chat_id.clone(),
            title: view.title.clone(),
            from: view.from.clone(),
            from_name: view.from_name.clone(),
            act,
            land: view.land.clone(),
            drafts: Vec::new(),
            asked: false,
            gone: false,
        }
    }
}

/// A parcel ready for the PC that asked for it.
struct Packed {
    to: String,
    parcel: Arc<Vec<u8>>,
    files: Arc<Vec<(PathBuf, u64)>>,
    touched: Instant,
}

#[derive(Default)]
struct State {
    /// Oldest first.
    moves: Vec<MoveView>,
    /// Chats this PC asked another one to take: chat → device.
    offers: HashMap<String, String>,
    packed: HashMap<String, Packed>,
}

/// The moves this PC has a part in.
pub struct Moves {
    /// Claude Code's `projects` folder.
    claude: Option<PathBuf>,
    st: Mutex<State>,
    /// Held while a chat leaves, so a question about that waits for the outcome.
    leaving: Mutex<()>,
}

impl Default for Moves {
    fn default() -> Self {
        Moves::new(moving::claude_projects())
    }
}

impl Moves {
    pub fn new(claude: Option<PathBuf>) -> Moves {
        Moves {
            claude,
            st: Mutex::new(State::default()),
            leaving: Mutex::new(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn list(&self) -> Vec<MoveView> {
        self.lock().moves.clone()
    }

    pub fn offered(&self, chat_id: &str, device: &str) -> bool {
        self.lock().offers.get(chat_id).is_some_and(|d| d == device)
    }

    fn get(&self, move_id: &str) -> Option<MoveView> {
        let st = self.lock();
        st.moves.iter().find(|m| m.move_id == move_id).cloned()
    }

    /// The move this chat is already on, if any.
    fn under_way(&self, chat_id: &str) -> Option<MoveView> {
        let st = self.lock();
        st.moves
            .iter()
            .find(|m| m.chat_id == chat_id && !m.over())
            .cloned()
    }

    /// Remember a new move, unless the chat is already on one: that one is the answer.
    fn add(&self, view: MoveView) -> Option<MoveView> {
        let mut st = self.lock();
        if let Some(m) = st
            .moves
            .iter()
            .find(|m| m.chat_id == view.chat_id && !m.over())
        {
            return Some(m.clone());
        }
        st.moves.push(view);
        while st.moves.len() > KEPT {
            let Some(old) = st.moves.iter().position(MoveView::over) else {
                break;
            };
            st.moves.remove(old);
        }
        None
    }

    fn update(&self, move_id: &str, change: impl FnOnce(&mut MoveView)) -> Option<MoveView> {
        let mut st = self.lock();
        let view = st.moves.iter_mut().find(|m| m.move_id == move_id)?;
        change(view);
        Some(view.clone())
    }
}

fn moves(ctx: &OpCtx) -> Result<Arc<Moves>, WireError> {
    ctx.services
        .get::<Moves>()
        .ok_or_else(|| WireError::internal("Chats cannot be moved here."))
}

fn mirror_of(ctx: &OpCtx) -> Result<Mirror, WireError> {
    ctx.services
        .get::<MirrorSlot>()
        .and_then(|s| s.get())
        .ok_or_else(|| {
            WireError::new(
                code::OFFLINE,
                "This PC is not connected to a household hub.",
            )
        })
}

fn db_of(ctx: &OpCtx) -> Result<Arc<Database>, WireError> {
    ctx.services
        .get::<Database>()
        .ok_or_else(|| WireError::internal("The database is not available."))
}

fn root_of(ctx: &OpCtx) -> Result<PathBuf, WireError> {
    ctx.services
        .get::<Profile>()
        .map(|p| p.path(""))
        .ok_or_else(|| WireError::internal("The profile is not available."))
}

fn sql(e: rusqlite::Error) -> WireError {
    WireError::internal(e.to_string())
}

fn refusal(r: Refusal) -> WireError {
    WireError::new(r.code, r.message)
}

fn not_copied(e: impl std::fmt::Display) -> WireError {
    WireError::internal(format!("The chat could not be copied: {e}"))
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, WireError> + Send + 'static,
) -> Result<T, WireError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| WireError::internal(e.to_string()))?
}

fn answer<T: Serialize>(v: &T) -> Result<Value, WireError> {
    serde_json::to_value(v).map_err(|e| WireError::internal(e.to_string()))
}

fn emit(ctx: &OpCtx, view: &MoveView) {
    ctx.events
        .emit(AppEvent::new("devices_moves_changed").with("move", json!(view)));
}

/// The request got no answer: it may or may not have arrived.
fn unanswered(e: &WireError) -> bool {
    matches!(
        e.code.as_str(),
        code::OFFLINE | code::TIMEOUT | mirror::UNCONFIRMED
    )
}

// ---------------------------------------------------------------------------------------------
// Asking for a move, on any PC
// ---------------------------------------------------------------------------------------------

/// A failed request to `device`, in words that say what to do. The chat is where it was.
fn words(mirror: &Mirror, device: &str, e: WireError) -> ApiError {
    let name = mirror.device_name(device);
    let text = match e.code.as_str() {
        code::OFFLINE | mirror::UNCONFIRMED if !mirror.line_is_up() => {
            "This PC is not connected to the hub. The chat has not moved; try again when it is connected.".to_owned()
        }
        code::OFFLINE | code::TIMEOUT | mirror::UNCONFIRMED => {
            format!("{name} is off. The chat has not moved; turn {name} on and try again.")
        }
        code::NOT_ALLOWED if e == WireError::not_allowed() => switch_off(&name),
        code::REFUSED if e == WireError::elsewhere() => {
            format!("Helm on {name} is too old to move chats. Update it there, then try again.")
        }
        _ => return ApiError::new(&e.code, e.message),
    };
    ApiError::new(&e.code, text)
}

fn switch_off(name: &str) -> String {
    format!("“Let other devices use chats on this PC” is off on {name}. Turn it on there, in Settings > Devices, then try again.")
}

/// `device` is up and lets others act on it, as far as the hub has said.
fn reachable(mirror: &Mirror, device: &str) -> Result<(), ApiError> {
    if !mirror.line_is_up() {
        return Err(words(mirror, device, WireError::offline()));
    }
    match mirror.device(device) {
        None => Err(ApiError::new(
            code::NOT_FOUND,
            "That PC is not paired with this one.",
        )),
        Some(d) if !d.online => Err(words(mirror, device, WireError::offline())),
        Some(d) if !d.run => Err(words(mirror, device, WireError::not_allowed())),
        Some(_) => Ok(()),
    }
}

/// What is known before a chat moves.
struct Plan {
    from: String,
    look: Look,
    land: Land,
}

async fn plan(ctx: &OpCtx, mirror: &Mirror, chat_id: &str, to: &str) -> Result<Plan, ApiError> {
    let me = mirror.inner.self_uid.as_str();
    let db = db_of(ctx).map_err(api)?;
    let here = db
        .snapshot(|tx| is_here(tx, chat_id))
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let from = if here {
        me.to_owned()
    } else {
        mirror
            .owner(chat_id)
            .ok_or_else(|| ApiError::new(code::NOT_FOUND, "That chat does not exist."))?
    };
    if from == to {
        return Err(ApiError::new(
            code::REFUSED,
            format!("This chat already runs on {}.", mirror.device_name(to)),
        ));
    }
    for device in [from.as_str(), to] {
        if device != me {
            reachable(mirror, device)?;
        }
    }
    // The PC that takes the chat asks this one for it, as for anything it does here.
    if from == me && !switched_on(&db) {
        return Err(ApiError::new(
            code::NOT_ALLOWED,
            switch_off(&mirror.device_name(me)),
        ));
    }
    let look: Look = if from == me {
        moving::look(ctx, &db, chat_id)?
    } else {
        ask_for(mirror, &from, "move_look", json!({ "chatId": chat_id })).await?
    };
    let args = land_args(&look);
    let land: Land = if to == me {
        landing(ctx, &db, &args).map_err(api)?
    } else {
        ask_for(mirror, to, "move_land", json!(args)).await?
    };
    let land = with_schedules(land, &look);
    Ok(Plan { from, look, land })
}

fn land_args(look: &Look) -> MoveLandArgs {
    MoveLandArgs {
        place: look.place.clone(),
        owners: look.owners.clone(),
        shared_with: look.shared_with.clone(),
    }
}

/// The schedules are counted on the PC that has the chat, where they stay.
fn with_schedules(mut land: Land, look: &Look) -> Land {
    match look.schedules {
        0 => {}
        1 => land
            .left_behind
            .push("1 schedule sends to this chat and stops when it moves.".to_owned()),
        n => land.left_behind.push(format!(
            "{n} schedules send to this chat and stop when it moves."
        )),
    }
    land
}

fn api(e: WireError) -> ApiError {
    ApiError::new(&e.code, e.message)
}

async fn ask_for<T: serde::de::DeserializeOwned>(
    mirror: &Mirror,
    device: &str,
    op: &str,
    args: Value,
) -> Result<T, ApiError> {
    let v = mirror
        .inner
        .rpc
        .call(device, op, args)
        .await
        .map_err(|e| words(mirror, device, e))?;
    serde_json::from_value(v).map_err(|e| ApiError::internal(e.to_string()))
}

fn switched_on(db: &Database) -> bool {
    db.snapshot(|tx| Ok::<_, rusqlite::Error>(helm_core::prefs::read(tx, "deviceRunFromOthers")))
        .ok()
        .flatten()
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

fn is_here(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM chats WHERE id = ?1)",
        [chat_id],
        |r| r.get(0),
    )
}

/// Whether the chat can move to `to` now, and where it would open there.
pub async fn check(ctx: &OpCtx, chat_id: &str, to: &str) -> Result<Land, ApiError> {
    let mirror = mirror_of(ctx).map_err(api)?;
    Ok(plan(ctx, &mirror, chat_id, to).await?.land)
}

/// Move the chat to `to`. Refused before anything happens when it cannot go; otherwise answers
/// at once, and the rest is news. Asked again while it is under way, answers with that move.
pub async fn start(
    ctx: &OpCtx,
    chat_id: &str,
    to: &str,
    person: Option<&str>,
    by_chat: Option<String>,
) -> Result<MoveView, ApiError> {
    let mirror = mirror_of(ctx).map_err(api)?;
    let moves = moves(ctx).map_err(api)?;
    if let Some(m) = moves.under_way(chat_id) {
        return already(m, to);
    }
    let me = mirror.inner.self_uid.clone();
    let Plan { from, look, land } = plan(ctx, &mirror, chat_id, to).await?;
    let act = if from == me {
        // This PC's own chat: the other one asks for it as itself, and this one knows it offered.
        Vec::new()
    } else {
        vec![mirror.acting_as(chat_id, person)?]
    };
    let view = MoveView {
        move_id: uuid::Uuid::new_v4().to_string(),
        chat_id: chat_id.to_owned(),
        title: look.title,
        from_name: mirror.device_name(&from),
        from,
        to: to.to_owned(),
        to_name: mirror.device_name(to),
        land,
        phase: Phase::Copying,
        done: 0,
        total: 0,
        problem: None,
        by_chat,
    };
    if let Some(m) = moves.add(view.clone()) {
        return already(m, to);
    }
    emit(ctx, &view);
    if to == me {
        let record = Record::new(&view, act);
        mirror
            .inner
            .handle
            .spawn(take(ctx.clone(), mirror.clone(), record));
        return Ok(view);
    }
    if view.from == me {
        moves
            .lock()
            .offers
            .insert(chat_id.to_owned(), to.to_owned());
    }
    let asked = mirror
        .inner
        .rpc
        .call_as(
            to,
            "move_take",
            json!(MoveTakeArgs {
                move_id: view.move_id.clone(),
                chat_id: chat_id.to_owned(),
                device: view.from.clone(),
            }),
            &act,
        )
        .await;
    let begun = match asked {
        Ok(_) => true,
        // Unanswered, it may have begun: how it goes says so.
        Err(e) if unanswered(&e) && e.code != code::OFFLINE => false,
        Err(e) => {
            let e = words(&mirror, to, e);
            finish(ctx, &moves, &view.move_id, Err(e.message.clone()));
            return Err(e);
        }
    };
    mirror
        .inner
        .handle
        .spawn(follow(ctx.clone(), mirror.clone(), view.clone(), begun));
    Ok(view)
}

fn already(m: MoveView, to: &str) -> Result<MoveView, ApiError> {
    if m.to == to {
        return Ok(m);
    }
    Err(ApiError::new(
        code::REFUSED,
        format!("This chat is on its way to {}.", m.to_name),
    ))
}

/// The move is over: say so, and forget what it needed.
fn finish(ctx: &OpCtx, moves: &Moves, move_id: &str, how: Result<(), String>) {
    let view = moves.update(move_id, |m| match how {
        Ok(()) => {
            m.phase = Phase::Done;
            m.done = m.total;
        }
        Err(problem) => {
            m.phase = Phase::Failed;
            m.problem = Some(problem);
        }
    });
    if let Some(v) = view {
        moves.lock().offers.remove(&v.chat_id);
        emit(ctx, &v);
    }
}

/// On the PC that asked: read how far the one taking the chat is, until it is over. `begun`: that
/// PC has said it began; otherwise it may still be on its way there.
async fn follow(ctx: OpCtx, mirror: Mirror, view: MoveView, mut begun: bool) {
    let Ok(moves) = moves(&ctx) else { return };
    let id = view.move_id;
    let went = || {
        view.from == mirror.inner.self_uid
            && db_of(&ctx).is_ok_and(|db| moving::went(&db, &id, &view.to).unwrap_or(false))
    };
    let mut heard = tokio::time::Instant::now();
    loop {
        tokio::time::sleep(FOLLOW).await;
        let got = mirror
            .inner
            .rpc
            .call(&view.to, "move_progress", json!({ "moveId": id }))
            .await
            .and_then(|v| {
                serde_json::from_value::<MoveView>(v)
                    .map_err(|e| WireError::internal(e.to_string()))
            });
        match got {
            Ok(there) if there.over() => {
                let how = match there.problem {
                    Some(p) => Err(p),
                    None => Ok(()),
                };
                return finish(&ctx, &moves, &id, how);
            }
            Ok(there) => {
                begun = true;
                heard = tokio::time::Instant::now();
                let mut changed = false;
                let now = moves.update(&id, |m| {
                    changed = (m.phase, m.done, m.total) != (there.phase, there.done, there.total);
                    (m.phase, m.done, m.total) = (there.phase, there.done, there.total);
                });
                if let Some(v) = now.filter(|_| changed) {
                    emit(&ctx, &v);
                }
            }
            // It has not begun yet: it may be asking the PC that has the chat.
            Err(e)
                if e.code == code::NOT_FOUND
                    && !begun
                    && heard.elapsed() < COPY_PATIENCE
                    && !went() => {}
            // That PC started again and knows nothing of it: finished and forgotten, or dropped.
            Err(e) if e.code == code::NOT_FOUND => {
                let how = if went() || mirror.owner(&view.chat_id).as_ref() == Some(&view.to) {
                    Ok(())
                } else {
                    Err(format!(
                        "Helm on {} closed before the chat was copied. The chat is still on {}; try again.",
                        view.to_name, view.from_name
                    ))
                };
                return finish(&ctx, &moves, &id, how);
            }
            // It has been off for a while and had not copied the chat: nothing is under way.
            Err(_)
                if heard.elapsed() > COPY_PATIENCE
                    && moves.get(&id).is_some_and(|m| m.phase == Phase::Copying)
                    && !went() =>
            {
                let problem = format!(
                    "{} went off before the chat was copied. The chat is still on {}; try again when {} is on.",
                    view.to_name, view.from_name, view.to_name
                );
                return finish(&ctx, &moves, &id, Err(problem));
            }
            Err(_) => tokio::time::sleep(RETRY).await,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Taking a chat
// ---------------------------------------------------------------------------------------------

/// The folder a chat from another PC opens in here: one of the same name, else its board's, else
/// the default board's. Refused when the chat's owner has no profile here.
fn landing(ctx: &OpCtx, db: &Database, a: &MoveLandArgs) -> Result<Land, WireError> {
    let place = &a.place;
    let me = db
        .snapshot(|tx| Ok::<_, rusqlite::Error>(crate::identity::self_name(tx)))
        .map_err(sql)?
        .unwrap_or_else(|| "that PC".to_owned());
    let left_behind = db
        .snapshot(|tx| {
            for owner in &a.owners {
                if let Err(r) = moving::owner_here(tx, owner, &me) {
                    return Ok(Err(refusal(r)));
                }
            }
            let unseen = a.shared_with.iter().filter(|p| !moving::is_here(tx, p));
            let lines = unseen.map(|p| {
                format!(
                    "{} has no profile on {me} and will not see this chat there.",
                    p.name
                )
            });
            Ok::<_, rusqlite::Error>(Ok(lines.collect::<Vec<_>>()))
        })
        .map_err(sql)??;
    let boards = Boards::of(&ctx.services);
    let gate = ctx.services.get::<helm_chats::seams::ProjectGates>();
    let usable = |path: &Option<String>| path.as_ref().is_some_and(|p| Path::new(p).is_dir());
    let found = db
        .snapshot(|tx| {
            let open = |id: Option<String>| -> rusqlite::Result<_> {
                let Some(id) = id else { return Ok(None) };
                Ok(boards
                    .board(tx, &id)?
                    .filter(|b| !b.archived && !b.closed && !b.stale))
            };
            // The table belongs to the projects crate; a database without it has no boards.
            let same: Option<String> = place.board.as_ref().and_then(|b| {
                tx.query_row(
                    "SELECT project_id FROM board_projects WHERE board_project_id = ?1
                     ORDER BY stale LIMIT 1",
                    [b],
                    |r| r.get(0),
                )
                .ok()
            });
            let own = open(same)?;
            let usual = open(boards.default_board(tx)?)?;
            let mut named: Vec<(String, Option<String>)> = Vec::new();
            {
                let mut q = tx.prepare(
                    "SELECT p.id, p.path FROM projects p
                     WHERE p.kind = 'folder' AND lower(p.name) = lower(?1)
                     ORDER BY (SELECT MAX(c.updated_at) FROM chats c WHERE c.project_id = p.id) DESC",
                )?;
                let rows = q.query_map([&place.folder_name], |r| Ok((r.get(0)?, r.get(1)?)))?;
                for row in rows {
                    let (id, path): (String, Option<String>) = row?;
                    let archived = match &gate {
                        Some(g) => g.0.project_archived(tx, &id)?,
                        None => false,
                    };
                    if !archived {
                        named.push((id, path));
                    }
                }
            }
            // The board's own folder first, when several here share the name.
            let first = own.as_ref().and_then(|b| b.folder_project_id.clone());
            named.sort_by_key(|(id, _)| Some(id) != first.as_ref());
            let folder = named
                .into_iter()
                .map(|(_, path)| path)
                .chain([&own, &usual].map(|b| b.as_ref().and_then(|b| b.folder_path.clone())))
                .find(usable)
                .flatten();
            let Some(folder) = folder else {
                return Ok(None);
            };
            let name = folder_name(tx, &folder)?;
            let same = name.eq_ignore_ascii_case(&place.folder_name);
            Ok::<_, rusqlite::Error>(Some(Land {
                folder,
                name,
                was: place.folder_name.clone(),
                same,
                board: own.or(usual).map(|b| b.id),
                left_behind,
            }))
        })
        .map_err(sql)?;
    found.ok_or_else(|| {
        WireError::new(
            code::REFUSED,
            format!(
                "{me} has no folder called “{}” and no other folder to open the chat in. Add one there as a project, then try again.",
                place.folder_name
            ),
        )
    })
}

fn folder_name(tx: &Transaction<'_>, path: &str) -> rusqlite::Result<String> {
    tx.query_row(
        "SELECT name FROM projects WHERE kind = 'folder' AND path = ?1 LIMIT 1",
        [path],
        |r| r.get(0),
    )
    .optional()
    .map(|n| n.unwrap_or_else(|| path.to_owned()))
}

fn dir_of(root: &Path, move_id: &str) -> PathBuf {
    root.join(ARRIVING).join(move_id)
}

fn save(dir: &Path, record: &Record) -> Result<(), WireError> {
    let bytes = serde_json::to_vec(record).map_err(not_copied)?;
    privfs::write_atomic(&dir.join("move.json"), &bytes).map_err(not_copied)
}

fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn drop_dir(dir: &Path) {
    if dir.exists() {
        if let Err(e) = std::fs::remove_dir_all(dir) {
            log::warn!("a moved chat's copy stays for now: {e}");
        }
    }
}

/// Fetch the chat and open it here.
async fn take(ctx: OpCtx, mirror: Mirror, mut record: Record) {
    let (Ok(moves), Ok(root)) = (moves(&ctx), root_of(&ctx)) else {
        return;
    };
    let dir = dir_of(&root, &record.move_id);
    let mut left = COPIES;
    let refused = loop {
        left -= 1;
        let parcel = match copy(&ctx, &mirror, &moves, &dir, &record).await {
            Ok(p) => p,
            Err(e) => break words(&mirror, &record.from, e).message,
        };
        match settle(&ctx, &mirror, &moves, &dir, &mut record, &parcel).await {
            Ok(None) => return open(ctx, mirror, record, parcel).await,
            Ok(Some(e)) if e.code == "changed" && left > 0 => give_up(&dir, &mut record),
            Ok(Some(e)) if e.code == "changed" => {
                break "The chat kept changing while it was copied. Move it when it is quiet."
                    .to_owned()
            }
            Ok(Some(e)) | Err(e) => break words(&mirror, &record.from, e).message,
        }
    };
    give_up(&dir, &mut record);
    finish(&ctx, &moves, &record.move_id, Err(refused));
}

/// The chat is still on the other PC, which has said so or was never asked: the copy goes. The
/// record says it first, so a copy that cannot be deleted now is not taken up at the next start.
fn give_up(dir: &Path, record: &mut Record) {
    record.asked = false;
    if dir.exists() {
        if let Err(e) = save(dir, record) {
            log::warn!("a moved chat's record was not updated: {}", e.message);
        }
    }
    drop_dir(dir);
}

/// A request while the chat is still on the other PC: made again for a while when the line drops.
async fn ask(mirror: &Mirror, record: &Record, op: &str, args: Value) -> Result<Value, WireError> {
    let since = tokio::time::Instant::now();
    loop {
        let got = mirror
            .inner
            .rpc
            .call_as(&record.from, op, args.clone(), &record.act)
            .await;
        match got {
            Err(e) if unanswered(&e) && since.elapsed() < COPY_PATIENCE => {
                tokio::time::sleep(RETRY).await;
            }
            other => return other,
        }
    }
}

/// `bytes` bytes of the parcel (`file` left out) or of one of its files, chunk by chunk.
async fn fetch(
    mirror: &Mirror,
    record: &Record,
    file: Option<usize>,
    bytes: u64,
    mut each: impl FnMut(&[u8]) -> std::io::Result<()>,
) -> Result<(), WireError> {
    let damaged = || not_copied("it arrived damaged");
    let mut offset = 0u64;
    while offset < bytes {
        let args = json!(MoveReadArgs {
            move_id: record.move_id.clone(),
            file,
            offset,
        });
        let got = ask(mirror, record, "move_read", args).await?;
        let chunk = base64::engine::general_purpose::STANDARD
            .decode(got["data"].as_str().unwrap_or_default())
            .map_err(|_| damaged())?;
        if chunk.is_empty() || offset + chunk.len() as u64 > bytes {
            return Err(damaged());
        }
        each(&chunk).map_err(not_copied)?;
        offset += chunk.len() as u64;
    }
    Ok(())
}

/// The whole parcel in `dir`, checked. The chat is still on the other PC.
async fn copy(
    ctx: &OpCtx,
    mirror: &Mirror,
    moves: &Moves,
    dir: &Path,
    record: &Record,
) -> Result<Parcel, WireError> {
    let args = json!(MovePackArgs {
        move_id: record.move_id.clone(),
        chat_id: record.chat_id.clone(),
    });
    let size = ask(mirror, record, "move_pack", args).await?["bytes"]
        .as_u64()
        .filter(|n| *n <= MAX_PARCEL_BYTES)
        .ok_or_else(|| not_copied("the other PC sent something unexpected"))?;
    let mut raw = Vec::new();
    fetch(mirror, record, None, size, |c| {
        raw.extend_from_slice(c);
        Ok(())
    })
    .await?;
    let whole: Value = serde_json::from_slice(&raw).map_err(not_copied)?;
    if whole["format"] != json!(moving::FORMAT) {
        return Err(WireError::new(
            code::REFUSED,
            "The two PCs run different versions of Helm. Update both, then try again.",
        ));
    }
    let parcel: Parcel = serde_json::from_value(whole).map_err(not_copied)?;
    moving::accept(&parcel).map_err(refusal)?;
    if parcel.chat_id != record.chat_id {
        return Err(not_copied("the other PC sent something unexpected"));
    }
    // Asked before, but the chat or the profiles here may have changed since: once more while
    // the other PC still has it.
    let me = mirror.device_name(&mirror.inner.self_uid);
    db_of(ctx)?
        .snapshot(|tx| {
            let mut owners = parcel.chats.iter().map(|c| &c.owner);
            Ok::<_, rusqlite::Error>(
                owners.try_for_each(|o| moving::owner_here(tx, o, &me).map(|_| ())),
            )
        })
        .map_err(sql)?
        .map_err(refusal)?;

    drop_dir(dir);
    privfs::create_private_dir_all(dir).map_err(not_copied)?;
    save(dir, record)?;
    privfs::write_atomic(&dir.join("parcel.json"), &raw).map_err(not_copied)?;
    let total: u64 = parcel.files.iter().map(|f| f.bytes).sum();
    let mut done = 0u64;
    let mut told: Option<Instant> = None;
    for (i, f) in parcel.files.iter().enumerate() {
        let path = dir.join(&f.rel);
        if let Some(folder) = path.parent() {
            privfs::create_private_dir_all(folder).map_err(not_copied)?;
        }
        let mut out = std::fs::File::create(&path).map_err(not_copied)?;
        fetch(mirror, record, Some(i), f.bytes, |c| {
            out.write_all(c)?;
            done += c.len() as u64;
            let view = moves.update(&record.move_id, |m| {
                (m.phase, m.done, m.total) = (Phase::Copying, done, total);
            });
            if told.is_none_or(|t| t.elapsed() >= NEWS) {
                told = Some(Instant::now());
                if let Some(v) = view {
                    emit(ctx, &v);
                }
            }
            Ok(())
        })
        .await?;
        // On the disk, not only on its way there: the other PC gives its own up next.
        out.sync_all().map_err(not_copied)?;
    }
    let (checked, at) = (parcel.clone(), dir.to_owned());
    blocking(move || moving::check(&checked, &at).map_err(refusal)).await?;
    Ok(parcel)
}

/// Have the other PC let go, asking until it answers: `None` once it has, or its refusal. An
/// error means it was never asked.
async fn settle(
    ctx: &OpCtx,
    mirror: &Mirror,
    moves: &Moves,
    dir: &Path,
    record: &mut Record,
    parcel: &Parcel,
) -> Result<Option<WireError>, WireError> {
    if record.gone {
        return Ok(None);
    }
    if !record.asked {
        record.drafts = drafts(&*db_of(ctx)?, parcel).map_err(sql)?;
    }
    record.asked = true;
    save(dir, record)?;
    let args = json!(MoveLetGoArgs {
        move_id: record.move_id.clone(),
        chat_id: record.chat_id.clone(),
        marks: parcel.marks(),
    });
    loop {
        let got = mirror
            .inner
            .rpc
            .call_as(&record.from, "move_let_go", args.clone(), &record.act)
            .await;
        match got {
            Ok(v) if v["gone"] == json!(true) => {
                record.gone = true;
                // Not written, the question is only asked once more.
                let _ = save(dir, record);
                return Ok(None);
            }
            Ok(v) if v["gone"] == json!(false) => {
                return Ok(Some(WireError::new(
                    v["code"].as_str().unwrap_or(code::REFUSED),
                    v["message"].as_str().unwrap_or_default(),
                )))
            }
            _ => {
                let mut changed = false;
                let view = moves.update(&record.move_id, |m| {
                    changed = m.phase != Phase::Waiting;
                    m.phase = Phase::Waiting;
                });
                if let Some(v) = view.filter(|_| changed) {
                    emit(ctx, &v);
                }
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

fn drafts(db: &Database, parcel: &Parcel) -> rusqlite::Result<Vec<(String, String)>> {
    db.snapshot(|tx| {
        let mut q =
            tx.prepare("SELECT draft FROM mirror_chats WHERE chat_id = ?1 AND draft <> ''")?;
        let mut out = Vec::new();
        for m in parcel.marks() {
            let draft = q.query_row([&m.chat_id], |r| r.get(0)).optional()?;
            out.extend(draft.map(|d| (m.chat_id, d)));
        }
        Ok(out)
    })
}

/// The other PC has let go: open the chat here.
async fn open(ctx: OpCtx, mirror: Mirror, record: Record, parcel: Parcel) {
    let Ok(moves) = moves(&ctx) else { return };
    if let Some(v) = moves.update(&record.move_id, |m| m.phase = Phase::Opening) {
        emit(&ctx, &v);
    }
    let (c, claude, title) = (ctx.clone(), moves.claude.clone(), record.title.clone());
    let (id, from) = (record.move_id.clone(), record.from_name.clone());
    let opened = blocking(move || {
        let (db, root) = (db_of(&c)?, root_of(&c)?);
        let dir = dir_of(&root, &record.move_id);
        let chats = unpack(&c, &db, &root, claude.as_deref(), &dir, &record, &parcel)?;
        mirror.landed(&chats);
        moving::landed(&c, &chats);
        drop_dir(&dir);
        Ok(())
    })
    .await;
    let how = opened.map_err(|e| {
        log::error!("a chat moved here but did not open: {e}");
        format!("“{title}” has left {from} but could not be opened here yet. Nothing is lost: restart Helm to try again.")
    });
    finish(&ctx, &moves, &id, how);
}

fn unpack(
    ctx: &OpCtx,
    db: &Database,
    root: &Path,
    claude: Option<&Path>,
    dir: &Path,
    record: &Record,
    parcel: &Parcel,
) -> Result<Vec<String>, WireError> {
    let (device, name) = db
        .snapshot(|tx| {
            Ok::<_, rusqlite::Error>((
                crate::identity::self_uid(tx).unwrap_or_default(),
                crate::identity::self_name(tx).unwrap_or_else(|| "this PC".to_owned()),
            ))
        })
        .map_err(sql)?;
    let to = Landing {
        cwd: record.land.folder.clone(),
        board: record.land.board.clone(),
        device,
        name,
        from_name: record.from_name.clone(),
    };
    let revision = ctx
        .services
        .get::<helm_chats::clock::Clock>()
        .map_or(0, |c| c.next());
    let boards = Boards::of(&ctx.services);
    let chats = moving::unpack(
        db,
        root,
        claude,
        parcel,
        dir,
        &to,
        &boards,
        revision,
        &mirror::forget_copy,
    )
    .map_err(refusal)?;
    db.write(|tx| {
        for (id, draft) in &record.drafts {
            tx.execute(
                "UPDATE chats SET draft = ?2, draft_revision = draft_revision + 1
                 WHERE id = ?1 AND draft = ''",
                params![id, draft],
            )?;
        }
        Ok(())
    })
    .map_err(sql)?;
    Ok(chats)
}

/// At start-up: finish the moves whose other PC may have let go, drop the copies of the rest, and
/// clear what this PC has kept long enough of chats that left it.
pub fn resume(ctx: &OpCtx, handle: &Handle) {
    let (Ok(moves), Ok(mirror), Ok(db), Ok(root)) =
        (moves(ctx), mirror_of(ctx), db_of(ctx), root_of(ctx))
    else {
        return;
    };
    let mut stale = Vec::new();
    // Listed before any new move can begin.
    for entry in std::fs::read_dir(root.join(ARRIVING))
        .into_iter()
        .flatten()
        .flatten()
    {
        let dir = entry.path();
        let record: Option<Record> = load(&dir.join("move.json"));
        if !dir.join("move.json").exists() || record.as_ref().is_some_and(|r| !r.asked) {
            stale.push(dir);
            continue;
        }
        let (Some(record), Some(parcel)) = (record, load::<Parcel>(&dir.join("parcel.json")))
        else {
            // It may be the only copy: never dropped unread.
            log::error!("a chat on its way here cannot be read: {}", dir.display());
            continue;
        };
        let to = mirror.inner.self_uid.clone();
        let _ = moves.add(MoveView {
            move_id: record.move_id.clone(),
            chat_id: record.chat_id.clone(),
            title: record.title.clone(),
            from: record.from.clone(),
            from_name: record.from_name.clone(),
            to_name: mirror.device_name(&to),
            to,
            land: record.land.clone(),
            phase: Phase::Waiting,
            done: 0,
            total: 0,
            problem: None,
            by_chat: None,
        });
        handle.spawn(carry_on(ctx.clone(), mirror.clone(), dir, record, parcel));
    }
    handle.spawn_blocking(move || {
        for dir in stale {
            drop_dir(&dir);
        }
        moving::drop_old(&db, &root);
    });
}

async fn carry_on(ctx: OpCtx, mirror: Mirror, dir: PathBuf, mut record: Record, parcel: Parcel) {
    let Ok(moves) = moves(&ctx) else { return };
    let e = match settle(&ctx, &mirror, &moves, &dir, &mut record, &parcel).await {
        Ok(None) => return open(ctx, mirror, record, parcel).await,
        Ok(Some(e)) => {
            // It still has the chat.
            give_up(&dir, &mut record);
            e
        }
        Err(e) => e,
    };
    let problem = words(&mirror, &record.from, e).message;
    finish(&ctx, &moves, &record.move_id, Err(problem));
}

// ---------------------------------------------------------------------------------------------
// Answering the other PC
// ---------------------------------------------------------------------------------------------

/// One step asked by device `from`, acting as hub person `person`.
pub async fn step(
    ctx: OpCtx,
    from: DeviceInfo,
    person: String,
    op: MoveOp,
) -> Result<Value, WireError> {
    let moves = moves(&ctx)?;
    match op {
        MoveOp::Look(a) => {
            answer(&moving::look(&ctx, &*db_of(&ctx)?, &a.chat_id).map_err(refusal)?)
        }
        MoveOp::Land(a) => answer(&landing(&ctx, &*db_of(&ctx)?, &a)?),
        MoveOp::Progress(a) => answer(
            &moves
                .get(&a.move_id)
                .ok_or_else(|| WireError::new(code::NOT_FOUND, "That move is not known here."))?,
        ),
        MoveOp::Take(a) => taken(&ctx, &moves, from, person, a).await,
        MoveOp::Pack(a) => pack(&ctx, moves, from, a).await,
        MoveOp::Read(a) => read(&moves, &from, a).await,
        MoveOp::LetGo(a) => let_go(&ctx, moves, from, a).await,
    }
}

/// Another PC asks this one to fetch a chat, its own or a third one's.
async fn taken(
    ctx: &OpCtx,
    moves: &Moves,
    from: DeviceInfo,
    person: String,
    a: MoveTakeArgs,
) -> Result<Value, WireError> {
    let mirror = mirror_of(ctx)?;
    // It names a folder here.
    if !uuid::Uuid::parse_str(&a.move_id).is_ok_and(|u| u.to_string() == a.move_id) {
        return Err(WireError::bad_args("moveId must be a UUID."));
    }
    if moves.get(&a.move_id).is_some() {
        return Ok(json!({}));
    }
    let me = mirror.inner.self_uid.clone();
    if a.device == me {
        return Err(WireError::new(
            code::REFUSED,
            format!("This chat already runs on {}.", mirror.device_name(&me)),
        ));
    }
    // The PC that has the chat asked for this itself and knows it; for anyone else's asking, the
    // person who asked must be one it lets take the chat.
    let (from_name, act) = if a.device == from.uid {
        (from.name, Vec::new())
    } else {
        (mirror.device_name(&a.device), vec![person])
    };
    let look = mirror
        .inner
        .rpc
        .call_as(&a.device, "move_look", json!({ "chatId": a.chat_id }), &act)
        .await
        // In words here: the code alone would be read as being about this PC.
        .map_err(|e| WireError::new(code::REFUSED, words(&mirror, &a.device, e).message))?;
    let look: Look = serde_json::from_value(look).map_err(not_copied)?;
    let land = with_schedules(landing(ctx, &*db_of(ctx)?, &land_args(&look))?, &look);
    let view = MoveView {
        move_id: a.move_id,
        chat_id: a.chat_id,
        title: look.title,
        from: a.device,
        from_name,
        to_name: mirror.device_name(&me),
        to: me,
        land,
        phase: Phase::Copying,
        done: 0,
        total: 0,
        problem: None,
        by_chat: None,
    };
    if let Some(m) = moves.add(view.clone()) {
        return Err(WireError::new(
            code::REFUSED,
            format!("This chat is already on its way to {}.", m.to_name),
        ));
    }
    emit(ctx, &view);
    let record = Record::new(&view, act);
    mirror
        .inner
        .handle
        .spawn(take(ctx.clone(), mirror.clone(), record));
    Ok(json!({}))
}

async fn pack(
    ctx: &OpCtx,
    moves: Arc<Moves>,
    from: DeviceInfo,
    a: MovePackArgs,
) -> Result<Value, WireError> {
    let ctx = ctx.clone();
    blocking(move || {
        let (db, root) = (db_of(&ctx)?, root_of(&ctx)?);
        // The asking PC has looked, but it is this one that must not let the wrong chat out.
        moving::look(&ctx, &db, &a.chat_id).map_err(refusal)?;
        let (parcel, paths) =
            moving::pack(&db, &root, moves.claude.as_deref(), &a.chat_id).map_err(refusal)?;
        let raw = serde_json::to_vec(&parcel).map_err(not_copied)?;
        let bytes = raw.len();
        let sizes = parcel.files.iter().map(|f| f.bytes);
        let mut st = moves.lock();
        st.packed.retain(|_, p| p.touched.elapsed() < PACKED_TTL);
        st.packed.insert(
            a.move_id,
            Packed {
                to: from.uid,
                parcel: Arc::new(raw),
                files: Arc::new(paths.into_iter().zip(sizes).collect()),
                touched: Instant::now(),
            },
        );
        Ok(json!({ "bytes": bytes }))
    })
    .await
}

async fn read(moves: &Moves, from: &DeviceInfo, a: MoveReadArgs) -> Result<Value, WireError> {
    let gone = || {
        WireError::new(
            code::REFUSED,
            "The copy was interrupted. The chat has not moved; try again.",
        )
    };
    let (parcel, files) = {
        let mut st = moves.lock();
        let p = st
            .packed
            .get_mut(&a.move_id)
            .filter(|p| p.to == from.uid)
            .ok_or_else(gone)?;
        p.touched = Instant::now();
        (p.parcel.clone(), p.files.clone())
    };
    let chunk = match a.file {
        None => {
            let at = usize::try_from(a.offset)
                .unwrap_or(usize::MAX)
                .min(parcel.len());
            parcel[at..(at + MAX_CHUNK_BYTES).min(parcel.len())].to_vec()
        }
        Some(i) => {
            let (path, bytes) = files.get(i).cloned().ok_or_else(gone)?;
            blocking(move || {
                // Only what was packed: the file may have grown since.
                let want = bytes.saturating_sub(a.offset).min(MAX_CHUNK_BYTES as u64);
                let mut file = std::fs::File::open(&path).map_err(not_copied)?;
                file.seek(SeekFrom::Start(a.offset)).map_err(not_copied)?;
                let mut out = Vec::new();
                file.take(want).read_to_end(&mut out).map_err(not_copied)?;
                Ok(out)
            })
            .await?
        }
    };
    Ok(json!({ "data": base64::engine::general_purpose::STANDARD.encode(chunk) }))
}

async fn let_go(
    ctx: &OpCtx,
    moves: Arc<Moves>,
    from: DeviceInfo,
    a: MoveLetGoArgs,
) -> Result<Value, WireError> {
    let ctx = ctx.clone();
    blocking(move || {
        let (db, root) = (db_of(&ctx)?, root_of(&ctx)?);
        let chats: Vec<String> = a.marks.iter().map(|m| m.chat_id.clone()).collect();
        if moving::holds_work(&ctx, &chats) {
            return Err(refusal(moving::busy()));
        }
        let _leaving = moves.leaving.lock().unwrap_or_else(|p| p.into_inner());
        let gone = moving::let_go(&db, &root, &a.move_id, &a.chat_id, &a.marks, &from.uid)
            .map_err(refusal)?;
        moves.lock().packed.remove(&a.move_id);
        moving::left(&ctx, &db, &gone);
        Ok(json!({ "gone": true }))
    })
    .await
}

/// Whether move `move_id` has taken a chat from here to `device`.
pub async fn went(ctx: OpCtx, move_id: String, device: String) -> Result<bool, WireError> {
    let moves = moves(&ctx)?;
    blocking(move || {
        let _leaving = moves.leaving.lock().unwrap_or_else(|p| p.into_inner());
        moving::went(&*db_of(&ctx)?, &move_id, &device).map_err(refusal)
    })
    .await
}
