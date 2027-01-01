//! The bundled word list: Spanish word forms to their dictionary form, with a frequency rank and
//! a short English gloss, plus the table of word pairs that differ between Spain and Latin
//! America and the most common English words.
//!
//! The list is compressed inside the binary and read into memory the first time something asks
//! for it, never at start-up. Lookups try the exact form first and then fold case and accents; an
//! unknown word comes back as itself with the highest rank, in the highest band. A short
//! hand-written table corrects the dictionary form and gloss of the most common words (articles,
//! pronouns, common verb forms), which a list ranked by frequency alone gets wrong.

use crate::learner::types::{Band, Dialect, Lang, Lemma};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Read;

const LEXICON_GZ: &[u8] = include_bytes!("../data/es-lexicon.tsv.gz");
const VARIANTS: &str = include_str!("../data/es-variants.tsv");
const OVERRIDES: &str = include_str!("../data/es-overrides.tsv");
const BASICS: &str = include_str!("../data/es-basics.txt");
const ENGLISH_COMMON: &str = include_str!("../data/english-common.txt");

/// The rank given to a word the list does not know.
pub const UNKNOWN_RANK: u32 = 99_999;

/// Pronouns that attach to the end of an infinitive, a gerund or a command (`dármelo`).
const CLITICS: [&str; 11] = [
    "me", "te", "se", "lo", "la", "le", "nos", "os", "los", "las", "les",
];

/// One dictionary form.
#[derive(Clone, Debug)]
pub struct LemmaInfo {
    pub lemma: String,
    pub rank: u32,
    pub gloss: Option<String>,
    /// The dialect the word belongs to when it has a twin in the other one.
    pub dialect: Option<Dialect>,
    /// The other dialect's word for the same thing.
    pub variant_of: Option<String>,
}

pub struct Lexicon {
    /// Exact lower-case form to the dictionary forms (indexes into `lemmas`) it may belong to.
    exact: HashMap<String, Vec<u32>>,
    folded: HashMap<String, Vec<u32>>,
    /// Ordered by rank, ascending.
    lemmas: Vec<LemmaInfo>,
    by_lemma: HashMap<String, u32>,
    /// Gloss from the pair table, for a word the list has no gloss for.
    variant_gloss: HashMap<String, String>,
    english: HashSet<String>,
    version: String,
}

/// Lower-case, accents and diaeresis removed, `ñ` kept.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        match c {
            'á' | 'à' | 'â' | 'ä' => out.push('a'),
            'é' | 'è' | 'ê' | 'ë' => out.push('e'),
            'í' | 'ì' | 'î' | 'ï' => out.push('i'),
            'ó' | 'ò' | 'ô' | 'ö' => out.push('o'),
            'ú' | 'ù' | 'û' | 'ü' => out.push('u'),
            // Combining acute, grave, circumflex and diaeresis.
            '\u{0300}' | '\u{0301}' | '\u{0302}' | '\u{0308}' => {}
            c => out.push(c),
        }
    }
    out
}

/// A run of letters in a text, with where it sits (byte offsets).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tok<'a> {
    pub start: usize,
    pub end: usize,
    pub text: &'a str,
}

/// The letter runs of a text.
pub fn tokenize(text: &str) -> Vec<Tok<'_>> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (i, c) in text.char_indices() {
        let letter =
            c.is_alphabetic() || matches!(c, '\u{0300}' | '\u{0301}' | '\u{0302}' | '\u{0308}');
        match (letter, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push(Tok {
                    start: s,
                    end: i,
                    text: &text[s..i],
                });
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push(Tok {
            start: s,
            end: text.len(),
            text: &text[s..],
        });
    }
    out
}

/// The band of a frequency rank.
pub fn band_of_rank(rank: u32) -> Band {
    match rank {
        0..=800 => Band::A1,
        801..=2_000 => Band::A2,
        2_001..=4_000 => Band::B1,
        4_001..=7_000 => Band::B2,
        _ => Band::C1,
    }
}

