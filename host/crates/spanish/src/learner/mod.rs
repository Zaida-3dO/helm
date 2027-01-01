//! The learner model: which words a person knows and how well, what they looked up, read and
//! wrote, the level that follows from it, and what a rendering should be pitched with.
//!
//! Everything is kept per person (a profile id) in side tables, so no chat row, message or
//! agent context ever holds any of it. The bundled word list is read into memory the first time
//! something needs it.

pub mod band;
pub mod import;
pub mod schema;
pub mod stats;
pub mod strength;
pub mod targets;
pub mod types;

use crate::lexicon::{self, Lexicon, UNKNOWN_RANK};
use crate::settings;
use helm_core::db::Database;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use strength::{apply, Cell, Kind, KNOWN, NEW_BELOW};
use types::{Analysis, Band, Glossed, Lang, Lemma, Snapshot, Source, Target, Token, View, Writing};

const DAY_MS: i64 = 86_400_000;
/// Lemmas crossing the known line since the last version bump that start a new version.
const CROSSINGS_PER_VERSION: i64 = 25;
/// The forms of grammar the writing check may report.
pub const GRAMMAR_FEATURES: [&str; 10] = [
    "present",
    "preterite",
    "imperfect",
    "future",
    "conditional",
    "perfect",
    "subjunctive",
    "imperative",
    "ir-a",
    "reflexive",
];

type R<T> = rusqlite::Result<T>;

pub struct Learner {
    pub(crate) db: Arc<Database>,
    lex: Mutex<Option<Arc<Lexicon>>>,
    pub(crate) rotation: targets::Rotation,
}

impl Learner {
    pub fn new(db: Arc<Database>) -> Self {
        Self {
            db,
            lex: Mutex::new(None),
            rotation: targets::Rotation::default(),
        }
    }

    /// The bundled word list, read on first use.
    pub fn lexicon(&self) -> Result<Arc<Lexicon>, String> {
        let mut g = self.lex.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(l) = g.as_ref() {
            return Ok(l.clone());
        }
        let l = Arc::new(Lexicon::load()?);
        *g = Some(l.clone());
        Ok(l)
    }

    /// The profile that is reading on this computer: the one the sidebar shows, else the home
    /// profile, else none (the empty id).
    pub fn viewer(&self, conn: &Connection) -> String {
        viewer_of(conn)
    }

    /// The profile of the hub person a phone frame names, else the home profile.
    pub fn person_profile(&self, conn: &Connection, hub_person: Option<&str>) -> String {
        hub_person
            .and_then(|p| {
                helm_profiles::store::profile_for_person(conn, p)
                    .ok()
                    .flatten()
            })
            .or_else(|| helm_profiles::store::home(conn).ok().flatten())
            .map(|p| p.id)
            .unwrap_or_default()
    }

    /// The dictionary form of a word.
    pub fn lemmatize(&self, word: &str) -> Lemma {
        match self.lexicon() {
            Ok(l) => l.lemmatize(word),
            Err(_) => Lemma {
                lemma: word.to_lowercase(),
                rank: UNKNOWN_RANK,
                band: Band::C1,
                found: false,
            },
        }
    }

    pub fn detect_language(&self, text: &str) -> Lang {
        self.lexicon()
            .map(|l| l.detect_language(text))
            .unwrap_or(Lang::English)
    }

    /// See [`Lexicon::meant_as_spanish`](crate::lexicon::Lexicon::meant_as_spanish).
    pub fn meant_as_spanish(&self, text: &str) -> bool {
        self.lexicon().is_ok_and(|l| l.meant_as_spanish(text))
    }

    /// A short English meaning of a dictionary form, from the bundled list.
    pub fn gloss(&self, lemma: &str) -> Option<String> {
        self.lexicon().ok().and_then(|l| l.gloss(lemma))
    }

