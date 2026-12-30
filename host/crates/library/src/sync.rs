//! The mirror's sync: pages from the hub applied one transaction at a time, the event the window
//! listens for, and the hook the fetch and arrival layers plug into.
//!
//! A sync runs when the line comes up, when the hub announces a change (`lib_changed` on the
//! line), and every ten minutes besides — a notice lost with a dropped line is caught by the
//! timer. Each page is applied in one transaction and then `library_changed {seq}` goes out, so
//! the window re-reads after every page, not only at the end of a long backlog.

use crate::store;
use helm_ipc::{AppEvent, EventSink};
use helm_relay::client::{Client, LibrarySink};
use helm_relay::hub_http::{HubError, LibraryHub};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// One changes page at a time; the hub caps a page at 500 rows.
const PAGE: i64 = 500;
/// A round of paging stops here however much is left, so a huge backlog cannot hold a sync
/// worker for minutes; the next wake carries on from where this one stopped.
const MAX_PAGES: usize = 40;
/// How often the mirror checks the hub on its own.
const EVERY: Duration = Duration::from_secs(10 * 60);

/// One applied page, as the fetch and arrival layers see it.
#[derive(Clone)]
pub struct Page {
    /// The mirror's seq after the page.
    pub seq: i64,
    /// Items that arrived for the first time with this page (live rows, as the hub sent them).
    pub fresh: Vec<Value>,
    /// Item ids the hub removed for good.
    pub purged: Vec<String>,
    /// True while an empty mirror takes its history in: that is not new arrivals.
    pub first_sync: bool,
}

/// What a sync did. The fetch layer (originals to this PC) and the arrival layer (the notice
/// when new items of this PC's people arrive) register one; until then nothing else happens on a
/// change.
pub trait SyncHook: Send + Sync {
    fn applied(&self, page: Page);
}

/// The mirror and its sync: a service the ops read and the line wakes.
pub struct Library {
    db: Arc<helm_core::db::Database>,
    hub: Arc<dyn LibraryHub>,
    events: Arc<dyn EventSink>,
    /// A sync is running: frames arriving now only set [`Library::dirty`].
    busy: AtomicBool,
    /// Something changed since the last sync.
    dirty: AtomicBool,
    hook: OnceLock<Arc<dyn SyncHook>>,
}

impl Library {
    pub fn new(
        db: Arc<helm_core::db::Database>,
        hub: Arc<dyn LibraryHub>,
        events: Arc<dyn EventSink>,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            hub,
            events,
            busy: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            hook: OnceLock::new(),
        })
    }

    /// The fetch and arrival layer's hook, set once at start.
    pub fn set_hook(&self, hook: Arc<dyn SyncHook>) {
        let _ = self.hook.set(hook);
    }

    /// Whether a hub is saved on this PC.
    pub fn configured(&self) -> bool {
        self.hub.configured()
    }

    /// The hub client itself, for the fetch layer and the change ops (which ask the hub, unlike
    /// the window's reads, which read the mirror).
    pub fn hub(&self) -> Arc<dyn LibraryHub> {
        self.hub.clone()
    }

    /// This PC's person on the hub, as a decimal string.
    pub fn person(&self) -> String {
        self.hub.person()
    }

    /// The hub's library status, as the hub answered it.
    pub fn status(&self) -> Result<Value, HubError> {
        self.hub.status()
    }

    /// The mirror's database, for the ops.
    pub fn db(&self) -> &Arc<helm_core::db::Database> {
        &self.db
    }

    /// The mirror's seq.
    pub fn seq(&self) -> i64 {
        store::seq(&self.db)
    }

    /// Items that arrived since the Library was last opened.
    pub fn unseen(&self) -> i64 {
        store::unseen(&self.db)
    }

    /// Mark the Library seen: the unseen count goes back to nothing.
    pub fn seen(&self) {
        store::mark_seen(&self.db);
    }

    /// Note that something changed; a worker syncs when one is free.
    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::SeqCst);
    }

    /// Sync everything pending now, on the calling thread. `Ok` when the mirror is up to date
    /// (or nothing was pending); `Err` when the hub could not be reached or a page could not be
    /// applied — the caller decides what to do with it (the timer just tries again later).
    pub fn sync(&self) -> Result<(), String> {
        while self.dirty.swap(false, Ordering::SeqCst) {
            if let Err(e) = self.sync_pages() {
                log::info!("library: the sync could not run: {e}");
                return Err(e.to_string());
            }
        }
        Ok(())
    }

    /// Note that something changed and run a sync on a thread of its own. The line's thread and
    /// the op threads never wait on the hub: a worker is started only when none is running, and
    /// it sees the dirty flag again when it looks.
    pub fn wake(self: &Arc<Self>) {
        self.dirty.store(true, Ordering::SeqCst);
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let _ = me.sync();
            me.busy.store(false, Ordering::SeqCst);
            // A frame that landed while the last page was being applied would otherwise wait
            // for the next notice; one more look costs nothing.
            if me.dirty.load(Ordering::SeqCst) {
                me.wake();
            }
        });
    }

    /// Page through everything pending, one transaction per page.
    fn sync_pages(&self) -> Result<(), HubError> {
        let mut since = self.seq();
        let first_sync = since == 0 || store::history_pending(&self.db);
        for _ in 0..MAX_PAGES {
            let feed = self.hub.changes(since, PAGE)?;
            let more = feed.get("more").and_then(Value::as_bool).unwrap_or(false);
            let next = feed.get("seq").and_then(Value::as_i64).unwrap_or(since);
            let applied = self
                .db
                .write(|tx| store::apply_page(tx, &feed, !first_sync))
                .map_err(|e| {
                    log::warn!("library: a page could not be applied: {e}");
                    HubError::BadAnswer
                })?;
            self.events
                .emit(AppEvent::new("library_changed").with("seq", json!(applied.seq)));
            if let Some(hook) = self.hook.get() {
                hook.applied(Page {
                    seq: applied.seq,
                    fresh: applied.fresh,
                    purged: applied.purged,
                    first_sync: applied.first_sync,
                });
            }
            let progressed = next > since;
            since = next.max(since);
            if !more || !progressed {
                break;
            }
        }
        Ok(())
    }
}

/// The mirror's sink on the line: a notice wakes a sync, a new line catches up.
struct LibrarySinkHandle(Arc<Library>);

impl LibrarySink for LibrarySinkHandle {
    fn frame(&self, _frame: Value) {
        self.0.wake();
    }
    fn line_up(&self) {
        self.0.wake();
    }
    fn line_down(&self) {}
}

/// Wire the mirror to the line and start its timer. Called once at start, after the line's
/// services are in place.
pub fn start(handle: &tokio::runtime::Handle, ctx: &helm_ipc::OpCtx) {
    let Some(lib) = ctx.services.get::<Library>() else {
        return;
    };
    if let Some(client) = ctx.services.get::<Client>() {
        client.attach_library(Arc::new(LibrarySinkHandle(lib.clone())));
    }
    let lib = lib.clone();
    handle.spawn(async move {
        let mut every = tokio::time::interval(EVERY);
        loop {
            every.tick().await;
            let lib = lib.clone();
            // The first tick is immediate: a start catches up at once. The hub may not answer
            // (no hub saved, hub down): the timer simply tries again.
            let _ = tokio::task::spawn_blocking(move || {
                lib.dirty.store(true, Ordering::SeqCst);
                let _ = lib.sync();
            })
            .await;
        }
    });
}
