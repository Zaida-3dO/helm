//! Judging a rendering. Pure: the numbers come in, a verdict goes out. The aims are constants
//! here and in `learner/targets.rs`, so tuning them is a change in one place.

use crate::learner::types::Analysis;
use serde::{Deserialize, Serialize};

/// A rendering passes with this much less known than the aim.
pub const COVERAGE_MARGIN: f32 = 0.03;
/// ... and with this many more new words than the cap.
pub const NEW_SLACK: u32 = 1;
/// The Spanish may have this many times fewer words than the English...
pub const MIN_LENGTH_RATIO: f32 = 0.5;
/// ... or this many times more.
pub const MAX_LENGTH_RATIO: f32 = 2.5;
/// A second try names at most this many words that were too hard.
pub const MAX_HARD_WORDS: usize = 12;

/// What was measured about one attempt.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Facts {
    /// Every placeholder is back exactly once (a summary may leave some out).
    pub placeholders_ok: bool,
    /// The share of counted words that are known (0 to 1).
    pub known: f32,
    /// Distinct words that are new to the reader.
    pub new: u32,
    /// The Spanish word count over the English one, when the length matters for the mode.
    pub length_ratio: Option<f32>,
}

/// What an attempt has to reach.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aim {
    /// The share of words that should be known (0 to 1).
    pub coverage: f32,
    pub max_new: u32,
}

/// The verdict on one attempt.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub placeholders_ok: bool,
    pub passed: bool,
    pub known: f32,
    pub new: u32,
}

/// Judge one attempt against the aim.
pub fn judge(f: Facts, aim: Aim) -> Verdict {
    let length_ok = f
        .length_ratio
        .is_none_or(|r| (MIN_LENGTH_RATIO..=MAX_LENGTH_RATIO).contains(&r));
    Verdict {
        placeholders_ok: f.placeholders_ok,
        passed: f.placeholders_ok
            && f.known >= aim.coverage - COVERAGE_MARGIN
            && f.new <= aim.max_new + NEW_SLACK
            && length_ok,
        known: f.known,
        new: f.new,
    }
}

/// Which attempt to keep, by index: one with its placeholders intact, the first that passes,
/// else the one that is most known (the later on a tie, which had the feedback). `None` when no
/// attempt has its placeholders intact: the message stays in English.
pub fn choose(verdicts: &[Verdict]) -> Option<usize> {
    let intact: Vec<usize> = (0..verdicts.len())
        .filter(|i| verdicts[*i].placeholders_ok)
        .collect();
    if let Some(i) = intact.iter().find(|i| verdicts[**i].passed) {
        return Some(*i);
    }
    intact.into_iter().max_by(|a, b| {
        verdicts[*a]
            .known
            .partial_cmp(&verdicts[*b].known)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.cmp(b))
    })
}

/// Whether the model's text, outside the placeholders that carry the original's own code and
/// links, adds something the transcript would show as live Markdown: an address (`http`, `://`,
/// `www.`, `mailto:`, an e-mail), a link or picture (`](`), an HTML tag (`<` and a letter, `/` or
/// `!`), or code (a backtick or `~~~`). The original had none of these outside its protected
/// pieces, so a rendering with one gained it from the model, or from text the model was fed; it
/// counts as broken, like a lost placeholder.
pub fn adds_markup(rendered: &str) -> bool {
    let lower = rendered.to_lowercase();
    if ["http", "://", "www.", "mailto:", "](", "`", "~~~"]
        .iter()
        .any(|m| lower.contains(m))
    {
        return true;
    }
    let cs: Vec<char> = lower.chars().collect();
    cs.windows(2)
        .any(|w| w[0] == '<' && (w[1].is_alphabetic() || matches!(w[1], '/' | '!')))
        || cs.windows(3).any(|w| {
            w[1] == '@' && w[0].is_alphanumeric() && (w[2].is_alphanumeric() || w[2] == '.')
        })
}

/// The words of a rendering that were too hard, weakest first, each once, for the second try.
pub fn hard_words(a: &Analysis) -> Vec<String> {
    let mut seen: Vec<(String, u8)> = Vec::new();
    for t in a.tokens.iter().filter(|t| t.counted && t.weak) {
        if !seen.iter().any(|(l, _)| *l == t.lemma) {
            seen.push((t.lemma.clone(), t.strength));
        }
    }
    seen.sort_by_key(|(_, s)| *s);
    seen.into_iter()
        .take(MAX_HARD_WORDS)
        .map(|(l, _)| l)
        .collect()
}