    /// What to pitch a rendering with for this person now. It also moves the version on when the
    /// pitch has changed enough (a new band, new settings, 25 words crossing the known line).
    pub fn snapshot(&self, profile: &str, now: i64) -> Result<Snapshot, String> {
        let lex = self.lexicon()?;
        self.db
            .write(|tx| {
                ensure_lemma_table(tx, &lex)?;
                ensure_basics(tx, &lex, profile, now)?;
                let s = settings::load(tx, profile);
                let cells = load_cells(tx, profile)?;
                let info = band_info(tx, &lex, profile, &cells, &s, now)?;
                let version = refresh_profile(tx, profile, &s, info.band, now)?;
                let words = word_states(&lex, &cells, now);
                let known = targets::known_list(&words);
                let blocked = |l: &str| self.rotation.resting(profile, l, now);
                let mut chosen: Vec<Target> = targets::reinforce(&words, now, &blocked)
                    .into_iter()
                    .map(|l| Target {
                        gloss: lex.gloss(&l),
                        lemma: l,
                        new: false,
                    })
                    .collect();
                let cutoff = targets::introduce_cutoff(info.band);
                let candidates: Vec<targets::Candidate> = lex
                    .lemmas()
                    .iter()
                    .take_while(|l| l.rank <= cutoff)
                    .take(800)
                    .map(|l| targets::Candidate {
                        lemma: l.lemma.clone(),
                        gloss: lex.gloss(&l.lemma),
                        dialect: l.dialect,
                    })
                    .collect();
                let taken: Vec<String> = chosen.iter().map(|t| t.lemma.clone()).collect();
                let strength_of = |l: &str| cells.get(l).map(|c| c.current(now));
                for c in targets::introduce(&candidates, &strength_of, s.dialect, &taken, &blocked)
                {
                    chosen.push(Target {
                        lemma: c.lemma,
                        gloss: c.gloss,
                        new: true,
                    });
                }
                chosen.truncate(targets::MAX_TARGETS);
                Ok(Snapshot {
                    version,
                    band: info.band,
                    dialect: s.dialect,
                    known,
                    targets: chosen,
                    coverage: targets::coverage_of(s.strictness),
                    strictness: s.strictness,
                    grammar: info.band.grammar(),
                    next_grammar: info.band.next().grammar_added(),
                    band_words: info.band.words(),
                })
            })
            .map_err(|e: rusqlite::Error| e.to_string())
    }

    /// Remember which offered words a rendering used, so words that never show up rest for a
    /// while. `analysis` is the rendering's own.
    pub fn note_targets(&self, profile: &str, offered: &[Target], analysis: &Analysis, now: i64) {
        let used: Vec<String> = analysis.tokens.iter().map(|t| t.lemma.clone()).collect();
        let offered: Vec<String> = offered.iter().map(|t| t.lemma.clone()).collect();
        self.rotation.note(profile, &offered, &used, now);
    }

    /// Read a rendering against the person's current strengths. `context` names the dictionary
    /// form of the words the translator chose; it overrides the list for those words.
    pub fn analyse(
        &self,
        profile: &str,
        spanish: &str,
        english_source: &str,
        context: &[Glossed],
        now: i64,
    ) -> Result<Analysis, String> {
        let lex = self.lexicon()?;
        let cells = self
            .db
            .snapshot(|tx| load_cells(tx, profile))
            .map_err(|e: rusqlite::Error| e.to_string())?;
        Ok(analyse_text(
            &lex,
            &cells,
            spanish,
            english_source,
            context,
            now,
        ))
    }

    /// Record what the reader did with one message on screen. Answers how many words crossed
    /// the known line either way, which is when what the reader sees underlined changes.
    pub fn record_view(&self, profile: &str, view: &View, now: i64) -> Result<i64, String> {
        self.db
            .write(|tx| {
                let who = EventCtx {
                    chat_id: view.chat_id.as_deref(),
                    message_id: view.message_id,
                    source: view.source,
                };
                let mut crossings = 0;
                let hovered = unique(&view.hovered);
                for l in &hovered {
                    crossings += event(tx, profile, l, Kind::Hover, &who, now)?;
                }
                let mut spanned: HashSet<String> = HashSet::new();
                for span in &view.spans {
                    let span = unique(span);
                    let all = span.len() <= 3;
                    for l in span {
                        // A long selection only teaches the words that were weak.
                        if !all
                            && !view
                                .weak_at_view
                                .iter()
                                .any(|w| w.to_lowercase() == l.to_lowercase())
                        {
                            continue;
                        }
                        if spanned.insert(l.clone()) {
                            crossings += event(tx, profile, &l, Kind::Span, &who, now)?;
                        }
                    }
                }
                if view.seen {
                    for l in unique(&view.lemmas) {
                        if hovered.contains(&l) || spanned.contains(&l) {
                            continue;
                        }
                        crossings += event(tx, profile, &l, Kind::Shown, &who, now)?;
                    }
                }
                add_crossings(tx, profile, crossings, now)?;
                Ok(crossings)
            })
            .map_err(|e: rusqlite::Error| e.to_string())
    }

