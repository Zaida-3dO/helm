//! The graphics-card service: an optional program on this PC that alone decides which model is on
//! the graphics card. Every request to a model it looks after passes through it, whoever sends it,
//! so it can hold a request until its model is there and let two programs take turns.
//!
//! When it answers at [`ADDRESS`], Helm asks it instead of making room itself:
//!
//! * **A turn** on a model it looks after holds a `turn` lease from the check before the turn to
//!   the turn's end ([`Turns`]). Nothing waits for the model to be ready: the chat's worker talks
//!   to the lease's own address, where a request sent too early is held, not refused. Meanwhile a
//!   thread keeps the lease alive and passes the service's sentence on to the chat ("Paused for a
//!   picture. Back in about a minute."), and takes it away once the model is there.
//! * **Pictures, and local models switched off**, hold a `job` lease ([`Job`]): the memory is
//!   theirs until it is dropped, and the chats it pauses come back by themselves.
//!
//! Without the service nothing here does anything, and Helm makes room as it always did. A lease
//! nobody renews ends by itself, so a Helm that crashed holds nothing for long.

use crate::net::{Conn, Http, NetError};
use crate::routine;
use crate::service::ChatControl;
use helm_chats::types::LocalServerKind;
use helm_core::db::Database;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Where the service answers.
pub const ADDRESS: &str = "http://127.0.0.1:18970";

/// An answer that is not waited for.
const ASK: Duration = Duration::from_secs(3);
/// How long one look at a lease waits for a change. Well inside [`TURN_TTL_S`]: the lease is
/// renewed after each.
const WATCH_S: u64 = 20;
const TURN_TTL_S: u64 = 90;
const JOB_TTL_S: u64 = 120;
/// Between two tries at a service that stopped answering, or at a model that did not start.
const RETRY: Duration = Duration::from_secs(5);
/// How long an unload waits for the card to be let go before it says what is still on it.
const LET_GO: Duration = Duration::from_secs(20);
/// A turn's lease with no turn: the model was made ready for a draft nobody sent, or the turn
/// ended in an error that may be tried again.
const NO_TURN: Duration = Duration::from_secs(60);
/// A service that did not answer is not asked again for this long. A refused connection takes
/// seconds on Windows, and most PCs do not have the service.
const ABSENT_FOR: Duration = Duration::from_secs(60);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    Loading,
    Ready,
    Paused,
    Failed,
    /// Also what a state this Helm does not know counts as.
    #[default]
    #[serde(other)]
    Waiting,
}

