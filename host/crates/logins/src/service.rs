//! What can be done with a saved login. The password goes in through [`Logins::save`] and comes
//! out only inside a sealed ticket ([`Logins::issue`]).

use crate::secret::Password;
use crate::site;
use crate::store::{self, Login};
use crate::ticket::{self, Ticket};
use helm_core::credentials::CredentialStore;
use helm_core::db::Database;
use helm_ipc::{ApiError, AppEvent, EventSink};
use helm_mcp::McpStore;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use zeroize::Zeroizing;

/// A removed login can be brought back for a day.
pub const UNDO_MS: i64 = 24 * 60 * 60_000;
/// The most sign-ins with one login in an hour.
pub const PER_HOUR: i64 = 6;
const HOUR_MS: i64 = 60 * 60_000;
/// A sign-in that has not reported after this long counts as unclear.
pub const RESULT_WAIT_MS: i64 = 90_000;
/// What a sign-in can report.
pub const OUTCOMES: &[&str] = &[
    "signed_in",
    "wrong_password",
    "code_needed",
    "human_check",
    "unclear",
    "refused",
];
/// The event that says the list changed.
pub const CHANGED: &str = "logins";
/// The event that tells the user a saved login was used.
pub const NOTICE: &str = "login_notice";

pub struct Logins {
    pub(crate) db: Arc<Database>,
    pub(crate) creds: CredentialStore,
    pub(crate) events: Arc<dyn EventSink>,
    mcp: Option<Arc<McpStore>>,
    /// Held link id to why the PC that runs its chat will not take it.
    pub(crate) refused: Mutex<HashMap<String, String>>,
    /// Ticket id to the chat that asked for it: only that chat's worker may report on it.
    pending: Mutex<HashMap<String, String>>,
    /// Holds a check and what it allows together.
    gate: Mutex<()>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn db_error(e: impl std::fmt::Display) -> ApiError {
    ApiError::internal(format!("saved logins: {e}"))
}

fn file(id: &str) -> String {
    format!("login-{id}")
}

/// The envelope opens only for the login and the origins it was sealed for, so a row edited to
/// point elsewhere takes no password with it.
fn identity(id: &str, origins: &[String]) -> String {
    format!("saved-login\0{id}\0{}", origins.join(" "))
}

/// `t…@…` for an address, `t…` for anything else: enough to tell two logins apart in a notice.
pub fn masked(username: &str) -> String {
    let first: String = username.chars().take(1).collect();
    if username.contains('@') {
        format!("{first}\u{2026}@\u{2026}")
    } else {
        format!("{first}\u{2026}")
    }
}

/// Whether `username`, already trimmed, can be saved.
pub(crate) fn valid_username(username: &str) -> bool {
    !username.is_empty()
        && username.chars().count() <= 254
        && !username.chars().any(char::is_control)
}

/// Why a login cannot be used now, with the next step.
fn unusable(l: &Login) -> Option<String> {
    let turn_on = format!(
        "app_logins turn_on with login \"{}\" shows the user one card",
        l.label
    );
    let again = format!(
        "app_stage_settings changes {{\"credentials\": {{\"for\": \"passwords\", \"site\": \"{}\"}}}} opens the page where they type it again",
        l.site
    );
    match (l.paused.as_deref(), l.enabled) {
        (Some(store::WRONG_PASSWORD), _) => Some(format!(
            "The saved login for {} is paused because the site said the password is wrong. {again}.",
            l.label
        )),
        (Some(_), _) => Some(format!(
            "The saved login for {} is paused because two sign-ins in a row did not work. Look at the site in the browser first; then {turn_on}, or {again}.",
            l.label
        )),
        (None, false) => Some(format!(
            "The saved login for {} is turned off. {turn_on}.",
            l.label
        )),
        (None, true) => None,
    }
}

/// A sign-in ready to hand to the chat's worker.
pub struct Issued {
    pub id: String,
    pub ticket: String,
}

impl Logins {
    pub fn new(
        db: Arc<Database>,
        creds: CredentialStore,
        events: Arc<dyn EventSink>,
        mcp: Option<Arc<McpStore>>,
    ) -> Self {
        Self {
            db,
            creds,
            events,
            mcp,
            refused: Mutex::default(),
            pending: Mutex::default(),
            gate: Mutex::new(()),
        }
    }

    pub(crate) fn changed(&self) {
        self.events.emit(AppEvent::new(CHANGED));
    }

