//! The arrival layer: what happens when new items of this computer's people arrive.
//!
//! Every applied sync page passes through here. In order: the local files of purged items go
//! ([`crate::fetch::Fetch::drop_item`]); new arrivals of this size or less are fetched ahead of
//! any window while `libraryPrefetch` is on; and — when `libraryOnArrival` says so — the window
//! is told (`library_arrived {count, album, ids}`) or one short note naming the new items is sent
//! to the chat named by `libraryArrivalChat`.
//!
//! Only items owned by this computer's person are arrivals: the household's shelf changes every
//! day, and a notice for every change would be noise. The first sync of an empty mirror is the
//! history already on the shelf, not an arrival, so neither the prefetch nor the notice runs for
//! it. The note is sent with the chat runtime's own sender, under the origin Helm's own notes use,
//! so it reads as coming from Helm; a chat that is no longer there is skipped with one log line.

use crate::{
    fetch::Fetch,
    sync::{Page, SyncHook},
};
use helm_core::prefs::PrefKey;
use helm_ipc::{AppEvent, EventSink};
use helm_relay::hub_http::LibraryHub;
use serde_json::{json, Value};
use std::sync::Arc;

/// What happens when new items arrive: `off` (the default), `notify` (the window is told) or
/// `chat` (one note is sent to [`ARRIVAL_CHAT`]).
pub const ON_ARRIVAL: PrefKey = PrefKey::classified("libraryOnArrival");
/// The chat the arrival note goes to (a chat id); unset means the note has nowhere to go.
pub const ARRIVAL_CHAT: PrefKey = PrefKey::classified("libraryArrivalChat");
/// Fetch new arrivals of 25 MB or less to this PC at once (default on).
pub const PREFETCH: PrefKey = PrefKey::classified("libraryPrefetch");

/// The most items one note names by name; beyond that, a count.
const NAME_LIMIT: usize = 5;

pub struct Arrival {
    db: Arc<helm_core::db::Database>,
    hub: Arc<dyn LibraryHub>,
    events: Arc<dyn EventSink>,
    fetch: Option<Arc<Fetch>>,
    rt: Option<Arc<helm_chats::ChatRuntime>>,
}