#[derive(Clone, Debug, Deserialize)]
struct Why {
    text: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Lease {
    id: String,
    #[serde(default)]
    pub state: LeaseState,
    why: Option<Why>,
    /// The address of the model for this lease's holder.
    pub url: Option<String>,
    #[serde(default)]
    seq: u64,
}

impl Lease {
    /// The sentence to show while the model or the memory is not there. `None` once it is.
    pub fn waiting_for(&self) -> Option<String> {
        if self.state == LeaseState::Ready {
            return None;
        }
        Some(self.why.as_ref().map_or_else(
            || "Waiting for the graphics card.".to_owned(),
            |w| w.text.clone(),
        ))
    }
}

/// A model on the service's list.
#[derive(Clone, Debug, Deserialize)]
pub struct CardModel {
    pub id: String,
    kind: String,
    #[serde(rename = "use")]
    purpose: String,
    /// False: only watched. The service neither loads nor unloads it.
    #[serde(default)]
    managed: bool,
    #[serde(default)]
    served_name: String,
    #[serde(default)]
    full_mib: u64,
    pub min_mib: u64,
    pub context_tokens: Option<u64>,
    pub vision: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Memory {
    #[serde(default)]
    free_mib: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CardNow {
    models: Vec<CardModel>,
    #[serde(default)]
    card: Memory,
}

impl CardNow {
    /// The model it looks after that a server of `kind` calls `name`.
    pub fn chat_model(&self, kind: LocalServerKind, name: &str) -> Option<&CardModel> {
        let word = match kind {
            LocalServerKind::Strata => "strata",
            LocalServerKind::Llamacpp => "llamacpp",
            // It serves one model under one name; Helm asks an Ollama for variants of its own.
            LocalServerKind::Ollama => return None,
        };
        self.models.iter().find(|m| {
            m.managed
                && m.purpose == "chat"
                && m.kind == word
                && routine::same(kind, &m.served_name, name)
        })
    }

    pub fn free_mib(&self) -> u64 {
        self.card.free_mib
    }

    fn pictures(&self) -> Option<&CardModel> {
        self.models.iter().find(|m| m.purpose == "pictures")
    }
}

#[derive(Debug)]
enum Refused {
    /// The lease ended.
    Gone,
    /// Nothing answered.
    Down,
    Said(String),
}

pub struct Card {
    http: Http,
    conn: Conn,
    /// When it was last asked, and whether it answered.
    asked: Mutex<Option<(Instant, bool)>>,
}

impl Card {
    pub fn at(base: &str) -> Self {
        Self {
            http: Http::default(),
            conn: Conn {
                base: base.to_owned(),
                key: None,
            },
            asked: Mutex::new(None),
        }
    }

    /// Whether it answered when last asked. Asks nothing.
    pub fn answered(&self) -> bool {
        lock(&self.asked).is_some_and(|(_, yes)| yes)
    }

    /// What is on the card now. `None`: there is no such service here.
    pub fn now(&self) -> Option<CardNow> {
        if lock(&self.asked).is_some_and(|(at, yes)| !yes && at.elapsed() < ABSENT_FOR) {
            return None;
        }
        let got = self
            .http
            .get(&self.conn, "/v2/state", ASK)
            .ok()
            .filter(|r| r.ok())
            .and_then(|r| serde_json::from_str(&r.body).ok());
        *lock(&self.asked) = Some((Instant::now(), got.is_some()));
        got
    }

    fn read(answer: Result<crate::net::Reply, NetError>) -> Result<Lease, Refused> {
        let r = match answer {
            Ok(r) => r,
            Err(NetError::Unreachable(_)) => return Err(Refused::Down),
            Err(NetError::Other(why)) => return Err(Refused::Said(why)),
        };
        if r.ok() {
            return serde_json::from_str(&r.body).map_err(|e| Refused::Said(e.to_string()));
        }
        if r.status == 404 {
            return Err(Refused::Gone);
        }
        let said = r
            .json()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_owned));
        Err(Refused::Said(
            said.unwrap_or_else(|| format!("status {}", r.status)),
        ))
    }

    fn ask(&self, body: &Value) -> Result<Lease, Refused> {
        Self::read(self.http.post(&self.conn, "/v2/leases", body, ASK))
    }

    /// The lease once it changed after `seq`, or as it is after `wait_s` seconds.
    fn watch(&self, id: &str, seq: u64, wait_s: u64) -> Result<Lease, Refused> {
        Self::read(self.http.get(
            &self.conn,
            &format!("/v2/leases/{id}?wait_s={wait_s}&seq={seq}"),
            Duration::from_secs(wait_s) + ASK,
        ))
    }

    fn renew(&self, id: &str) {
        let path = format!("/v2/leases/{id}/renew");
        let _ = self.http.post(&self.conn, &path, &json!({}), ASK);
    }

    fn release(&self, id: &str) {
        let path = format!("/v2/leases/{id}");
        let _ = self.http.delete(&self.conn, &path, &json!({}), ASK);
    }