    /// Record what the reader wrote in Spanish in one message.
    pub fn record_writing(&self, profile: &str, w: &Writing, now: i64) -> Result<(), String> {
        self.db
            .write(|tx| {
                let who = EventCtx {
                    chat_id: w.chat_id.as_deref(),
                    message_id: w.message_id,
                    source: w.source,
                };
                let mut crossings = 0;
                for (list, kind) in [(&w.ok, Kind::ProducedOk), (&w.wrong, Kind::ProducedWrong)] {
                    for l in unique(list) {
                        if already_recorded(tx, profile, &l, kind, &who)? {
                            continue;
                        }
                        crossings += event(tx, profile, &l, kind, &who, now)?;
                    }
                }
                for f in w.grammar.iter().map(|f| f.trim().to_lowercase()) {
                    if GRAMMAR_FEATURES.contains(&f.as_str()) {
                        tx.execute(
                            "INSERT INTO es_grammar (profile_id, feature, ok, last_ok) VALUES (?1, ?2, 1, ?3)
                             ON CONFLICT(profile_id, feature) DO UPDATE SET ok = ok + 1, last_ok = excluded.last_ok",
                            params![profile, f, now],
                        )?;
                    }
                }
                if w.words > 0 {
                    tx.execute(
                        "INSERT INTO es_written (profile_id, at, words, sentences) VALUES (?1, ?2, ?3, ?4)",
                        params![profile, now, w.words, w.sentences.max(1)],
                    )?;
                }
                add_crossings(tx, profile, crossings, now)
            })
            .map_err(|e: rusqlite::Error| e.to_string())
    }

    /// The reader says they know a word, or do not.
    pub fn mark(
        &self,
        profile: &str,
        lemma: &str,
        known: bool,
        now: i64,
    ) -> Result<String, String> {
        let lex = self.lexicon()?;
        let typed = lemma.trim().to_lowercase();
        if typed.is_empty() || typed.chars().count() > 60 || typed.chars().any(char::is_control) {
            return Err("Give one word.".into());
        }
        self.db
            .write(|tx| {
                let lemma = if load_cell(tx, profile, &typed)?.is_some() {
                    typed.clone()
                } else {
                    lex.lemmatize(&typed).lemma
                };
                let who = EventCtx {
                    chat_id: None,
                    message_id: None,
                    source: Source::Desktop,
                };
                let kind = if known {
                    Kind::MarkedKnown
                } else {
                    Kind::MarkedUnknown
                };
                let crossings = event(tx, profile, &lemma, kind, &who, now)?;
                add_crossings(tx, profile, crossings, now)?;
                Ok(lemma)
            })
            .map_err(|e: rusqlite::Error| e.to_string())
    }
}

/// The profile that is reading on this computer: the one the sidebar shows, else the home
/// profile, else none (the empty id).
pub fn viewer_of(conn: &Connection) -> String {
    helm_profiles::store::active_id(conn)
        .or_else(|| {
            helm_profiles::store::home(conn)
                .ok()
                .flatten()
                .map(|p| p.id)
        })
        .unwrap_or_default()
}

/// Where an event happened.
pub(crate) struct EventCtx<'a> {
    pub chat_id: Option<&'a str>,
    pub message_id: Option<i64>,
    pub source: Source,
}

/// The distinct, lower-cased, non-empty words of a list, in order.
fn unique(words: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    words
        .iter()
        .map(|w| w.trim().to_lowercase())
        .filter(|w| !w.is_empty() && seen.insert(w.clone()))
        .collect()
}

// ---- Rows ----

pub(crate) fn load_cell(conn: &Connection, profile: &str, lemma: &str) -> R<Option<Cell>> {
    conn.query_row(
        "SELECT strength, half_life, updated_at, last_seen, last_lookup, known_since, seen,
                looked_up, produced, produced_wrong, source
         FROM es_strength WHERE profile_id = ?1 AND lemma = ?2",
        params![profile, lemma],
        cell_of_row,
    )
    .optional()
}

fn cell_of_row(r: &rusqlite::Row<'_>) -> R<Cell> {
    Ok(Cell {
        s: r.get(0)?,
        h: r.get(1)?,
        updated_at: r.get(2)?,
        last_seen: r.get(3)?,
        last_lookup: r.get(4)?,
        known_since: r.get(5)?,
        seen: r.get(6)?,
        looked_up: r.get(7)?,
        produced: r.get(8)?,
        produced_wrong: r.get(9)?,
        source: r.get(10)?,
    })
}

