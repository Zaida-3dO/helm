//! The monthly limit. Every paid request, text or media, holds its price here before it is sent
//! and settles it afterwards: one place decides, so two requests at once can never both take the
//! last dollar.
//!
//! What is held lives in memory and goes with the process. What was spent is a row in the ledger.
//! An answer is also written down before it is asked for ([`Budget::reserve_open`]), because nobody
//! can ask about it again: one that Helm stopped in the middle of is booked at the next start, at
//! the most it could cost. A clip needs no such note, because its run says where it had got to.

use crate::store::{self, Spend};
use helm_core::db::Database;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

/// Rounding of many small sums never refuses the last cent.
const SLACK: f64 = 1e-6;

pub struct Budget {
    db: Arc<Database>,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    next: u64,
    by_id: HashMap<u64, f64>,
}

impl Held {
    fn total(&self) -> f64 {
        self.by_id.values().sum()
    }

    fn add(&mut self, usd: f64) -> u64 {
        self.next += 1;
        self.by_id.insert(self.next, usd);
        self.next
    }
}

/// Where the month stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Month {
    pub limit: f64,
    pub spent: f64,
    pub held: f64,
}

impl Month {
    pub fn left(&self) -> f64 {
        (self.limit - self.spent - self.held).max(0.0)
    }

    /// Why `wanted` does not fit, for the person reading the chat and for a chat's tool alike: the
    /// figures, without what to do about it.
    fn refusal(&self, wanted: f64) -> String {
        let held = if self.held >= 0.005 {
            format!(" and {} is held for work under way", usd(self.held))
        } else {
            String::new()
        };
        format!(
            "{} of the {} monthly limit is spent{held}, and this needs about {}.",
            usd(self.spent),
            usd(self.limit),
            usd(wanted)
        )
    }
}

/// Dollars as a person reads them; a sum below a cent keeps its first figures.
pub fn usd(n: f64) -> String {
    if n > 0.0 && n < 0.01 {
        format!("${n:.4}")
    } else if (n - n.round()).abs() < 0.005 {
        format!("${n:.0}")
    } else {
        format!("${n:.2}")
    }
}

/// A price held until it is settled or dropped.
#[must_use]
pub struct Reservation {
    budget: Arc<Budget>,
    id: u64,
    usd: f64,
    /// The spend this was written down as, when it was.
    open: Option<String>,
}

impl Budget {
    /// One for each start of Helm: what the last one left open is booked here.
    pub fn new(db: Arc<Database>) -> Arc<Self> {
        if let Err(e) = db.write(store::book_open) {
            let e: rusqlite::Error = e;
            log::error!("pay as you go: what was under way could not be booked: {e}");
        }
        Arc::new(Self {
            db,
            held: Mutex::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn month_with(&self, held: &Held) -> Result<Month, String> {
        let now = helm_core::now_ms();
        self.db
            .snapshot(|tx| {
                Ok::<_, rusqlite::Error>(Month {
                    limit: store::load(tx).monthly_limit_usd,
                    spent: store::spent_since(tx, store::month_start(now))?,
                    held: held.total(),
                })
            })
            .map_err(|_| "The spend so far could not be read, so nothing was sent.".to_owned())
    }

    pub fn month(&self) -> Result<Month, String> {
        self.month_with(&self.lock())
    }

    /// Hold `usd`, if it fits under the limit with everything spent and held this month.
    pub fn reserve(self: &Arc<Self>, usd: f64) -> Result<Reservation, String> {
        self.reserve_all(&[usd]).map(|mut all| all.remove(0))
    }

    /// Hold the price of `spend` and write it down as under way, so that it counts even when Helm
    /// stops before it is settled. Settle it with the same id.
    pub fn reserve_open(self: &Arc<Self>, spend: &Spend) -> Result<Reservation, String> {
        let mut held = self.reserve(spend.usd)?;
        self.db
            .write(|tx| store::open(tx, spend, helm_core::now_ms()))
            .map_err(|e: rusqlite::Error| {
                log::error!("pay as you go: a request could not be written down: {e}");
                "The spend could not be written down, so nothing was sent.".to_owned()
            })?;
        held.open = Some(spend.id.clone());
        Ok(held)
    }

    /// Hold each of `prices`, or none of them when they do not fit together.
    pub fn reserve_all(self: &Arc<Self>, prices: &[f64]) -> Result<Vec<Reservation>, String> {
        let wanted: f64 = prices.iter().sum();
        if !wanted.is_finite() || prices.iter().any(|p| *p < 0.0) {
            return Err("The price could not be worked out, so nothing was sent.".to_owned());
        }
        let mut held = self.lock();
        let month = self.month_with(&held)?;
        // A limit of nothing allows nothing, whatever the price.
        if month.limit <= 0.0 || month.spent + month.held + wanted > month.limit + SLACK {
            return Err(month.refusal(wanted));
        }
        Ok(prices.iter().map(|p| self.hold_in(&mut held, *p)).collect())
    }

    /// Hold a price that was agreed before this start of Helm, for a clip fal is making already:
    /// it counts, and is never refused.
    pub fn hold(self: &Arc<Self>, usd: f64) -> Reservation {
        self.hold_in(&mut self.lock(), usd)
    }

    fn hold_in(self: &Arc<Self>, held: &mut Held, usd: f64) -> Reservation {
        Reservation {
            budget: self.clone(),
            id: held.add(usd),
            usd,
            open: None,
        }
    }
}

impl Reservation {
    pub fn usd(&self) -> f64 {
        self.usd
    }

    /// Replace what is held with what was spent, in one step as every reader of the month sees it.
    /// A ledger that cannot be written keeps the sum held until Helm is closed.
    pub fn settle(mut self, spend: &Spend) {
        // Number 0 is nobody's: what is held is let go of here, or not at all.
        let id = std::mem::take(&mut self.id);
        let open = self.open.take();
        let mut held = self.budget.lock();
        let booked = self.budget.db.write(|tx| {
            store::book(tx, spend, helm_core::now_ms())?;
            open.iter().try_for_each(|o| store::close(tx, o))
        });
        match booked {
            Ok(()) => {
                held.by_id.remove(&id);
            }
            Err(e) => {
                let e: rusqlite::Error = e;
                log::error!("pay as you go: a spend could not be booked: {e}");
                held.by_id.insert(id, spend.usd.max(self.usd));
            }
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(open) = self.open.take() {
            if let Err(e) = self.budget.db.write(|tx| store::close(tx, &open)) {
                let e: rusqlite::Error = e;
                log::error!("pay as you go: a request that cost nothing stays written down: {e}");
            }
        }
        self.budget.lock().by_id.remove(&self.id);
    }
}
