//! Logins shared as a link. A link caught on its way into a chat is sealed here
//! ([`helm_core::share_link`]), Helm's import window reads the login behind it, and the user
//! saves it or not from a card. An unused one is deleted after a day.
//!
//! | Stage | What is sealed | The card |
//! |---|---|---|
//! | `waiting` | the link | a login is waiting; open it |
//! | `ready` | the password read from the page | save this login? |
//! | `gone` | the link | it could not be read; try again |
//! | `empty` | nothing | the link holds no password |
//!
//! A link pasted into a chat that runs on another PC is carried there ([`Logins::carry`]) and
//! forgotten here. While that PC refuses it, the card shows here and says why.

use crate::secret::Password;
use crate::service::{lock, valid_username, Logins};
use crate::site;
use crate::store::{self, Login};
use helm_core::share_link::LinkKeeper;
use helm_ipc::{ApiError, AppEvent};
use rusqlite::{params, OptionalExtension, Row, Transaction};
use sha2::{Digest, Sha256};
use std::future::Future;
use std::path::Path;
use zeroize::Zeroizing;

/// How long a link, or the login read from it, is held.
pub const HELD_MS: i64 = 24 * 60 * 60_000;
/// The event that says the cards changed.
pub const CARDS: &str = "login_cards";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Waiting,
    Ready,
    Gone,
    Empty,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Waiting => "waiting",
            Stage::Ready => "ready",
            Stage::Gone => "gone",
            Stage::Empty => "empty",
        }
    }

    fn parse(s: &str) -> Stage {
        match s {
            "waiting" => Stage::Waiting,
            "ready" => Stage::Ready,
            "gone" => Stage::Gone,
            _ => Stage::Empty,
        }
    }
}

/// What became of a link sent to the PC that runs its chat.
pub enum Sent {
    Arrived,
    /// That PC could not be reached; it is tried again.
    Away,
    /// That PC answered and will not take it, with why in words for the person.
    Refused(String),
}

/// A held link or login, as the card shows it. It holds no secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub id: String,
    /// The chat it was shared in; empty when none is known.
    pub chat_id: String,
    pub stage: Stage,
    /// Read from the page; empty when the page named none.
    pub site: String,
    pub username: String,
}

pub(crate) fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS login_links (
             id TEXT PRIMARY KEY,
             chat_id TEXT NOT NULL,
             mark TEXT NOT NULL,
             created_at INTEGER NOT NULL,
             stage TEXT NOT NULL,
             site TEXT NOT NULL DEFAULT '',
             username TEXT NOT NULL DEFAULT ''
         );",
    )
}

const COLUMNS: &str = "id, chat_id, stage, site, username";

fn read(r: &Row<'_>) -> rusqlite::Result<Card> {
    Ok(Card {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        stage: Stage::parse(&r.get::<_, String>(2)?),
        site: r.get(3)?,
        username: r.get(4)?,
    })
}

