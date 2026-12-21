//! Words the reader already knows: a list pasted in, a words file found among the person's own
//! files, and the bundled starter words.
//!
//! A list is read leniently: one entry per line, the Spanish before the first tab (or dash, or
//! comma), any English after it ignored. Every word is reduced to its dictionary form.

use super::strength::{apply, Kind};
use super::types::{EsImportCandidate, EsImportResult, Source};
use super::{add_crossings, load_cell, save_cell, EventCtx, Learner};
use crate::lexicon::{self, Lexicon};
use rusqlite::{params, Transaction};
use std::path::Path;

/// The file name a words list is found under.
pub const WORDS_FILE: &str = "known-words.txt";
const MAX_UNKNOWN_LISTED: usize = 20;

/// The Spanish words of a pasted list, in order, each once.
pub fn parse_list(text: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let spanish = match line.split_once('\t') {
            Some((s, _)) => s,
            None => line
                .split([';', '=', ','])
                .next()
                .and_then(|s| s.split(" - ").next())
                .and_then(|s| s.split(" – ").next())
                .and_then(|s| s.split(" — ").next())
                .unwrap_or(line),
        };
        // A note in brackets is not a word.
        let spanish = match spanish.find(['(', '[']) {
            Some(i) => &spanish[..i],
            None => spanish,
        };
        for t in lexicon::tokenize(spanish) {
            let w = t.text.to_lowercase();
            if seen.insert(w.clone()) {
                out.push(w);
            }
        }
    }
    out
}

/// Add the words of `text` as new rows of the given kind; a word already there is left alone.
pub(crate) fn import_words(
    tx: &Transaction<'_>,
    lex: &Lexicon,
    profile: &str,
    text: &str,
    kind: Kind,
    now: i64,
) -> rusqlite::Result<EsImportResult> {
    let who = EventCtx {
        chat_id: None,
        message_id: None,
        source: Source::Desktop,
    };
    let mut result = EsImportResult::default();
    let mut done = std::collections::HashSet::new();
    let mut crossings = 0;
    for word in parse_list(text) {
        let l = lex.lemmatize(&word);
        let lemma = l.lemma;
        if !done.insert(lemma.clone()) {
            continue;
        }
        if !l.found && result.unknown.len() < MAX_UNKNOWN_LISTED {
            result.unknown.push(word);
        }
        let prev = load_cell(tx, profile, &lemma)?;
        let applied = apply(prev.as_ref(), kind, now);
        if !applied.changed {
            result.already += 1;
            continue;
        }
        save_cell(tx, profile, &lemma, &applied.cell)?;
        tx.execute(
            "INSERT INTO es_event (profile_id, at, lemma, kind, chat_id, message_id, source)
             VALUES (?1, ?2, ?3, 'seed', NULL, NULL, ?4)",
            params![profile, now, lemma, who.source.as_str()],
        )?;
        crossings += i64::from(applied.crossed);
        result.added += 1;
    }
    add_crossings(tx, profile, crossings, now)?;
    Ok(result)
}

impl Learner {
    /// Import a list of words the reader says they know.
    pub fn import_text(
        &self,
        profile: &str,
        text: &str,
        now: i64,
    ) -> Result<EsImportResult, String> {
        let lex = self.lexicon()?;
        self.db
            .write(|tx| {
                super::ensure_lemma_table(tx, &lex)?;
                import_words(tx, &lex, profile, text, Kind::Seed, now)
            })
            .map_err(|e: rusqlite::Error| e.to_string())
    }

    /// Import the bundled starter words.
    pub fn import_basics(&self, profile: &str, now: i64) -> Result<EsImportResult, String> {
        let lex = self.lexicon()?;
        self.db
            .write(|tx| {
                super::ensure_lemma_table(tx, &lex)?;
                import_words(
                    tx,
                    &lex,
                    profile,
                    &lexicon::basics().join("\n"),
                    Kind::Basics,
                    now,
                )
            })
            .map_err(|e: rusqlite::Error| e.to_string())
    }
}

/// A profile id as it may name a folder: letters, digits, `-` and `_`.
fn valid_folder_name(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// The words files among the person's own skill folders:
/// `<profile folder>/knowledge/people/<person>/skills/*/known-words.txt`.
pub fn candidates(profile_dir: &Path, person: &str) -> Vec<EsImportCandidate> {
    if !valid_folder_name(person) {
        return Vec::new();
    }
    let skills = profile_dir
        .join("knowledge")
        .join("people")
        .join(person)
        .join("skills");
    let Ok(rd) = std::fs::read_dir(&skills) else {
        return Vec::new();
    };
    let mut out: Vec<EsImportCandidate> = rd
        .flatten()
        .filter_map(|e| {
            let file = e.path().join(WORDS_FILE);
            let meta = std::fs::symlink_metadata(&file).ok()?;
            if !meta.is_file() {
                return None;
            }
            let text = read_words_file(&file).ok()?;
            let lines = text
                .lines()
                .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
                .count() as u32;
            Some(EsImportCandidate {
                path: file.to_string_lossy().into_owned(),
                label: e.file_name().to_string_lossy().into_owned(),
                lines,
            })
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Read a words file (at most 2 MiB).
pub fn read_words_file(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > 2 * 1024 * 1024 {
        return Err("That file is too large to be a word list.".into());
    }
    std::fs::read_to_string(path).map_err(|e| e.to_string())
}