/// Every word the person has a row for.
pub(crate) fn load_cells(conn: &Connection, profile: &str) -> R<HashMap<String, Cell>> {
    let mut st = conn.prepare(
        "SELECT lemma, strength, half_life, updated_at, last_seen, last_lookup, known_since, seen,
                looked_up, produced, produced_wrong, source
         FROM es_strength WHERE profile_id = ?1",
    )?;
    let rows = st.query_map([profile], |r| {
        let lemma: String = r.get(0)?;
        Ok((
            lemma,
            Cell {
                s: r.get(1)?,
                h: r.get(2)?,
                updated_at: r.get(3)?,
                last_seen: r.get(4)?,
                last_lookup: r.get(5)?,
                known_since: r.get(6)?,
                seen: r.get(7)?,
                looked_up: r.get(8)?,
                produced: r.get(9)?,
                produced_wrong: r.get(10)?,
                source: r.get(11)?,
            },
        ))
    })?;
    rows.collect()
}

pub(crate) fn save_cell(tx: &Transaction<'_>, profile: &str, lemma: &str, c: &Cell) -> R<()> {
    tx.execute(
        "INSERT INTO es_strength (profile_id, lemma, strength, half_life, updated_at, last_seen,
                                  last_lookup, known_since, seen, looked_up, produced,
                                  produced_wrong, source)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(profile_id, lemma) DO UPDATE SET
             strength = excluded.strength, half_life = excluded.half_life,
             updated_at = excluded.updated_at, last_seen = excluded.last_seen,
             last_lookup = excluded.last_lookup, known_since = excluded.known_since,
             seen = excluded.seen, looked_up = excluded.looked_up, produced = excluded.produced,
             produced_wrong = excluded.produced_wrong, source = excluded.source",
        params![
            profile,
            lemma,
            c.s,
            c.h,
            c.updated_at,
            c.last_seen,
            c.last_lookup,
            c.known_since,
            c.seen,
            c.looked_up,
            c.produced,
            c.produced_wrong,
            c.source
        ],
    )?;
    Ok(())
}

/// Apply one event to a word, save it and log it. Answers how many times the word crossed the
/// known line (0 or 1).
pub(crate) fn event(
    tx: &Transaction<'_>,
    profile: &str,
    lemma: &str,
    kind: Kind,
    who: &EventCtx<'_>,
    now: i64,
) -> R<i64> {
    let prev = load_cell(tx, profile, lemma)?;
    let applied = apply(prev.as_ref(), kind, now);
    if !applied.changed {
        return Ok(0);
    }
    save_cell(tx, profile, lemma, &applied.cell)?;
    tx.execute(
        "INSERT INTO es_event (profile_id, at, lemma, kind, chat_id, message_id, source)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            profile,
            now,
            lemma,
            kind.event(),
            who.chat_id,
            who.message_id,
            who.source.as_str()
        ],
    )?;
    Ok(i64::from(applied.crossed))
}

/// Whether this word was already scored for this message (a message is scored once).
fn already_recorded(
    tx: &Transaction<'_>,
    profile: &str,
    lemma: &str,
    kind: Kind,
    who: &EventCtx<'_>,
) -> R<bool> {
    let (Some(chat), Some(msg)) = (who.chat_id, who.message_id) else {
        return Ok(false);
    };
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM es_event WHERE profile_id = ?1 AND lemma = ?2 AND kind = ?3
                       AND chat_id = ?4 AND message_id = ?5)",
        params![profile, lemma, kind.event(), chat, msg],
        |r| r.get(0),
    )
}