    /// Ask for memory and hold it until the answer is dropped. `Err` is a sentence for a person,
    /// or empty once `stop` says so. `note` gets each sentence about what is waited for. After
    /// `patience` the job is answered as it stands: still in line, with what it waits for.
    fn job(
        self: &Arc<Self>,
        ask: Value,
        stop: &dyn Fn() -> bool,
        patience: Option<Duration>,
        note: &dyn Fn(&str),
    ) -> Result<(Job, Option<String>), String> {
        let say = |r: Refused| match r {
            Refused::Said(why) => why,
            Refused::Down | Refused::Gone => {
                "The graphics card service stopped answering.".to_owned()
            }
        };
        let mut lease = self.ask(&ask).map_err(say)?;
        // From here on the lease is renewed, and released however this ends.
        let job = Job::keep(self.clone(), lease.id.clone());
        let since = Instant::now();
        let mut said = None;
        loop {
            if stop() {
                return Err(String::new());
            }
            let why = lease.waiting_for();
            if patience.is_some_and(|p| since.elapsed() >= p) {
                return Ok((job, why));
            }
            match (lease.state, &why) {
                (LeaseState::Ready, _) => return Ok((job, None)),
                (LeaseState::Failed, Some(why)) => return Err(why.clone()),
                (_, Some(why)) if said != Some(why.clone()) => note(why),
                _ => {}
            }
            said = why;
            // Short looks, so a Stop is seen soon.
            lease = self.watch(&lease.id, lease.seq, 1).map_err(say)?;
        }
    }

    /// Hold the card for a round of `count` pictures of the picture chat `chat_id`. `None`: the
    /// service knows nothing about pictures, so whoever makes them makes room as well.
    pub fn for_pictures(
        self: &Arc<Self>,
        now: &CardNow,
        chat_id: &str,
        title: &str,
        count: u32,
        stop: &AtomicBool,
        note: &dyn Fn(&str),
    ) -> Option<Result<Job, String>> {
        let pictures = now.pictures()?;
        let what = if count == 1 {
            "a picture".to_owned()
        } else {
            format!("{count} pictures")
        };
        let mut ask = json!({
            "holder": holder(chat_id), "label": title, "kind": "job", "lane": "typed",
            "for": what, "ttl_s": JOB_TTL_S,
        });
        // One it only watches is started by Helm: the memory is asked for, not the model.
        if pictures.managed {
            ask["model"] = json!(pictures.id);
        } else {
            ask["need_mib"] = json!(pictures.full_mib);
        }
        let stopped = || stop.load(Ordering::SeqCst);
        Some(self.job(ask, &stopped, None, note).map(|(job, _)| job))
    }

    /// Hold the whole card, for as long as local models are switched off. With what it still waits
    /// for, when something else has not let go of it yet: it gets the card once that does.
    pub fn whole(self: &Arc<Self>, what: &str) -> Result<(Job, Option<String>), String> {
        let ask = json!({
            "holder": "helm:models-off", "label": "Helm", "kind": "job", "lane": "typed",
            "need_mib": "all", "for": what, "ttl_s": JOB_TTL_S,
        });
        self.job(ask, &|| false, Some(LET_GO), &|_| {})
    }
}

/// Who a chat is to the service. Its lease and its requests carry the same name.
fn holder(chat_id: &str) -> String {
    format!("chat:{chat_id}")
}

/// Memory held on the card until this is dropped.
pub struct Job {
    end: Option<mpsc::Sender<()>>,
}

impl Job {
    fn keep(card: Arc<Card>, id: String) -> Self {
        let (end, ended) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            let every = Duration::from_secs(JOB_TTL_S / 4);
            while matches!(ended.recv_timeout(every), Err(RecvTimeoutError::Timeout)) {
                card.renew(&id);
            }
            card.release(&id);
        });
        Self { end: Some(end) }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.end.take();
    }
}

/// One chat's turn on a model the service looks after.
struct Turn {
    ask: Value,
    model: String,
    lease: Mutex<Lease>,
    over: AtomicBool,
}

/// The turns under way, by chat.
#[derive(Default)]
pub struct Turns(Mutex<HashMap<String, Arc<Turn>>>);

