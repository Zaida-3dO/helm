//! How well the reader knows one word: a strength from 0 to 100 that fades with a half-life, and
//! the rules that move both when the reader sees, looks up or writes the word.
//!
//! Pure functions: the clock is passed in, nothing here touches the database.

/// One day, in milliseconds.
pub const DAY_MS: f64 = 86_400_000.0;
/// A word at or above this strength counts as known.
pub const KNOWN: f64 = 60.0;
/// A word below this is new to the reader.
pub const NEW_BELOW: f64 = 20.0;
/// A known word stops counting as learned only when it falls below this (so the "learned this
/// week" list does not flicker around the known line).
pub const FORGOTTEN_BELOW: f64 = 40.0;
/// A word counts as seen once per this long.
pub const SHOWN_SPACING_MS: i64 = 8 * 3_600_000;

const HALF_LIFE_CEILING: f64 = 120.0;
const HALF_LIFE_FLOOR: f64 = 1.0;

/// What is kept about a word.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    /// The strength right after `updated_at`.
    pub s: f64,
    /// Days for the strength to halve.
    pub h: f64,
    pub updated_at: i64,
    pub last_seen: Option<i64>,
    pub last_lookup: Option<i64>,
    pub known_since: Option<i64>,
    pub seen: i64,
    pub looked_up: i64,
    pub produced: i64,
    pub produced_wrong: i64,
    /// `seed`, `basics`, `met` or `marked`.
    pub source: String,
}

impl Cell {
    /// A word met for the first time.
    fn first_meeting(now: i64) -> Cell {
        Cell {
            s: 0.0,
            h: 3.0,
            updated_at: now,
            last_seen: None,
            last_lookup: None,
            known_since: None,
            seen: 0,
            looked_up: 0,
            produced: 0,
            produced_wrong: 0,
            source: "met".into(),
        }
    }

    /// The strength at `now`.
    pub fn current(&self, now: i64) -> f64 {
        decay(self.s, self.h, self.updated_at, now)
    }
}

/// `s` after the time from `from` to `now` has passed with the given half-life.
pub fn decay(s: f64, h: f64, from: i64, now: i64) -> f64 {
    if now <= from {
        return s;
    }
    let days = (now - from) as f64 / DAY_MS;
    s * 2f64.powf(-days / h)
}

/// What happened to a word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// On screen, with no lookup of it in that view.
    Shown,
    /// Its gloss was looked up.
    Hover,
    /// It was in a selection that was translated.
    Span,
    /// The reader wrote it correctly.
    ProducedOk,
    ProducedWrong,
    MarkedKnown,
    MarkedUnknown,
    /// From an imported list of words the reader says they know.
    Seed,
    /// From the bundled starter words.
    Basics,
}

impl Kind {
    /// The name the event table keeps.
    pub fn event(self) -> &'static str {
        match self {
            Kind::Shown => "shown",
            Kind::Hover => "hover",
            Kind::Span => "span",
            Kind::ProducedOk => "produced_ok",
            Kind::ProducedWrong => "produced_wrong",
            Kind::MarkedKnown => "marked_known",
            Kind::MarkedUnknown => "marked_unknown",
            Kind::Seed | Kind::Basics => "seed",
        }
    }
}

/// The result of one event.
#[derive(Clone, Debug, PartialEq)]
pub struct Applied {
    pub cell: Cell,
    /// False when the event did nothing (too soon after the last sighting, or a seed for a word
    /// already there), so nothing needs saving.
    pub changed: bool,
    /// The word moved across the known line, either way.
    pub crossed: bool,
}

fn climb(s: f64, k: f64) -> f64 {
    s + k * (100.0 - s)
}

/// Apply one event to a word. `prev` is `None` for a word with no row yet.
pub fn apply(prev: Option<&Cell>, kind: Kind, now: i64) -> Applied {
    // Imported starter words only ever add a row.
    if matches!(kind, Kind::Seed | Kind::Basics) {
        if let Some(c) = prev {
            return Applied {
                cell: c.clone(),
                changed: false,
                crossed: false,
            };
        }
        let (s, h, source) = match kind {
            Kind::Seed => (85.0, 30.0, "seed"),
            _ => (90.0, 60.0, "basics"),
        };
        let mut c = Cell::first_meeting(now);
        c.s = s;
        c.h = h;
        c.source = source.into();
        return Applied {
            cell: c,
            changed: true,
            crossed: true,
        };
    }
    let mut c = match prev {
        Some(c) => c.clone(),
        None => Cell::first_meeting(now),
    };
    c.s = c.current(now);
    c.updated_at = now;
    let before = c.s;
    match kind {
        Kind::Shown => {
            if let Some(seen) = c.last_seen {
                if now - seen < SHOWN_SPACING_MS {
                    return Applied {
                        cell: prev.cloned().unwrap_or(c),
                        changed: false,
                        crossed: false,
                    };
                }
            }
            c.s = climb(c.s, 0.15);
            c.h = (c.h * 1.5).min(HALF_LIFE_CEILING);
            c.last_seen = Some(now);
            c.seen += 1;
        }
        Kind::Hover => {
            c.s *= 0.6;
            c.h = (c.h * 0.6).max(HALF_LIFE_FLOOR);
            c.last_lookup = Some(now);
            c.looked_up += 1;
        }
        Kind::Span => {
            c.s *= 0.8;
            c.h = (c.h * 0.8).max(HALF_LIFE_FLOOR);
            c.last_lookup = Some(now);
            c.looked_up += 1;
        }
        Kind::ProducedOk => {
            c.s = climb(c.s, 0.35);
            c.h = (c.h * 2.0).min(HALF_LIFE_CEILING);
            c.produced += 1;
        }
        Kind::ProducedWrong => {
            c.s *= 0.85;
            c.h = (c.h * 0.8).max(HALF_LIFE_FLOOR);
            c.produced_wrong += 1;
        }
        Kind::MarkedKnown => {
            c.s = c.s.max(85.0);
            c.h = c.h.max(30.0);
            c.source = "marked".into();
        }
        Kind::MarkedUnknown => {
            c.s = c.s.min(15.0);
            c.h = 3.0;
            c.source = "marked".into();
        }
        Kind::Seed | Kind::Basics => unreachable!("handled above"),
    }
    let crossed = (before >= KNOWN) != (c.s >= KNOWN);
    // `known_since` marks a rise from below the line, so a word that came in known (an imported
    // list) is never "learned"; it is cleared only well below the line.
    if crossed && c.s >= KNOWN {
        c.known_since = Some(now);
    } else if c.s < FORGOTTEN_BELOW {
        c.known_since = None;
    }
    Applied {
        cell: c,
        changed: true,
        crossed,
    }
}