fn add_crossings(tx: &Transaction<'_>, profile: &str, n: i64, now: i64) -> R<()> {
    if n == 0 {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO es_profile (profile_id, crossed_since_bump, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(profile_id) DO UPDATE SET crossed_since_bump = crossed_since_bump + ?2",
        params![profile, n, now],
    )?;
    Ok(())
}

// ---- The word list, in the database ----

/// Copy the bundled list into `es_lemma` when the stored copy is not the bundled one.
pub(crate) fn ensure_lemma_table(tx: &Transaction<'_>, lex: &Lexicon) -> R<()> {
    let stored: Option<String> = tx
        .query_row(
            "SELECT value FROM es_meta WHERE key = 'lexicon_version'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if stored.as_deref() == Some(lex.version()) {
        return Ok(());
    }
    tx.execute("DELETE FROM es_lemma", [])?;
    {
        let mut st = tx.prepare(
            "INSERT OR REPLACE INTO es_lemma (lemma, rank, band, gloss, dialect, variant_of)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for l in lex.lemmas() {
            st.execute(params![
                l.lemma,
                l.rank,
                lexicon::band_of_rank(l.rank).as_str(),
                l.gloss,
                l.dialect.map(|d| d.as_str()),
                l.variant_of
            ])?;
        }
    }
    tx.execute(
        "INSERT INTO es_meta (key, value) VALUES ('lexicon_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [lex.version()],
    )?;
    Ok(())
}

/// A person who has never had the starter words gets them once.
fn ensure_basics(tx: &Transaction<'_>, lex: &Lexicon, profile: &str, now: i64) -> R<()> {
    let key = format!("basics:{profile}");
    let done: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM es_meta WHERE key = ?1)",
        [&key],
        |r| r.get(0),
    )?;
    if done {
        return Ok(());
    }
    import::import_words(
        tx,
        lex,
        profile,
        &lexicon::basics().join("\n"),
        Kind::Basics,
        now,
    )?;
    tx.execute("INSERT INTO es_meta (key, value) VALUES (?1, '1')", [&key])?;
    Ok(())
}

// ---- Level and version ----

pub(crate) struct BandInfo {
    pub band: Band,
    /// Known words among the 5,000 most common.
    pub known_common: u32,
    /// Forms of grammar the reader writes correctly (the present counts once any list is imported).
    pub features: Vec<String>,
}