impl Lexicon {
    /// Read the embedded list. A damaged list is a build error, so this only fails in a test of
    /// the build itself.
    pub fn load() -> Result<Self, String> {
        let mut text = String::new();
        GzDecoder::new(LEXICON_GZ)
            .read_to_string(&mut text)
            .map_err(|e| format!("the bundled word list is unreadable: {e}"))?;
        let version = {
            let digest = Sha256::new()
                .chain_update(LEXICON_GZ)
                .chain_update(OVERRIDES)
                .finalize();
            let mut s = String::new();
            for b in &digest[..6] {
                s.push_str(&format!("{b:02x}"));
            }
            s
        };
        Self::from_tsv(&text, OVERRIDES, VARIANTS, ENGLISH_COMMON, version)
    }

    /// Build from the list's text (tests use their own). `overrides` rows are
    /// `form<TAB>lemma<TAB>gloss`: the form belongs only to that dictionary form, and a gloss
    /// replaces the list's. A row naming a dictionary form the list does not have is skipped.
    pub fn from_tsv(
        tsv: &str,
        overrides: &str,
        variants: &str,
        english: &str,
        version: String,
    ) -> Result<Self, String> {
        // Dictionary forms first, in rank order, so an index is a rank order too.
        let mut lemma_rows: Vec<(u32, String, Option<String>)> = Vec::new();
        let mut form_rows: Vec<(String, String)> = Vec::new();
        for line in tsv.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut f = line.split('\t');
            let (Some(form), Some(lemma), Some(rank)) = (f.next(), f.next(), f.next()) else {
                continue;
            };
            let Ok(rank) = rank.parse::<u32>() else {
                continue;
            };
            let gloss = f.next().filter(|g| !g.is_empty()).map(str::to_owned);
            if form == lemma {
                lemma_rows.push((rank, lemma.to_owned(), gloss));
            } else {
                form_rows.push((form.to_owned(), lemma.to_owned()));
            }
        }
        lemma_rows.sort();
        lemma_rows.dedup_by(|a, b| a.1 == b.1);
        let mut lemmas: Vec<LemmaInfo> = Vec::with_capacity(lemma_rows.len());
        let mut by_lemma: HashMap<String, u32> = HashMap::new();
        for (rank, lemma, gloss) in lemma_rows {
            by_lemma.insert(lemma.clone(), lemmas.len() as u32);
            lemmas.push(LemmaInfo {
                lemma,
                rank,
                gloss,
                dialect: None,
                variant_of: None,
            });
        }
        if lemmas.is_empty() {
            return Err("the word list has no dictionary forms".into());
        }
        let mut exact: HashMap<String, Vec<u32>> = HashMap::new();
        let mut folded: HashMap<String, Vec<u32>> = HashMap::new();
        let mut add = |form: &str, idx: u32| {
            let v = exact.entry(form.to_lowercase()).or_default();
            if !v.contains(&idx) {
                v.push(idx);
            }
            let v = folded.entry(fold(form)).or_default();
            if !v.contains(&idx) {
                v.push(idx);
            }
        };
        for (i, l) in lemmas.iter().enumerate() {
            add(&l.lemma, i as u32);
        }
        for (form, lemma) in &form_rows {
            if let Some(&idx) = by_lemma.get(lemma) {
                add(form, idx);
            }
        }
        for line in overrides.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut f = line.split('\t');
            let (Some(form), Some(lemma)) = (f.next(), f.next()) else {
                continue;
            };
            let Some(&idx) = by_lemma.get(lemma) else {
                continue;
            };
            exact.insert(form.to_lowercase(), vec![idx]);
            let v = folded.entry(fold(form)).or_default();
            if !v.contains(&idx) {
                v.push(idx);
            }
            if let Some(gloss) = f.next().filter(|g| !g.is_empty()) {
                lemmas[idx as usize].gloss = Some(gloss.to_owned());
            }
        }
        // Spain/Latin America pairs: each side learns the other's word.
        let mut variant_gloss = HashMap::new();
        for line in variants.lines() {
            let mut f = line.split('\t');
            let (Some(spain), Some(latam)) = (f.next(), f.next()) else {
                continue;
            };
            let gloss = f.next().unwrap_or("").to_owned();
            for (word, other, dialect) in [
                (spain, latam, Dialect::Spain),
                (latam, spain, Dialect::LatinAmerica),
            ] {
                if word == other {
                    continue;
                }
                variant_gloss
                    .entry(word.to_owned())
                    .or_insert_with(|| gloss.clone());
                if let Some(&i) = by_lemma.get(word) {
                    let l = &mut lemmas[i as usize];
                    l.dialect.get_or_insert(dialect);
                    l.variant_of.get_or_insert_with(|| other.to_owned());
                }
            }
        }
        let english = english
            .split_whitespace()
            .map(|w| w.to_lowercase())
            .collect();
        Ok(Self {
            exact,
            folded,
            lemmas,
            by_lemma,
            variant_gloss,
            english,
            version,
        })
    }

    /// A short fingerprint of the bundled list; a changed list reloads the stored copy.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Every dictionary form, most common first.
    pub fn lemmas(&self) -> &[LemmaInfo] {
        &self.lemmas
    }

    pub fn info(&self, lemma: &str) -> Option<&LemmaInfo> {
        self.by_lemma.get(lemma).map(|&i| &self.lemmas[i as usize])
    }

    /// The gloss of a dictionary form: the list's own, else the pair table's.
    pub fn gloss(&self, lemma: &str) -> Option<String> {
        self.info(lemma)
            .and_then(|i| i.gloss.clone())
            .or_else(|| self.variant_gloss.get(lemma).cloned())
    }

    /// The other dialect's word for this one, when there is one.
    pub fn variant(&self, lemma: &str) -> Option<(&str, Dialect)> {
        let i = self.info(lemma)?;
        Some((i.variant_of.as_deref()?, i.dialect?))
    }

    fn lookup(&self, word: &str) -> Option<&LemmaInfo> {
        let pick = |v: &Vec<u32>| {
            v.iter()
                .map(|&i| &self.lemmas[i as usize])
                .min_by_key(|l| l.rank)
        };
        self.exact
            .get(word)
            .and_then(pick)
            .or_else(|| self.folded.get(&fold(word)).and_then(pick))
    }

    /// Whether the word (any form, accents and case ignored) is in the list.
    pub fn knows(&self, word: &str) -> bool {
        self.lookup(&word.to_lowercase()).is_some()
    }

    /// Whether the word is in the list exactly as written (case ignored, accents counted): then
    /// `esta` is its own word and never a misspelt `está`.
    pub fn knows_exact(&self, word: &str) -> bool {
        self.exact.contains_key(&word.to_lowercase())
    }

    /// The dictionary form of a word: the exact form first, then with accents folded; among
    /// several the most common wins. Pronouns attached to the end are taken off once when the
    /// whole word is not in the list. Anything else is its own dictionary form, in the highest
    /// band.
    pub fn lemmatize(&self, word: &str) -> Lemma {
        let w = word.to_lowercase();
        let hit = self.lookup(&w).or_else(|| self.strip_clitics(&w));
        match hit {
            Some(i) => Lemma {
                lemma: i.lemma.clone(),
                rank: i.rank,
                band: band_of_rank(i.rank),
                found: true,
            },
            None => Lemma {
                lemma: w,
                rank: UNKNOWN_RANK,
                band: Band::C1,
                found: false,
            },
        }
    }

    fn strip_clitics(&self, w: &str) -> Option<&LemmaInfo> {
        // Two pronouns first (`dármelo`), then one (`dame`, `hacerlo`).
        for count in [2, 1] {
            let mut rest = w;
            let mut taken = 0;
            while taken < count {
                match CLITICS
                    .iter()
                    .filter(|c| rest.len() > c.len() + 1 && rest.ends_with(**c))
                    .max_by_key(|c| c.len())
                {
                    Some(c) => {
                        rest = &rest[..rest.len() - c.len()];
                        taken += 1;
                    }
                    None => break,
                }
            }
            if taken == count && rest.chars().count() >= 2 {
                if let Some(i) = self.lookup(rest) {
                    return Some(i);
                }
            }
        }
        None
    }

    /// Whether a word is one of the most common English words.
    pub fn is_english_common(&self, word: &str) -> bool {
        self.english.contains(&word.to_lowercase())
    }

    /// Spanish, English or a mix, from how many of the words are Spanish ones.
    pub fn detect_language(&self, text: &str) -> Lang {
        let toks = tokenize(text);
        if toks.is_empty() {
            return Lang::English;
        }
        let spanish = toks
            .iter()
            .filter(|t| self.knows(t.text) && !self.is_english_common(t.text))
            .count();
        let mut score = spanish as f32 / toks.len() as f32;
        if text.chars().any(|c| {
            matches!(
                c,
                '¿' | '¡'
                    | 'ñ'
                    | 'Ñ'
                    | 'á'
                    | 'é'
                    | 'í'
                    | 'ó'
                    | 'ú'
                    | 'Á'
                    | 'É'
                    | 'Í'
                    | 'Ó'
                    | 'Ú'
            )
        }) {
            score += 0.2;
        }
        let score = score.min(1.0);
        if score >= 0.6 {
            Lang::Spanish
        } else if score <= 0.25 {
            Lang::English
        } else {
            Lang::Mixed
        }
    }

    /// Whether the writer meant Spanish. [`detect_language`](Self::detect_language) is generous: a
    /// short English message with a name or a slip in it ("i don't see it", "restart local") looks
    /// mixed to it. This asks for a word or a sign that only Spanish has, or for more than one word
    /// of plain Spanish.
    pub fn meant_as_spanish(&self, text: &str) -> bool {
        let lang = self.detect_language(text);
        let toks = tokenize(text);
        lang != Lang::English
            && (text.contains(['¿', '¡'])
                || toks
                    .iter()
                    .any(|t| PLAINLY_SPANISH.contains(&t.text.to_lowercase().as_str()))
                || (lang == Lang::Spanish && (toks.len() > 1 || !text.is_ascii())))
    }
}

