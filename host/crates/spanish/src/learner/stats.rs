//! What the Progress page reads: the level and why, how strong the words are, what was learned
//! this week, what was looked up most, and the list of words the reader knows.

use super::strength::{Cell, KNOWN};
use super::types::{EsActive, EsBucket, EsLookupRow, EsStats, EsWeek, EsWordRow, EsWordsPage};
use super::{band, band_info, load_cells, Learner};
use crate::lexicon::{fold, Lexicon};
use crate::settings;
use rusqlite::params;
use std::collections::HashMap;

const DAY_MS: i64 = 86_400_000;
const TOP_LOOKUPS: usize = 20;

fn strength_u8(s: f64) -> u8 {
    s.round().clamp(0.0, 100.0) as u8
}

fn word_row(lex: &Lexicon, lemma: &str, c: &Cell, now: i64) -> EsWordRow {
    EsWordRow {
        lemma: lemma.to_owned(),
        gloss: lex.gloss(lemma),
        strength: strength_u8(c.current(now)),
        source: c.source.clone(),
        known_since: c.known_since,
        lookups: c.looked_up.max(0) as u32,
    }
}

/// The strength ranges the Progress page counts words in.
const BUCKETS: [(u8, u8); 5] = [(0, 19), (20, 39), (40, 59), (60, 79), (80, 100)];

/// Count words into the five strength ranges.
pub fn buckets(strengths: impl Iterator<Item = f64>) -> Vec<EsBucket> {
    let mut counts = [0u32; 5];
    for s in strengths {
        let s = strength_u8(s);
        let i = BUCKETS.iter().position(|(_, to)| s <= *to).unwrap_or(4);
        counts[i] += 1;
    }
    BUCKETS
        .iter()
        .zip(counts)
        .map(|((from, to), count)| EsBucket {
            from: *from,
            to: *to,
            count,
        })
        .collect()
}

impl Learner {
    /// Everything the Progress page shows. `active` is whether the layer is on now (the caller
    /// works it out, since it depends on the zone).
    pub fn stats(&self, profile: &str, active: EsActive, now: i64) -> Result<EsStats, String> {
        let lex = self.lexicon()?;
        self.db
            .snapshot(|tx| {
                let s = settings::load(tx, profile);
                let cells = load_cells(tx, profile)?;
                let info = band_info(tx, &lex, profile, &cells, &s, now)?;
                let week_start = now - 7 * DAY_MS;
                let known_words = cells
                    .values()
                    .filter(|c| c.current(now) >= KNOWN)
                    .count() as u32;
                let mut learned: Vec<(&String, &Cell)> = cells
                    .iter()
                    .filter(|(_, c)| {
                        c.known_since.is_some_and(|t| t >= week_start) && c.current(now) >= KNOWN
                    })
                    .collect();
                learned.sort_by(|a, b| {
                    b.1.known_since
                        .cmp(&a.1.known_since)
                        .then_with(|| a.0.cmp(b.0))
                });
                let lookups: u32 = tx.query_row(
                    "SELECT COUNT(*) FROM es_event WHERE profile_id = ?1 AND at >= ?2
                     AND kind IN ('hover', 'span')",
                    params![profile, week_start],
                    |r| r.get(0),
                )?;
                let words_written: i64 = tx.query_row(
                    "SELECT COALESCE(SUM(words), 0) FROM es_written WHERE profile_id = ?1 AND at >= ?2",
                    params![profile, week_start],
                    |r| r.get(0),
                )?;
                let messages: u32 = tx.query_row(
                    "SELECT COUNT(DISTINCT chat_id || '/' || message_id) FROM es_event
                     WHERE profile_id = ?1 AND at >= ?2 AND kind = 'shown' AND chat_id IS NOT NULL
                       AND message_id IS NOT NULL",
                    params![profile, week_start],
                    |r| r.get(0),
                )?;
                let top: Vec<(String, u32)> = {
                    let mut st = tx.prepare(
                        "SELECT lemma, COUNT(*) AS n FROM es_event
                         WHERE profile_id = ?1 AND at >= ?2 AND kind IN ('hover', 'span')
                         GROUP BY lemma ORDER BY n DESC, lemma LIMIT ?3",
                    )?;
                    let rows = st.query_map(
                        params![profile, now - 30 * DAY_MS, TOP_LOOKUPS as i64],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)),
                    )?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                Ok(EsStats {
                    band: info.band,
                    reason: band::reason(info.band, s.level, info.known_common, &info.features),
                    known_words,
                    tenses: info.features.clone(),
                    active,
                    buckets: buckets(cells.values().map(|c| c.current(now))),
                    week: EsWeek {
                        learned: learned
                            .iter()
                            .take(60)
                            .map(|(l, c)| word_row(&lex, l, c, now))
                            .collect(),
                        lookups,
                        words_written: words_written.max(0) as u32,
                        messages,
                    },
                    most_looked_up: top
                        .into_iter()
                        .map(|(lemma, count)| EsLookupRow {
                            gloss: lex.gloss(&lemma),
                            strength: cells
                                .get(&lemma)
                                .map_or(0, |c| strength_u8(c.current(now))),
                            lemma,
                            count,
                        })
                        .collect(),
                    starter_words: cells
                        .values()
                        .filter(|c| c.source == "seed" || c.source == "basics")
                        .count() as u32,
                })
            })
            .map_err(|e: rusqlite::Error| e.to_string())
    }

    /// The words the reader knows, a page at a time. `filter` is `all`, `starter` (imported) or
    /// `learned` (met here or marked); `query` matches the word or its meaning, ignoring accents.
    pub fn words(
        &self,
        profile: &str,
        filter: &str,
        query: &str,
        limit: usize,
        offset: usize,
        now: i64,
    ) -> Result<EsWordsPage, String> {
        let lex = self.lexicon()?;
        let cells: HashMap<String, Cell> = self
            .db
            .snapshot(|tx| load_cells(tx, profile))
            .map_err(|e: rusqlite::Error| e.to_string())?;
        let q = fold(query.trim());
        let mut rows: Vec<(String, EsWordRow)> = cells
            .iter()
            .filter(|(_, c)| c.current(now) >= KNOWN)
            .filter(|(_, c)| match filter {
                "starter" => c.source == "seed" || c.source == "basics",
                "learned" => c.source == "met" || c.source == "marked",
                _ => true,
            })
            .map(|(l, c)| (fold(l), word_row(&lex, l, c, now)))
            .filter(|(key, row)| {
                q.is_empty()
                    || key.contains(&q)
                    || row.gloss.as_deref().is_some_and(|g| fold(g).contains(&q))
            })
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.lemma.cmp(&b.1.lemma)));
        let total = rows.len() as u32;
        Ok(EsWordsPage {
            rows: rows
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(_, r)| r)
                .collect(),
            total,
        })
    }
}
