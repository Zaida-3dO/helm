//! The reader's level: a vocabulary band from how many common words they know, a grammar band
//! from what they write correctly, and the one the layer pitches at.

use super::types::{Band, Level};

/// The band the number of known common words (rank 5,000 or lower) reaches.
pub fn vocab_band(known_common: u32) -> Band {
    match known_common {
        0..=599 => Band::A1,
        600..=1_499 => Band::A2,
        1_500..=2_999 => Band::B1,
        3_000..=4_499 => Band::B2,
        _ => Band::C1,
    }
}

/// What the reader's writing shows.
#[derive(Clone, Debug, Default)]
pub struct GrammarEvidence {
    /// Forms written correctly at least three times lately.
    pub features: Vec<String>,
    /// Average words per sentence of what they wrote lately (0 when nothing).
    pub words_per_sentence: f32,
}

impl GrammarEvidence {
    fn has(&self, f: &str) -> bool {
        self.features.iter().any(|x| x == f)
    }

    fn count(&self, of: &[&str]) -> usize {
        of.iter().filter(|f| self.has(f)).count()
    }
}

/// The band the reader's grammar reaches: each step needs the one before it.
pub fn grammar_band(e: &GrammarEvidence) -> Band {
    let w = e.words_per_sentence;
    if !(e.has("present")
        && e.count(&["preterite", "perfect", "ir-a", "reflexive"]) >= 2
        && w >= 5.0)
    {
        return Band::A1;
    }
    if !(e.count(&["imperfect", "future", "conditional", "imperative"]) >= 2 && w >= 8.0) {
        return Band::A2;
    }
    if !(e.has("subjunctive") && w >= 11.0) {
        return Band::B1;
    }
    if w >= 14.0 {
        Band::C1
    } else {
        Band::B2
    }
}

/// The band to pitch at: the vocabulary band, held within one step of the grammar band, unless
/// the setting fixes it.
pub fn pick(vocab: Band, grammar: Band, level: Level) -> Band {
    match level.band() {
        Some(b) => b,
        None => vocab.min(grammar.next()),
    }
}

/// The one line the Progress page shows under the band.
pub fn reason(band: Band, level: Level, known_common: u32, features: &[String]) -> String {
    let tenses = if features.is_empty() {
        "none yet".to_owned()
    } else {
        features.join(", ")
    };
    let how = if level.band().is_some() {
        "set in settings".to_owned()
    } else {
        format!("{known_common} common words known")
    };
    format!("{} · {how} · tenses you write: {tenses}", band.as_str())
}