/// Small words that English has no use for, and short answers that stand alone.
const PLAINLY_SPANISH: &[&str] = &[
    "el", "los", "las", "un", "una", "unos", "unas", "del", "al", "que", "qué", "y", "es", "está",
    "esta", "este", "esto", "eso", "esa", "ese", "se", "su", "sus", "mi", "mis", "tu", "tus", "te",
    "yo", "lo", "le", "les", "nos", "por", "para", "con", "como", "cómo", "pero", "porque",
    "cuando", "donde", "dónde", "muy", "más", "hay", "ser", "estoy", "están", "tengo", "tiene",
    "quiero", "puedo", "puedes", "hacer", "haz", "hola", "gracias", "vale", "sigue", "adelante",
    "perfecto", "claro", "listo", "bueno", "buenos", "buenas", "sí", "también", "ahora", "aquí",
    "nada",
];

/// Whether a word is one of the most common English words, without loading the word list.
pub fn common_english(word: &str) -> bool {
    static SET: std::sync::OnceLock<HashSet<String>> = std::sync::OnceLock::new();
    SET.get_or_init(|| {
        ENGLISH_COMMON
            .split_whitespace()
            .map(str::to_lowercase)
            .collect()
    })
    .contains(&word.to_lowercase())
}

/// The starter words: one dictionary form per line.
pub fn basics() -> Vec<&'static str> {
    BASICS
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

