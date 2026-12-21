//! What a rendering is pitched with: the words the reader knows, and a few to practise or meet.
//! The choices are pure functions over what the database holds; the one piece of memory here is
//! which offered words never showed up, so the list rotates.

use super::strength::{KNOWN, NEW_BELOW};
use super::types::{Band, Dialect, Strictness};
use std::collections::HashMap;
use std::sync::Mutex;

/// The most dictionary forms the prompt lists as known.
pub const MAX_KNOWN: usize = 600;
/// The most words offered as targets.
pub const MAX_TARGETS: usize = 8;
const MAX_REINFORCE: usize = 5;
const MAX_INTRODUCE: usize = 3;
/// A word is left out of the offer after this many renderings in a day that never used it.
const OFFERS_BEFORE_REST: usize = 3;
const DAY_MS: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;

/// What the choices need to know about a word the reader has met.
#[derive(Clone, Debug)]
pub struct WordState {
    pub lemma: String,
    pub rank: u32,
    pub strength: f64,
    pub seen: i64,
    pub last_lookup: Option<i64>,
}

/// A word from the list, with the dialect it belongs to when it has a twin.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub lemma: String,
    pub gloss: Option<String>,
    pub dialect: Option<Dialect>,
}

/// The known words, most common first, at most [`MAX_KNOWN`].
pub fn known_list(words: &[WordState]) -> Vec<String> {
    let mut known: Vec<&WordState> = words.iter().filter(|w| w.strength >= KNOWN).collect();
    known.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.lemma.cmp(&b.lemma)));
    known
        .into_iter()
        .take(MAX_KNOWN)
        .map(|w| w.lemma.clone())
        .collect()
}

/// Words part way through: met, but not yet known, and not looked up in the last hour.
pub fn reinforce(words: &[WordState], now: i64, blocked: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut v: Vec<&WordState> = words
        .iter()
        .filter(|w| {
            w.strength >= NEW_BELOW
                && w.strength < KNOWN
                && w.seen >= 1
                && w.last_lookup.is_none_or(|t| now - t >= HOUR_MS)
                && !blocked(&w.lemma)
        })
        .collect();
    v.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.lemma.cmp(&b.lemma)));
    v.into_iter()
        .take(MAX_REINFORCE)
        .map(|w| w.lemma.clone())
        .collect()
}

/// The next words to meet: not known at all, within the next band's reach, and not the other
/// dialect's word. `candidates` come most common first.
pub fn introduce(
    candidates: &[Candidate],
    strength_of: &dyn Fn(&str) -> Option<f64>,
    dialect: Dialect,
    taken: &[String],
    blocked: &dyn Fn(&str) -> bool,
) -> Vec<Candidate> {
    candidates
        .iter()
        .filter(|c| {
            strength_of(&c.lemma).is_none_or(|s| s < NEW_BELOW)
                && c.dialect.is_none_or(|d| d == dialect)
                && !taken.contains(&c.lemma)
                && !blocked(&c.lemma)
        })
        .take(MAX_INTRODUCE)
        .cloned()
        .collect()
}

/// The rank within which a new word may be offered: the next band's edge.
pub fn introduce_cutoff(band: Band) -> u32 {
    band.next().rank_cutoff().min(50_000)
}

/// The share of known words a rendering must reach and the number of unknown ones it may use.
pub fn coverage_of(s: Strictness) -> f32 {
    s.coverage()
}

/// Per person and word: when it was offered and whether the rendering used it.
type Offers = HashMap<(String, String), Vec<(i64, bool)>>;

/// Which target words were offered, and whether a rendering used them. In memory only: it
/// starts empty at every launch.
#[derive(Default)]
pub struct Rotation {
    offers: Mutex<Offers>,
}

impl Rotation {
    /// A rendering was asked to work these words in; `used` are the ones that appeared.
    pub fn note(&self, profile: &str, offered: &[String], used: &[String], now: i64) {
        let mut m = self.offers.lock().unwrap_or_else(|p| p.into_inner());
        for lemma in offered {
            let list = m.entry((profile.to_owned(), lemma.clone())).or_default();
            list.retain(|(at, _)| now - at < DAY_MS);
            list.push((now, used.contains(lemma)));
        }
        m.retain(|_, v| !v.is_empty());
    }

    /// Whether a word has been offered often enough in the last day without being used that it
    /// should rest.
    pub fn resting(&self, profile: &str, lemma: &str, now: i64) -> bool {
        let m = self.offers.lock().unwrap_or_else(|p| p.into_inner());
        m.get(&(profile.to_owned(), lemma.to_owned()))
            .is_some_and(|v| {
                let recent: Vec<_> = v.iter().filter(|(at, _)| now - at < DAY_MS).collect();
                recent.len() >= OFFERS_BEFORE_REST && recent.iter().all(|(_, used)| !used)
            })
    }
}