pub(crate) fn band_info(
    conn: &Connection,
    lex: &Lexicon,
    profile: &str,
    cells: &HashMap<String, Cell>,
    s: &types::EsSettings,
    now: i64,
) -> R<BandInfo> {
    let known_common = cells
        .iter()
        .filter(|(l, c)| c.current(now) >= KNOWN && lex.info(l).is_some_and(|i| i.rank <= 5_000))
        .count() as u32;
    let since = now - 30 * DAY_MS;
    let mut features: Vec<String> = {
        let mut st = conn.prepare(
            "SELECT feature FROM es_grammar
             WHERE profile_id = ?1 AND ok >= 3 AND last_ok >= ?2 ORDER BY feature",
        )?;
        let rows = st.query_map(params![profile, since], |r| r.get::<_, String>(0))?;
        rows.collect::<R<Vec<_>>>()?
    };
    let imported = cells
        .values()
        .any(|c| c.source == "seed" || c.source == "basics");
    if imported && !features.iter().any(|f| f == "present") {
        features.insert(0, "present".into());
    }
    let (words, sentences): (i64, i64) = conn.query_row(
        "SELECT COALESCE(SUM(words), 0), COALESCE(SUM(sentences), 0) FROM es_written
         WHERE profile_id = ?1 AND at >= ?2",
        params![profile, since],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let evidence = band::GrammarEvidence {
        features: features.clone(),
        words_per_sentence: if sentences > 0 {
            words as f32 / sentences as f32
        } else {
            0.0
        },
    };
    let band = band::pick(
        band::vocab_band(known_common),
        band::grammar_band(&evidence),
        s.level,
    );
    Ok(BandInfo {
        band,
        known_common,
        features,
    })
}

/// Make sure the person has a version row, and start a new version when the pitch changed: the
/// band moved, the level settings changed or enough words crossed the known line.
fn refresh_profile(
    tx: &Transaction<'_>,
    profile: &str,
    s: &types::EsSettings,
    band: Band,
    now: i64,
) -> R<i64> {
    let sig = format!(
        "{}|{}|{}",
        s.dialect.as_str(),
        s.strictness.as_str(),
        s.level.as_str()
    );
    let stored: Option<(i64, String, i64, Option<String>)> = tx
        .query_row(
            "SELECT version, band, crossed_since_bump, settings_sig FROM es_profile WHERE profile_id = ?1",
            [profile],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((version, was_band, crossed, was_sig)) = stored else {
        tx.execute(
            "INSERT INTO es_profile (profile_id, version, band, crossed_since_bump, settings_sig, updated_at)
             VALUES (?1, 1, ?2, 0, ?3, ?4)",
            params![profile, band.as_str(), sig, now],
        )?;
        return Ok(1);
    };
    let changed = was_band != band.as_str()
        || was_sig.as_deref().is_some_and(|w| w != sig)
        || crossed >= CROSSINGS_PER_VERSION;
    if !changed && was_sig.is_some() {
        return Ok(version);
    }
    // A row made by a word-only event has no settings yet: fill it in without a new version.
    let next = if changed && was_sig.is_some() {
        version + 1
    } else {
        version
    };
    tx.execute(
        "UPDATE es_profile SET version = ?2, band = ?3, crossed_since_bump = ?4, settings_sig = ?5,
                updated_at = ?6 WHERE profile_id = ?1",
        params![
            profile,
            next,
            band.as_str(),
            if next != version || was_sig.is_none() {
                0
            } else {
                crossed
            },
            sig,
            now
        ],
    )?;
    Ok(next)
}

fn word_states(lex: &Lexicon, cells: &HashMap<String, Cell>, now: i64) -> Vec<targets::WordState> {
    cells
        .iter()
        .map(|(lemma, c)| targets::WordState {
            lemma: lemma.clone(),
            rank: lex.info(lemma).map_or(UNKNOWN_RANK, |i| i.rank),
            strength: c.current(now),
            seen: c.seen,
            last_lookup: c.last_lookup,
        })
        .collect()
}

// ---- Reading a rendering ----

fn strength_u8(s: f64) -> u8 {
    s.round().clamp(0.0, 100.0) as u8
}

/// The words of a rendering against what the person knows now.
pub(crate) fn analyse_text(
    lex: &Lexicon,
    cells: &HashMap<String, Cell>,
    spanish: &str,
    english_source: &str,
    context: &[Glossed],
    now: i64,
) -> Analysis {
    let in_english: HashSet<String> = lexicon::tokenize(english_source)
        .iter()
        .map(|t| t.text.to_lowercase())
        .collect();
    // The translator's own reading of a word: matched on the exact form, and on the form with
    // accents folded only for a word the list does not know as written, so a hint for `está`
    // never re-reads `esta`.
    let named: HashMap<String, &Glossed> = context
        .iter()
        .map(|g| (g.surface.trim().to_lowercase(), g))
        .collect();
    let named_folded: HashMap<String, &Glossed> = context
        .iter()
        .map(|g| (lexicon::fold(g.surface.trim()), g))
        .collect();
    let toks = lexicon::tokenize(spanish);
    let mut tokens = Vec::with_capacity(toks.len());
    let mut prev_end: Option<usize> = None;
    let mut new_lemmas: Vec<String> = Vec::new();
    let (mut counted, mut known) = (0usize, 0usize);
    for t in &toks {
        let key = t.text.to_lowercase();
        let initial = match prev_end {
            None => true,
            Some(end) => spanish[end..t.start]
                .chars()
                .any(|c| matches!(c, '.' | '!' | '?' | '¿' | '¡' | '\n' | ':')),
        };
        prev_end = Some(t.end);
        let hint = named.get(&key).or_else(|| {
            (!lex.knows_exact(t.text))
                .then(|| named_folded.get(&lexicon::fold(t.text)))
                .flatten()
        });
        let lemma = match hint {
            Some(g) if !g.lemma.trim().is_empty() => g.lemma.trim().to_lowercase(),
            _ => lex.lemmatize(t.text).lemma,
        };
        let capitalised = t.text.chars().next().is_some_and(char::is_uppercase);
        let is_name = capitalised && !initial && !lex.knows(t.text);
        let kept = in_english.contains(&t.text.to_lowercase());
        let is_counted = !is_name && !kept;
        let s = cells.get(&lemma).map_or(0.0, |c| c.current(now));
        let weak = is_counted && s < KNOWN;
        let new = is_counted && s < NEW_BELOW;
        let gloss = hint
            .and_then(|g| g.gloss.clone())
            .filter(|g| !g.trim().is_empty())
            .or_else(|| lex.gloss(&lemma));
        // The other dialect's word stays a fact of the row (the Progress page reads it), but it is
        // never added to the gloss: the hover card shows one meaning, the reader's dialect's.
        let variant = lex.variant(&lemma).map(|(other, _)| other.to_owned());
        if is_counted {
            counted += 1;
            if s >= KNOWN {
                known += 1;
            } else if new && !new_lemmas.contains(&lemma) {
                new_lemmas.push(lemma.clone());
            }
        }
        tokens.push(Token {
            surface: t.text.to_owned(),
            key,
            lemma,
            strength: strength_u8(s),
            weak,
            new,
            counted: is_counted,
            gloss,
            variant,
        });
    }
    Analysis {
        known_share: if counted == 0 {
            1.0
        } else {
            known as f32 / counted as f32
        },
        tokens,
        new_lemmas,
        counted,
    }
}