// ---- The word card's table ----

const WORDS_GZ: &[u8] = include_bytes!("../data/es-words.tsv.gz");

/// What the word card knows about one form without asking a model: its dictionary form, plainly
/// what the form is, the part of speech, a noun's gender and up to three meanings.
#[derive(Clone, Debug, PartialEq)]
pub struct WordInfo {
    pub lemma: String,
    pub rank: u32,
    pub pos: String,
    pub gender: String,
    pub senses: Vec<String>,
    pub form_desc: String,
}

pub struct WordTable {
    exact: HashMap<String, WordInfo>,
    folded: HashMap<String, WordInfo>,
    /// The other words a form can also be (`lista`: ready, or a list), behind the first one.
    more: HashMap<String, Vec<WordInfo>>,
}

/// The most words one form is read as.
const MAX_READINGS: usize = 4;

impl WordTable {
    /// Read the table's text. Rows are form, lemma, rank, pos, gender, the meanings (\x1f apart)
    /// and the form note; a form named twice keeps the row of the better-ranked lemma, because the
    /// rows arrive in rank order.
    pub fn from_tsv(text: &str) -> Self {
        let mut exact = HashMap::new();
        let mut folded = HashMap::new();
        let mut more: HashMap<String, Vec<WordInfo>> = HashMap::new();
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 7 {
                continue;
            }
            let info = WordInfo {
                lemma: f[1].to_owned(),
                rank: f[2].parse().unwrap_or(UNKNOWN_RANK),
                pos: f[3].to_owned(),
                gender: f[4].to_owned(),
                senses: f[5]
                    .split('\x1f')
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect(),
                form_desc: f[6].to_owned(),
            };
            match exact.entry(f[0].to_owned()) {
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(info.clone());
                }
                std::collections::hash_map::Entry::Occupied(_) => {
                    more.entry(f[0].to_owned()).or_default().push(info.clone());
                }
            }
            let k = fold(f[0]);
            if k != f[0] {
                folded.entry(k).or_insert_with(|| info.clone());
            }
        }
        Self {
            exact,
            folded,
            more,
        }
    }

    /// The form as written, then with case and accents folded away.
    pub fn lookup(&self, word: &str) -> Option<&WordInfo> {
        self.exact
            .get(word)
            .or_else(|| self.folded.get(&fold(word)))
    }

    /// Every word the form can be, the commonest first. A conjugated or plural form carries only
    /// what form it is, so its part of speech and meanings come from its dictionary form.
    pub fn readings(&self, word: &str) -> Vec<WordInfo> {
        let mut found: Vec<WordInfo> = self.lookup(word).cloned().into_iter().collect();
        if let Some(rest) = self.more.get(word) {
            found.extend(rest.iter().cloned());
        }
        found.truncate(MAX_READINGS);
        for r in &mut found {
            if !r.senses.is_empty() {
                continue;
            }
            let base = self
                .exact
                .get(&r.lemma)
                .into_iter()
                .chain(self.more.get(&r.lemma).into_iter().flatten())
                .find(|b| b.lemma == r.lemma && !b.senses.is_empty());
            if let Some(b) = base {
                r.senses.clone_from(&b.senses);
                if r.pos.is_empty() {
                    r.pos.clone_from(&b.pos);
                }
            }
        }
        found
    }
}

static WORDS: std::sync::OnceLock<WordTable> = std::sync::OnceLock::new();

/// The word card's table, read into memory the first time something asks, never at start-up.
pub fn word_table() -> &'static WordTable {
    WORDS.get_or_init(|| {
        let mut text = String::new();
        match GzDecoder::new(WORDS_GZ).read_to_string(&mut text) {
            Ok(_) => WordTable::from_tsv(&text),
            Err(e) => {
                log::warn!("the bundled word table is unreadable: {e}");
                WordTable::from_tsv("")
            }
        }
    })
}