fn by_id(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<Card>> {
    tx.query_row(
        &format!("SELECT {COLUMNS} FROM login_links WHERE id = ?1"),
        [id],
        read,
    )
    .optional()
}

fn link_file(id: &str) -> String {
    format!("loginlink-{id}")
}

fn read_file(id: &str) -> String {
    format!("loginread-{id}")
}

fn identity(name: &str) -> String {
    format!("shared-login\0{name}")
}

/// Delete the rows held since before `before`, answering their ids.
pub(crate) fn expire(tx: &Transaction<'_>, before: i64) -> rusqlite::Result<Vec<String>> {
    let ids = {
        let mut st = tx.prepare("SELECT id FROM login_links WHERE created_at <= ?1")?;
        let rows = st
            .query_map([before], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    tx.execute("DELETE FROM login_links WHERE created_at <= ?1", [before])?;
    Ok(ids)
}

fn db_error(e: impl std::fmt::Display) -> ApiError {
    ApiError::internal(format!("saved logins: {e}"))
}

fn not_held() -> ApiError {
    ApiError::new("not_found", "That shared login is no longer held.")
}

impl Logins {
    fn cards_changed(&self) {
        self.events.emit(AppEvent::new(CARDS));
    }

    /// Delete the sealed files of one held link.
    pub(crate) fn forget_held(&self, id: &str) {
        for name in [link_file(id), read_file(id)] {
            if let Err(e) = self.creds.forget(&name) {
                log::warn!("saved logins: a shared login's file stayed: {e}");
            }
        }
    }

    /// At startup: delete the sealed files a crash or a failed write left without a row.
    pub fn forget_orphans(&self, folder: &Path) {
        let Ok(files) = std::fs::read_dir(folder) else {
            return;
        };
        for file in files.flatten() {
            let name = file.file_name();
            let Some(name) = name.to_str().and_then(|n| n.strip_suffix(".cred")) else {
                continue;
            };
            let held = name
                .strip_prefix("loginlink-")
                .or_else(|| name.strip_prefix("loginread-"));
            if held.is_some_and(|id| self.card(id).is_err_and(|e| e.code == "not_found")) {
                if let Err(e) = self.creds.forget(name) {
                    log::warn!("saved logins: a shared login's file stayed: {e}");
                }
            }
        }
    }

    /// Give the links held for `from` to the chat `to`. `from` is a chat's or a draft's id, or
    /// `draft:` alone for every draft of the New chat page.
    pub fn move_links(&self, from: &str, to: &str) -> Result<usize, ApiError> {
        let moved = self
            .db
            .write::<_, rusqlite::Error>(|tx| {
                tx.execute(
                    "UPDATE login_links SET chat_id = ?2
                     WHERE chat_id = ?1 OR (?1 = 'draft:' AND substr(chat_id, 1, 6) = ?1)",
                    [from, to],
                )
            })
            .map_err(db_error)?;
        if moved > 0 {
            self.cards_changed();
        }
        Ok(moved)
    }

    /// Why the PC that runs a held link's chat will not take it.
    pub fn refusal(&self, id: &str) -> Option<String> {
        lock(&self.refused).get(id).cloned()
    }

    fn hold(&self, chat_id: &str, link: &str, now: i64) -> Result<String, String> {
        let mark: String = Sha256::digest(link.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let id = uuid::Uuid::new_v4().simple().to_string();
        let kept: Option<String> = self
            .db
            .snapshot::<_, rusqlite::Error>(|tx| {
                tx.query_row("SELECT id FROM login_links WHERE mark = ?1", [&mark], |r| {
                    r.get(0)
                })
                .optional()
            })
            .map_err(|e| e.to_string())?;
        if let Some(kept) = kept {
            self.name_chat(&kept, chat_id);
            return Ok(kept);
        }
        let name = link_file(&id);
        self.creds
            .write(&name, &identity(&name), link.as_bytes())
            .map_err(|e| e.to_string())?;
        self.db
            .write::<_, rusqlite::Error>(|tx| {
                tx.execute(
                    "INSERT INTO login_links(id, chat_id, mark, created_at, stage)
                     VALUES (?1, ?2, ?3, ?4, 'waiting')",
                    params![id, chat_id, mark, now],
                )
            })
            .map_err(|e| e.to_string())?;
        self.cards_changed();
        Ok(id)
    }

    fn name_chat(&self, id: &str, chat_id: &str) {
        if chat_id.is_empty() {
            return;
        }
        let done = self.db.write::<_, rusqlite::Error>(|tx| {
            tx.execute(
                "UPDATE login_links SET chat_id = ?2 WHERE id = ?1",
                [id, chat_id],
            )
        });
        match done {
            Ok(_) => self.cards_changed(),
            Err(e) => log::warn!("saved logins: a shared login's chat was not noted: {e}"),
        }
    }

    pub fn card(&self, id: &str) -> Result<Card, ApiError> {
        self.db
            .snapshot::<_, rusqlite::Error>(|tx| by_id(tx, id))
            .map_err(db_error)?
            .ok_or_else(not_held)
    }

    /// What is held, oldest first, each with whether saving it would replace a saved password.
    pub fn cards(&self, now: i64) -> Result<Vec<(Card, bool)>, ApiError> {
        self.purge(now)?;
        self.db
            .snapshot::<_, rusqlite::Error>(|tx| {
                let mut st = tx.prepare(&format!(
                    "SELECT {COLUMNS} FROM login_links ORDER BY created_at, id"
                ))?;
                let cards = st
                    .query_map([], read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                cards
                    .into_iter()
                    .map(|c| {
                        let replaces = !c.site.is_empty()
                            && store::same(tx, &c.site, &c.username)?
                                .iter()
                                .any(|l| l.removed_at.is_none());
                        Ok((c, replaces))
                    })
                    .collect()
            })
            .map_err(db_error)
    }

    /// The link of a card still to be read, for the import window.
    pub fn link(&self, id: &str) -> Result<Zeroizing<String>, ApiError> {
        if !matches!(self.card(id)?.stage, Stage::Waiting | Stage::Gone) {
            return Err(not_held());
        }
        let name = link_file(id);
        let bytes = Zeroizing::new(
            self.creds
                .read(&name, &identity(&name))
                .map_err(|_| not_held())?,
        );
        Ok(Zeroizing::new(
            String::from_utf8(bytes.to_vec()).map_err(|_| not_held())?,
        ))
    }

    /// The page gave its login: hold it, and delete the link, which has had its one view.
    /// `website` is the page's own words for the site and may be empty or no address at all.
    pub fn read_login(
        &self,
        id: &str,
        website: &str,
        username: &str,
        password: &Password,
    ) -> Result<(), ApiError> {
        self.card(id)?;
        let site = site::parse(website).map(|s| s.name).unwrap_or_default();
        let name = read_file(id);
        self.creds
            .write(&name, &identity(&name), password.expose().as_bytes())
            .map_err(|e| ApiError::internal(format!("The password could not be stored: {e}")))?;
        // One that could not be saved is left for the person to type on the card.
        let username = Some(username.trim()).filter(|u| valid_username(u));
        self.set_stage(id, Stage::Ready, &site, username.unwrap_or(""))
    }

    /// The link gave no login: `Gone` (the page could not show it: used up, or no network, so
    /// the link is kept to be tried again) or `Empty` (no password behind it).
    pub fn read_nothing(&self, id: &str, stage: Stage) -> Result<(), ApiError> {
        self.set_stage(id, stage, "", "")
    }

    fn set_stage(
        &self,
        id: &str,
        stage: Stage,
        site: &str,
        username: &str,
    ) -> Result<(), ApiError> {
        self.db
            .write::<_, rusqlite::Error>(|tx| {
                tx.execute(
                    "UPDATE login_links SET stage = ?2, site = ?3, username = ?4 WHERE id = ?1",
                    [id, stage.as_str(), site, username],
                )
            })
            .map_err(db_error)?;
        if stage != Stage::Gone {
            if let Err(e) = self.creds.forget(&link_file(id)) {
                log::warn!("saved logins: a used link's file stayed: {e}");
            }
        }
        self.cards_changed();
        Ok(())
    }

    /// The user said yes: save it as the form does. `site` and `username` are what the card
    /// shows; the page's own user name wins where it had one.
    pub fn accept(
        &self,
        id: &str,
        site: &str,
        username: &str,
        now: i64,
    ) -> Result<(Card, Login, Option<String>), ApiError> {
        let card = self.card(id)?;
        if card.stage != Stage::Ready {
            return Err(not_held());
        }
        let name = read_file(id);
        let bytes = Zeroizing::new(
            self.creds
                .read(&name, &identity(&name))
                .map_err(|_| not_held())?,
        );
        let password = Password::new(String::from_utf8(bytes.to_vec()).map_err(|_| not_held())?)
            .map_err(|_| not_held())?;
        let username = if card.username.is_empty() {
            username
        } else {
            &card.username
        };
        let (login, note) = self.save(site, username, &password, now)?;
        self.discard(id)?;
        Ok((card, login, note))
    }

    /// Forget everything about one held link, answering what its card said.
    pub fn discard(&self, id: &str) -> Result<Card, ApiError> {
        let card = self.card(id)?;
        self.db
            .write::<_, rusqlite::Error>(|tx| {
                tx.execute("DELETE FROM login_links WHERE id = ?1", [id])
            })
            .map_err(db_error)?;
        self.forget_held(id);
        lock(&self.refused).remove(id);
        self.cards_changed();
        Ok(card)
    }

    /// One pass of carrying: each waiting link whose chat runs elsewhere (`away`) is sent there
    /// and forgotten here once that PC has it. One it refuses is tried again, so that an update
    /// there is enough.
    pub async fn carry<F>(
        &self,
        away: impl Fn(&str) -> bool,
        send: impl Fn(String, Zeroizing<String>) -> F,
    ) where
        F: Future<Output = Sent>,
    {
        let Ok(cards) = self.cards(helm_core::now_ms()) else {
            return;
        };
        for (card, _) in cards {
            if card.stage != Stage::Waiting || !away(&card.chat_id) {
                continue;
            }
            let Ok(link) = self.link(&card.id) else {
                continue;
            };
            match send(card.chat_id, link).await {
                Sent::Arrived => {
                    if let Err(e) = self.discard(&card.id) {
                        log::warn!("{}", e.message);
                    }
                }
                Sent::Refused(why) => {
                    let before = lock(&self.refused).insert(card.id, why.clone());
                    if before.as_ref() != Some(&why) {
                        self.cards_changed();
                    }
                }
                Sent::Away => {}
            }
        }
    }
}

impl LinkKeeper for Logins {
    fn keep(&self, chat_id: &str, link: &str) -> Option<String> {
        self.hold(chat_id, link, helm_core::now_ms())
            .map_err(|e| log::warn!("saved logins: a shared login was not kept: {e}"))
            .ok()
    }

    fn assign(&self, id: &str, chat_id: &str) {
        self.name_chat(id, chat_id);
    }
}