impl Arrival {
    pub fn new(
        db: Arc<helm_core::db::Database>,
        hub: Arc<dyn LibraryHub>,
        events: Arc<dyn EventSink>,
        fetch: Option<Arc<Fetch>>,
        rt: Option<Arc<helm_chats::ChatRuntime>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            hub,
            events,
            fetch,
            rt,
        })
    }

    /// A preference, or its default when the row is missing or does not parse.
    fn pref<T: serde::de::DeserializeOwned>(&self, key: PrefKey, default: T) -> T {
        self.db
            .snapshot(|tx| -> rusqlite::Result<Option<Value>> {
                Ok(helm_core::prefs::read(tx, key.name()))
            })
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or(default)
    }

    /// This computer's person on the hub: the saved link first, the home profile's person after.
    fn own_person(&self) -> Option<i64> {
        if let Ok(p) = self.hub.person().parse::<i64>() {
            if p > 0 {
                return Some(p);
            }
        }
        self.db
            .snapshot(|tx| helm_profiles::store::home(tx))
            .ok()
            .flatten()
            .and_then(|p| p.hub_person_id)
            .and_then(|s| s.parse().ok())
    }

    /// The display name of the first album an item is in ("" when it is in none).
    fn album_name(&self, item_id: &str) -> String {
        self.db
            .snapshot(|tx| -> rusqlite::Result<String> {
                Ok(tx
                    .query_row(
                        "SELECT a.name FROM library_item_albums m \
                         JOIN library_albums a ON a.id = m.album_id \
                         WHERE m.item_id = ?1 AND m.deleted = 0 AND a.deleted_at IS NULL \
                         ORDER BY a.name COLLATE NOCASE LIMIT 1",
                        [item_id],
                        |r| r.get(0),
                    )
                    .unwrap_or_default())
            })
            .unwrap_or_default()
    }

    /// The file names of the items, as the mirror holds them (at most [`NAME_LIMIT`], then a
    /// count of the rest).
    fn item_names(&self, ids: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for id in ids.iter().take(NAME_LIMIT) {
            let name: Option<String> = self
                .db
                .snapshot(|tx| -> rusqlite::Result<Option<String>> {
                    Ok(tx
                        .query_row(
                            "SELECT COALESCE(NULLIF(caption, ''), name) FROM library_items WHERE id = ?1",
                            [id],
                            |r| r.get(0),
                        )
                        .ok())
                })
                .ok()
                .flatten();
            if let Some(n) = name {
                out.push(n);
            }
        }
        out
    }

    /// `notify`: the window is told, with the album's name for its notice.
    fn notify(&self, ids: &[String]) {
        let album = ids
            .first()
            .map(|id| self.album_name(id))
            .unwrap_or_default();
        self.events.emit(
            AppEvent::new("library_arrived")
                .with("count", ids.len() as i64)
                .with("album", album)
                .with("ids", json!(ids)),
        );
    }

    /// `chat`: one short note into the chat named by `libraryArrivalChat`, naming the new items.
    fn chat_note(&self, ids: &[String]) {
        let chat: Option<String> = self
            .db
            .snapshot(|tx| -> rusqlite::Result<Option<String>> {
                Ok(helm_core::prefs::read(tx, ARRIVAL_CHAT.name())
                    .and_then(|v| v.as_str().map(str::to_owned)))
            })
            .ok()
            .flatten()
            .filter(|s| !s.trim().is_empty());
        let Some(chat) = chat else {
            log::info!("library: items arrived, but no chat is set for the arrival note");
            return;
        };
        let Some(rt) = &self.rt else {
            log::info!("library: items arrived, but no chat runtime is running");
            return;
        };
        let named = self.item_names(ids);
        let text = if named.is_empty() {
            "New items arrived in the Library.".to_owned()
        } else if named.len() < ids.len() {
            format!(
                "New in the Library: {} and {} more.",
                named.join(", "),
                ids.len() - named.len()
            )
        } else {
            format!("New in the Library: {}.", named.join(", "))
        };
        let _ = helm_chats::submit::host_send(
            rt,
            helm_chats::submit::HostSend {
                chat_id: chat.as_str(),
                submission_id: &uuid::Uuid::new_v4().to_string(),
                text: &text,
                origin: helm_chats::types::SubmissionOrigin::App,
                page: None,
                kind: None,
                wait: None,
            },
        );
    }
}

impl SyncHook for Arrival {
    fn applied(&self, page: Page) {
        // What the hub purged for good leaves this PC with it: files, preview and rows.
        for id in &page.purged {
            if let Some(fetch) = &self.fetch {
                fetch.drop_item(id);
            }
        }
        if page.fresh.is_empty() {
            return;
        }
        // Only this computer's people's items are arrivals.
        let me = self.own_person();
        let ids: Vec<String> = page
            .fresh
            .iter()
            .filter(|i| {
                me.is_some_and(|me| {
                    i.get("owner").and_then(Value::as_i64) == Some(me)
                        || i.get("owner")
                            .and_then(Value::as_str)
                            .and_then(|s| s.parse::<i64>().ok())
                            == Some(me)
                })
            })
            .filter_map(|i| i.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect();
        if ids.is_empty() {
            return;
        }
        // The first sync of an empty mirror is the history already on the hub, not arrivals:
        // nothing is fetched ahead of a window and nothing is announced for it.
        if page.first_sync {
            return;
        }
        // Prefetch: new arrivals of this size or less come to this PC at once, on a thread of
        // their own — no window waits on it, and a failure is logged by the fetch layer.
        let prefetch: bool = self.pref(PREFETCH, true);
        if prefetch {
            if let Some(fetch) = &self.fetch {
                let fetch = fetch.clone();
                let ids = ids.clone();
                std::thread::spawn(move || fetch.prefetch(&ids));
            }
        }
        // The arrival notice, when one is wanted.
        let action: String = self.pref(ON_ARRIVAL, "off".to_owned());
        match action.as_str() {
            "notify" => self.notify(&ids),
            "chat" => self.chat_note(&ids),
            _ => {}
        }
    }
}