    /// Save a login, or give a saved one (same site and user name) its new password. Answers the
    /// login and, when the browser's list of sites could not be updated, why.
    pub fn save(
        &self,
        typed_site: &str,
        username: &str,
        password: &Password,
        now: i64,
    ) -> Result<(Login, Option<String>), ApiError> {
        let site = site::parse(typed_site).map_err(ApiError::bad_args)?;
        let username = username.trim();
        if !valid_username(username) {
            return Err(ApiError::bad_args("Type the email or user name."));
        }
        let login = {
            let _g = lock(&self.gate);
            self.purge_held(now)?;
            let kept = self
                .db
                .snapshot::<_, rusqlite::Error>(|tx| store::same(tx, &site.name, username))
                .map_err(db_error)?;
            let current = kept.iter().find(|l| l.removed_at.is_none());
            let id = current.map_or_else(
                || uuid::Uuid::new_v4().simple().to_string(),
                |l| l.id.clone(),
            );
            self.creds
                .write(
                    &file(&id),
                    &identity(&id, &site.origins),
                    password.expose().as_bytes(),
                )
                .map_err(|e| {
                    ApiError::internal(format!("The password could not be stored: {e}"))
                })?;
            let login = self
                .db
                .write::<_, rusqlite::Error>(|tx| {
                    // A removed row for the same account is replaced for good.
                    for gone in kept.iter().filter(|l| l.removed_at.is_some()) {
                        store::delete(tx, &gone.id)?;
                    }
                    if current.is_some() {
                        tx.execute(
                            "UPDATE saved_logins SET username = ?2, origins = ?3 WHERE id = ?1",
                            [&id, username, &site.origins.join(" ")],
                        )?;
                        store::set_enabled(tx, &id, true)?;
                        store::outdate_uses(tx, &id)?;
                    } else {
                        let label = store::free_label(tx, &site.name)?;
                        store::insert(
                            tx,
                            &Login {
                                id: id.clone(),
                                label,
                                site: site.name.clone(),
                                origins: site.origins.clone(),
                                username: username.to_owned(),
                                enabled: true,
                                paused: None,
                                last_used: None,
                                removed_at: None,
                            },
                            now,
                        )?;
                    }
                    store::by_id(tx, &id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
                })
                .map_err(db_error)?;
            for gone in kept.iter().filter(|l| l.removed_at.is_some()) {
                let _ = self.creds.forget(&file(&gone.id));
            }
            login
        };
        let note = match &self.mcp {
            Some(mcp) if !helm_mcp::server_change::has_browser_server(mcp) => {
                Some("Saved. To let chats use it, set up My browser in Settings, MCP.".to_owned())
            }
            Some(mcp) => helm_mcp::server_change::allow_sites(mcp, &site.hosts)
                .err()
                .map(|why| format!("Saved. Chats cannot click on the site yet: {why}")),
            None => None,
        };
        self.changed();
        Ok((login, note))
    }

    /// The logins, after settling what never reported.
    pub fn list(&self, now: i64) -> Result<Vec<Login>, ApiError> {
        let _g = lock(&self.gate);
        self.purge_held(now)?;
        self.db
            .snapshot::<_, rusqlite::Error>(store::live)
            .map_err(db_error)
    }

    fn change(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<bool>,
    ) -> Result<(), ApiError> {
        let done = self.db.write::<_, rusqlite::Error>(f).map_err(db_error)?;
        if !done {
            return Err(ApiError::new("not_found", "That login is no longer saved."));
        }
        self.changed();
        Ok(())
    }

    pub fn set_enabled(&self, id: &str, on: bool) -> Result<(), ApiError> {
        self.change(|tx| store::set_enabled(tx, id, on))
    }

    pub fn remove(&self, id: &str, now: i64) -> Result<(), ApiError> {
        self.change(|tx| store::remove(tx, id, now))
    }

    /// Bring back a removed login, within its day.
    pub fn undo_remove(&self, id: &str, now: i64) -> Result<(), ApiError> {
        let _g = lock(&self.gate);
        self.purge_held(now)?;
        self.change(|tx| store::restore(tx, id))
    }

    /// Delete for good what was removed more than a day ago, and settle what never reported.
    pub fn purge(&self, now: i64) -> Result<(), ApiError> {
        let _g = lock(&self.gate);
        self.purge_held(now)
    }

    fn purge_held(&self, now: i64) -> Result<(), ApiError> {
        let shared = self
            .db
            .write(|tx| crate::import::expire(tx, now - crate::import::HELD_MS))
            .map_err(db_error)?;
        for id in &shared {
            self.forget_held(id);
        }
        if !shared.is_empty() {
            self.events.emit(AppEvent::new(crate::import::CARDS));
        }
        let gone = self
            .db
            .write(|tx| {
                for ticket in store::silent(tx, now - RESULT_WAIT_MS)? {
                    store::settle(tx, &ticket, "unclear", now)?;
                }
                store::prune_uses(tx, now - HOUR_MS)?;
                let gone = store::removed_before(tx, now - UNDO_MS)?;
                for id in &gone {
                    store::delete(tx, id)?;
                }
                Ok::<_, rusqlite::Error>(gone)
            })
            .map_err(db_error)?;
        for id in gone {
            if let Err(e) = self.creds.forget(&file(&id)) {
                log::warn!("saved logins: a removed password file stayed: {e}");
            }
        }
        Ok(())
    }

    /// Seal one sign-in for `lease_key`, for the chat `chat_id`. Every refusal says what to do
    /// next, and none holds the password.
    pub fn issue(
        &self,
        chat_id: &str,
        lease_key: &str,
        label: &str,
        grant_secret: &str,
        now: i64,
    ) -> Result<Issued, String> {
        let _g = lock(&self.gate);
        self.purge_held(now).map_err(|e| e.message)?;
        let login = self
            .db
            .snapshot(|tx| store::by_label(tx, label))
            .map_err(|e: rusqlite::Error| e.to_string())?
            .ok_or_else(|| {
                "There is no saved login by that name. app_logins list shows them. To offer to add one, call app_stage_settings with changes {\"credentials\": {\"for\": \"passwords\", \"site\": \"<the site>\"}}."
                    .to_owned()
            })?;
        if let Some(why) = unusable(&login) {
            return Err(why);
        }
        let (waiting, uses) = self
            .db
            .snapshot(|tx| {
                Ok::<_, rusqlite::Error>((
                    store::waiting(tx, &login.id)?,
                    store::uses_since(tx, &login.id, now - HOUR_MS)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        if waiting {
            return Err(format!(
                "A sign-in with the saved login for {} is already running. Wait for it, and read the page before asking again.",
                login.label
            ));
        }
        if uses >= PER_HOUR {
            return Err(format!(
                "The saved login for {} has been used {PER_HOUR} times in the last hour, which is the most. Stop here and tell the user.",
                login.label
            ));
        }
        let unreadable = || {
            format!(
                "The saved password for {} could not be read. app_stage_settings changes {{\"credentials\": {{\"for\": \"passwords\", \"site\": \"{}\"}}}} opens the page where the user types it again.",
                login.label, login.site
            )
        };
        let mut bytes = Zeroizing::new(
            self.creds
                .read(&file(&login.id), &identity(&login.id, &login.origins))
                .map_err(|_| unreadable())?,
        );
        let password = String::from_utf8(std::mem::take(&mut *bytes)).map_err(|_| unreadable())?;
        let password = Password::new(password).map_err(|_| unreadable())?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).map_err(|_| "No random numbers are available.".to_owned())?;
        let ticket = ticket::seal(
            grant_secret,
            lease_key,
            &Ticket {
                id: &id,
                issued_at: u64::try_from(now / 1000).unwrap_or(0),
                origins: &login.origins,
                label: &login.label,
                username: &login.username,
                password: &password,
            },
            nonce,
        )?;
        self.db
            .write(|tx| store::add_use(tx, &id, &login.id, now))
            .map_err(|e: rusqlite::Error| e.to_string())?;
        lock(&self.pending).insert(id.clone(), chat_id.to_owned());
        Ok(Issued { id, ticket })
    }

    /// The ticket never reached the worker: it was not a use.
    pub fn withdraw(&self, ticket_id: &str) {
        lock(&self.pending).remove(ticket_id);
        let _ = self.db.write(|tx| store::drop_use(tx, ticket_id));
    }

    /// How a sign-in ended, from the chat that asked for it. Tells the user.
    pub fn result(
        &self,
        chat_id: &str,
        ticket_id: &str,
        outcome: &str,
        now: i64,
    ) -> Result<(), String> {
        if !OUTCOMES.contains(&outcome) {
            return Err("That is not a sign-in outcome.".into());
        }
        let none = || "No sign-in of this chat waits for that answer.".to_owned();
        let login = {
            let _g = lock(&self.gate);
            let mut pending = lock(&self.pending);
            if pending.get(ticket_id).map(String::as_str) != Some(chat_id) {
                return Err(none());
            }
            pending.remove(ticket_id);
            self.db
                .write(|tx| store::settle(tx, ticket_id, outcome, now))
                .map_err(|e: rusqlite::Error| e.to_string())?
                .ok_or_else(none)?
        };
        let (site, who) = (&login.label, masked(&login.username));
        let mut text = match outcome {
            "signed_in" => format!("Signed in to {site} as {who}"),
            "wrong_password" => format!("{site} said the password for {who} is wrong"),
            "code_needed" => format!("{site} asks for a code: enter it in your browser"),
            "human_check" => format!("{site} asks you to show you are human in your browser"),
            "refused" => format!("A chat tried the saved login for {site}; nothing was typed"),
            _ => format!("Signing in to {site} as {who} may not have worked"),
        };
        if login.paused.is_some() {
            text.push_str(". The saved login is paused: see Settings, Passwords");
        }
        self.events.emit(
            AppEvent::new(NOTICE)
                .with("chatId", chat_id.to_owned())
                .with("text", text),
        );
        self.changed();
        Ok(())
    }
}