impl Turns {
    /// Ask for `model` for `turn` and keep the lease until [`Self::finished`]. The
    /// answer is the lease as it stands: most often the model is still loading.
    pub fn begin(
        &self,
        card: &Arc<Card>,
        db: &Arc<Database>,
        chats: Option<Arc<dyn ChatControl>>,
        turn: &helm_chats::local::LocalTurn,
        title: &str,
        model: &CardModel,
    ) -> Result<Lease, String> {
        let (chat_id, lane) = (turn.chat_id.as_str(), turn.lane);
        let ask = json!({
            "holder": holder(chat_id), "label": title, "kind": "turn", "model": model.id,
            "lane": lane.key(), "ttl_s": TURN_TTL_S,
        });
        let lease = card.ask(&ask).map_err(|r| match r {
            Refused::Said(why) => why,
            Refused::Down | Refused::Gone => "it did not answer".to_owned(),
        })?;
        let turn = Arc::new(Turn {
            ask,
            model: model.id.clone(),
            lease: Mutex::new(lease.clone()),
            over: AtomicBool::new(false),
        });
        let before = lock(&self.0).insert(chat_id.to_owned(), turn.clone());
        if let Some(before) = before {
            before.over.store(true, Ordering::SeqCst);
            // The same model again is the same lease, renewed.
            if before.model != model.id {
                before.release(card);
            }
        }
        let (card, db, chat_id) = (card.clone(), db.clone(), chat_id.to_owned());
        std::thread::spawn(move || turn.keep(&card, &db, chats.as_deref(), &chat_id));
        Ok(lease)
    }

    /// The turn ended: its lease goes. Whether there was one.
    pub fn finished(&self, card: &Arc<Card>, chat_id: &str) -> bool {
        let Some(turn) = lock(&self.0).remove(chat_id) else {
            return false;
        };
        turn.over.store(true, Ordering::SeqCst);
        turn.release(card);
        true
    }

    /// The address the worker of `chat_id` talks to.
    pub fn address(&self, chat_id: &str) -> Option<String> {
        let turn = lock(&self.0).get(chat_id).cloned()?;
        let url = lock(&turn.lease).url.clone();
        url
    }
}

impl Turn {
    fn over(&self) -> bool {
        self.over.load(Ordering::SeqCst)
    }

    fn release(&self, card: &Arc<Card>) {
        let (card, id) = (card.clone(), lock(&self.lease).id.clone());
        std::thread::spawn(move || card.release(&id));
    }

    /// Keep the lease alive and the chat told, until the turn is over.
    fn keep(&self, card: &Card, db: &Database, chats: Option<&dyn ChatControl>, chat_id: &str) {
        let mut said: Option<String> = None;
        let mut idle_since: Option<Instant> = None;
        let mut say = |why: Option<String>| {
            if why != said {
                if let Some(c) = chats {
                    c.card_wait(chat_id, why.as_deref());
                }
                said = why;
            }
        };
        while !self.over() {
            let lease = lock(&self.lease).clone();
            say(lease.waiting_for());
            let next = if lease.state == LeaseState::Failed {
                std::thread::sleep(RETRY);
                Err(Refused::Gone)
            } else {
                card.watch(&lease.id, lease.seq, WATCH_S)
            };
            if self.over() {
                return;
            }
            let next = match next {
                // Ended behind our back (the service lost it): a new one, for the same turn.
                Err(Refused::Gone) => card.ask(&self.ask),
                other => other,
            };
            match next {
                Ok(l) => *lock(&self.lease) = l,
                Err(_) => {
                    say(None);
                    std::thread::sleep(RETRY);
                }
            }
            if working(db, chat_id) {
                idle_since = None;
            } else if idle_since.get_or_insert_with(Instant::now).elapsed() >= NO_TURN {
                // Not taken off the list: the worker's address stays the same without a lease.
                if !self.over.swap(true, Ordering::SeqCst) {
                    card.release(&lock(&self.lease).id.clone());
                }
                return;
            }
            let id = lock(&self.lease).id.clone();
            card.renew(&id);
        }
    }
}

fn working(db: &Database, chat_id: &str) -> bool {
    db.snapshot(|tx| {
        tx.query_row(
            "SELECT status IN ('starting', 'running', 'stopping') FROM chats WHERE id = ?1",
            [chat_id],
            |r| r.get(0),
        )
    })
    .unwrap_or(false)
}
