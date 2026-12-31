//! The lesson part's pure rules: the grammar guide, the parts (chips) a selection splits into, the
//! blocks a section is made of, and the checks a section passes before it is shown. No model and no
//! database here: the service feeds it the model's answers, and it answers what may be drawn.
//!
//! The checks are strict on purpose — a wrong lesson is worse than none: a table form that is not
//! in the bundled word list, an example that never uses the phrase, or a block of a shape nobody
//! wrote is dropped. A section is asked again only when something is wrong that dropping cannot
//! mend ([`SectionCheck::needs_another`]); length never is, it is trimmed here.

use super::types::{
    EsLessonBlock, EsLessonExample, EsLessonForm, EsLessonMatch, EsLessonPart, EsLessonPartKind,
    EsLessonPiece, EsLessonRoleNode,
};
use crate::lexicon::{fold, tokenize, word_table};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

/// The bundled grammar guide: written and checked by hand, a few lines per topic, picked by the
/// simple matching below so the model does not have to guess.
pub const GUIDE: &str = include_str!("../../data/es-grammar.md");

/// The extra guidance beside the built-in guide: the file in the reader's profile folder that an
/// agent may change without a release, with its own `version:` line.
pub const GUIDANCE_FILE: &str = "spanish-lesson-guidance.md";

/// The pictures a `scene` block may use, and no others: no AI-made pictures, the language model
/// never gives up the graphics card to one.
pub const SCENE_ICONS: [&str; 20] = [
    "🏠", "🚗", "🌬", "☀", "🌧", "👤", "👥", "🔑", "📄", "💬", "🙏", "⚠", "❌", "✅", "⏰", "💰",
    "🍽", "📱", "✈", "🛒",
];

/// The most parts (chips) a lesson explains: the sections worth explaining, no more.
pub const MAX_PARTS: usize = 6;
/// The longest a selection may be for a lesson, and the longest a sentence may be.
pub const MAX_SELECTION_CHARS: usize = 2_000;
/// The words one section may hold when the selection is a single word or phrase: the whole lesson.
pub const SECTION_MAX_WORDS_ONE: usize = 170;
/// The words one section may hold when the selection is several parts: about 60, with room.
pub const SECTION_MAX_WORDS_MORE: usize = 110;
/// The longest a part's text may be.
pub const MAX_PART_CHARS: usize = 80;
/// A selection of up to this many words is one part.
const LONE_PART_WORDS: usize = 4;
/// Joining words every beginner knows: not worth a section of their own.
const JOINING_WORDS: [&str; 7] = ["y", "e", "o", "u", "ni", "pero", "porque"];
/// From this many words on, an example need carry only half of a part's content words.
const LONG_PHRASE_WORDS: usize = 3;
/// Small Spanish words that never belong in an English sentence unless it quotes them.
const SLIPPED_WORDS: [&str; 8] = [
    "sin", "pero", "porque", "sino", "también", "aunque", "entonces", "además",
];

/// The parts of the guide and what picks each, in the order the matching tries them: the ones a
/// single telling word picks come first, so an article or a verb ending cannot crowd them out.
const TOPICS: [(&str, &[&str]); 13] = [
    (
        "se",
        &[
            "se",
            "me he olvidado",
            "me olvido",
            "olvidarme",
            "darme cuenta",
            "darse cuenta",
            "darte cuenta",
            "doy cuenta",
            "da cuenta",
        ],
    ),
    (
        "gustar-type verbs",
        &[
            "gusta", "gustan", "gustó", "gustar", "gustado", "encanta", "encantan", "encantó",
            "encantar", "molesta", "molestan", "importa", "importan", "duele", "duelen", "doler",
        ],
    ),
    ("hace with time and weather", &["hace", "hacen"]),
    (
        "how long with llevar",
        &["llevo", "llevas", "lleva", "llevamos", "llevan", "llevaba"],
    ),
    (
        "tener phrases",
        &[
            "tengo", "tienes", "tiene", "tenemos", "tienen", "tenía", "tenían", "tener", "tenga",
            "tuviera", "tuviese", "hubo que", "hay que", "tuve",
        ],
    ),
    (
        "subjunctive triggers",
        &[
            "ojalá",
            "antes de que",
            "para que",
            "a menos que",
            "sin que",
            "espero que",
            "quiero que",
            "necesito que",
            "importante que",
            "recomiendo",
            "dudo",
            "duda",
            "deseo",
            "cuando",
        ],
    ),
    ("por and para", &["por", "para", "porque"]),
    (
        "false friends",
        &[
            "éxito",
            "librería",
            "actual",
            "actualmente",
            "sensato",
            "sensible",
            "simpático",
            "embargo",
            "rato",
        ],
    ),
    (
        "ser and estar",
        &[
            "ser",
            "soy",
            "eres",
            "es",
            "somos",
            "son",
            "fui",
            "fue",
            "fuimos",
            "fueron",
            "estoy",
            "estás",
            "está",
            "estamos",
            "estáis",
            "están",
            "estuve",
            "estuvo",
            "estaba",
            "estabas",
            "estado",
            "esté",
            "estés",
            "estén",
            "estaría",
            "estuviera",
            "listo",
            "lista",
        ],
    ),
    (
        "past tenses",
        &[
            "ó", "ía", "íamos", "ían", "aba", "abas", "ábamos", "aban", "ara", "aras", "iera",
            "ieron", "eron",
        ],
    ),
    (
        "object pronouns and their order",
        &["me", "te", "lo", "le", "les", "nos", "os"],
    ),
    (
        "the personal \"a\"",
        &["a él", "a ella", "a usted", "a mi", "a tu", "a su"],
    ),
    (
        "agreement",
        &[
            "unos", "unas", "mucho", "muchos", "muchas", "todo", "todos", "toda", "todas",
            "buenos", "buenas", "grandes",
        ],
    ),
];

/// The version of the bundled guide: the `version:` line of the file, else "0".
pub fn guide_version() -> String {
    GUIDE
        .lines()
        .find_map(|l| l.strip_prefix("version:"))
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "0".into())
}

/// The topics of the guide that match a selection and its sentence, by simple keyword matching;
/// at most three, in the guide's own order.
pub fn guide_topics(selection: &str, sentence: Option<&str>) -> Vec<&'static str> {
    let text = format!("{selection} {}", sentence.unwrap_or(""));
    // The words as written (lower case, accents kept) and folded (accents and case away).
    let raw: Vec<String> = tokenize(&text)
        .iter()
        .map(|t| t.text.to_lowercase())
        .collect();
    let folded: Vec<String> = raw.iter().map(|w| fold(w)).collect();
    let joined = format!(" {} ", folded.join(" "));
    let mut out: Vec<&'static str> = Vec::new();
    for (topic, triggers) in TOPICS {
        let endings = topic == "past tenses";
        let hit = triggers.iter().any(|t| {
            if endings {
                // An ending, with the accent as written: any word that ends with it (habló,
                // comían, hablábamos…).
                raw.iter().any(|w| w.ends_with(*t))
            } else {
                // Both sides folded, so a trigger written with its accent still matches.
                joined.contains(&format!(" {} ", fold(t)))
            }
        });
        if hit {
            out.push(topic);
            if out.len() >= 3 {
                break;
            }
        }
    }
    out
}

/// The guide entries for one part: picked by the part's own words, and by its sentence only when
/// the part alone matches nothing, so a neighbour's words do not crowd out its own.
pub fn guide_for(part: &str, sentence: Option<&str>) -> String {
    let mut topics = guide_topics(part, None);
    if topics.is_empty() {
        topics = guide_topics(part, sentence);
    }
    // A verb picked out of "se le olvidó" is still that construction: the "se" just before it
    // decides what the lesson says.
    let before = sentence.and_then(|s| fold(s).split(&fold(part)).next().map(str::to_owned));
    let led_by_se = before.is_some_and(|b| b.split_whitespace().rev().take(2).any(|w| w == "se"));
    if led_by_se && !topics.contains(&"se") {
        topics.insert(0, "se");
        topics.truncate(3);
    }
    guide_entries(&topics)
}

/// The guide's entries for these topics, as the text the model reads: the topic's heading and its
/// lines, nothing else.
pub fn guide_entries(topics: &[&str]) -> String {
    let mut out = String::new();
    for topic in topics {
        if let Some(section) = guide_section(topic) {
            out.push_str(&section);
            out.push('\n');
        }
    }
    out.trim().to_owned()
}

/// One topic's section of the guide: from its `## ` heading to the next one.
fn guide_section(topic: &str) -> Option<String> {
    let mut out: Vec<&str> = Vec::new();
    let mut collecting = false;
    for l in GUIDE.lines() {
        if let Some(rest) = l.strip_prefix("## ") {
            if collecting {
                break;
            }
            if rest.trim() == topic {
                collecting = true;
                out.push(l);
            }
            continue;
        }
        if collecting {
            out.push(l);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out.join("\n"))
    }
}

/// The extra guidance beside the built-in guide: a file the reader's agents may change without a
/// release, with its own `version:` line. `None` when there is no file. Returns (text, version).
pub fn extra_guidance(dir: &Path) -> Option<(String, String)> {
    let text = std::fs::read_to_string(dir.join(GUIDANCE_FILE)).ok()?;
    let version = text
        .lines()
        .find_map(|l| l.strip_prefix("version:"))
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "0".into());
    Some((text, version))
}

/// The version a lesson was made with: the bundled guide's, plus the extra guidance's when there
/// is one.
pub fn guide_version_with(extra: Option<&str>) -> String {
    match extra {
        Some(v) => format!("{}+{}", guide_version(), v),
        None => guide_version(),
    }
}

// ---- The parts (chips) ----

/// The model's answer for the parts (the helper's JSON): the parts that pass the checks, in
/// order. A part must be written as it appears in the selection; a selection that is a single word
/// is its own part. `None` when nothing is left.
pub fn parse_parts(answer: &Value, selection: &str) -> Option<Vec<EsLessonPart>> {
    let sel = selection.trim();
    // A single word is its own part: no splitting, no chips.
    if tokenize(sel).len() == 1 {
        return Some(vec![EsLessonPart {
            text: sel.to_owned(),
            kind: EsLessonPartKind::Word,
        }]);
    }
    let list = answer.get("parts")?.as_array()?;
    let sel_folded = fold_of(sel);
    let mut out: Vec<EsLessonPart> = Vec::new();
    for p in list {
        let text = p.get("text").and_then(Value::as_str)?.trim();
        if text.is_empty() || text.chars().count() > MAX_PART_CHARS {
            continue;
        }
        if !sel_folded.contains(&fold_of(text)) {
            continue;
        }
        if JOINING_WORDS.contains(&fold_of(text).as_str()) {
            continue;
        }
        let kind = match p.get("kind").and_then(Value::as_str).unwrap_or("phrase") {
            "word" => EsLessonPartKind::Word,
            "unit" => EsLessonPartKind::Unit,
            "sentence" => EsLessonPartKind::Sentence,
            _ => EsLessonPartKind::Phrase,
        };
        let part = EsLessonPart {
            text: text.to_owned(),
            kind,
        };
        if !out.iter().any(|o| fold_of(&o.text) == fold_of(&part.text)) {
            out.push(part);
        }
        if out.len() >= MAX_PARTS {
            break;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// The selection as the one part of its own lesson.
pub fn whole(selection: &str) -> EsLessonPart {
    EsLessonPart {
        text: selection.trim().to_owned(),
        kind: EsLessonPartKind::Unit,
    }
}

/// The parts that need no asking: several sentences are a part each, and a short selection of one
/// clause is its own, since a phrase such as "cuando llegue" reads worse in halves.
pub fn own_parts(selection: &str) -> Option<Vec<EsLessonPart>> {
    let text = selection.trim();
    let mut sentences: Vec<&str> = Vec::new();
    let mut from = 0;
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        let closes = matches!(c, '.' | '!' | '?' | '…')
            && text[end..].chars().next().is_none_or(char::is_whitespace);
        if closes || end == text.len() {
            let one = text[from..end].trim();
            if !tokenize(one).is_empty() {
                sentences.push(one);
            }
            from = end;
        }
    }
    let part = |text: &str, kind| EsLessonPart {
        text: text.to_owned(),
        kind,
    };
    if sentences.len() > 1 {
        return Some(
            sentences
                .into_iter()
                .take(MAX_PARTS)
                .map(|s| part(s, EsLessonPartKind::Sentence))
                .collect(),
        );
    }
    let words = tokenize(text).len();
    let kind = if words == 1 {
        EsLessonPartKind::Word
    } else {
        EsLessonPartKind::Unit
    };
    let short = words > 0 && words <= LONE_PART_WORDS && text.chars().count() <= MAX_PART_CHARS;
    (short && !text.contains([';', ':'])).then(|| vec![part(text, kind)])
}

// ---- The blocks ----

/// What the checks found in one section's answer: the blocks that may be drawn, and what was
/// dropped and why (for the one retry).
pub struct SectionCheck {
    pub blocks: Vec<EsLessonBlock>,
    pub dropped: Vec<String>,
}

impl SectionCheck {
    /// Whether the section is worth asking for again: the meaning or the examples are missing, or
    /// more than one block was bad. One bad block of another kind is simply left out.
    pub fn needs_another(&self) -> bool {
        let meaning = |b: &EsLessonBlock| matches!(b, EsLessonBlock::Meaning { .. });
        let examples = |b: &EsLessonBlock| matches!(b, EsLessonBlock::Examples { .. });
        !self.blocks.iter().any(meaning)
            || !self.blocks.iter().any(examples)
            || self.dropped.len() > 1
    }
}

/// The checks a section's blocks go through (the helper's JSON): the shape is valid, the table's
/// forms are in the word list, each example uses the phrase or a form of it, and no Spanish word
/// has slipped into an English sentence.
pub fn parse_section(answer: &Value, selection: &str) -> SectionCheck {
    let mut dropped: Vec<String> = Vec::new();
    let mut blocks: Vec<EsLessonBlock> = Vec::new();
    match answer.get("blocks") {
        Some(Value::Array(list)) => {
            for b in list {
                match check_block(b, selection) {
                    Ok(block) => blocks.push(block),
                    Err(why) => dropped.push(why),
                }
            }
        }
        _ => dropped.push("The answer was not a list of blocks.".to_owned()),
    }
    // The meaning goes first, always, and the examples last.
    blocks.sort_by_key(|b| match b {
        EsLessonBlock::Meaning { .. } => 0,
        EsLessonBlock::Examples { .. } => 2,
        _ => 1,
    });
    SectionCheck { blocks, dropped }
}

/// Whether a warning calls a way of saying "forget" wrong. Spanish has several correct ones ("se me
/// ha olvidado", "me he olvidado de", "he olvidado"), and a model told so still rules one out; with
/// no warning the reader loses little, with a false one they learn a mistake.
fn rules_out_forgetting(text: &str) -> bool {
    const REFUSALS: [&str; 6] = [
        "do not say",
        "don't say",
        "never say",
        "does not work",
        "is a mistake",
        "is incorrect",
    ];
    let t = text.to_lowercase().replace('’', "'");
    t.contains("olvid") && REFUSALS.iter().any(|r| t.contains(r))
}

/// Whether an English sentence has a Spanish word in it that it does not quote: a slip such as
/// "sin it the phrase means something else". A word the selection itself holds is being explained.
fn slipped(english: &str, selection: &str) -> bool {
    let own: HashSet<String> = tokenize(selection)
        .iter()
        .map(|t| t.text.to_lowercase())
        .collect();
    let mut quoted = false;
    english.split_whitespace().any(|w| {
        let opens = w.starts_with(['"', '“', '‘', '\'', '(']);
        let inside = quoted || opens;
        if w.matches(['"', '“', '”']).count() % 2 == 1 {
            quoted = !quoted;
        }
        let bare = w.trim_matches(|c: char| !c.is_alphabetic()).to_lowercase();
        !inside && SLIPPED_WORDS.contains(&bare.as_str()) && !own.contains(&bare)
    })
}

/// The meaning keeps the person of the English original: what the sentence says of "I" is not
/// said of "you", nor the other way round. Only the sentence's own words count ("I forgot" told as
/// "you forgot"), so "not a word you say" is left alone, and so is anything quoted.
pub fn keep_person(check: &mut SectionCheck, english: Option<&str>) {
    const SWAPS: [(&str, &str); 6] = [
        ("i", "you"),
        ("i'm", "you're"),
        ("i've", "you've"),
        ("i'll", "you'll"),
        ("i'd", "you'd"),
        ("my", "your"),
    ];
    let Some(english) = english else { return };
    // Each word with the one after it, the quoted ones left out.
    let pairs = |text: &str| -> Vec<(String, String)> {
        let mut quoted = false;
        let words: Vec<String> = text
            .to_lowercase()
            .replace('’', "'")
            .split(|c: char| c.is_whitespace() || ",.;:!?()—".contains(c))
            .filter(|w| !w.is_empty())
            .map(|w| {
                let inside = quoted || w.starts_with(['"', '“']);
                if w.matches(['"', '“', '”']).count() % 2 == 1 {
                    quoted = !quoted;
                }
                if inside {
                    String::new()
                } else {
                    w.to_owned()
                }
            })
            .collect();
        words
            .windows(2)
            .map(|w| (w[0].clone(), w[1].clone()))
            .collect()
    };
    let mut wrong: Vec<(String, String)> = Vec::new();
    let said = pairs(english);
    for (who, next) in &said {
        for (first, second) in SWAPS {
            for (from, to) in [(first, second), (second, first)] {
                // The original must not say it of the other person too.
                let swapped = (to.to_owned(), next.clone());
                if who == from && !said.contains(&swapped) {
                    wrong.push(swapped);
                }
            }
        }
    }
    let before = check.blocks.len();
    check.blocks.retain(|b| {
        !matches!(b, EsLessonBlock::Meaning { text } if pairs(text).iter().any(|p| wrong.contains(p)))
    });
    if check.blocks.len() < before {
        check.dropped.push(
            "The meaning block swaps \"I\" and \"you\"; keep the person of the sentence."
                .to_owned(),
        );
    }
}

/// A compare sets the reader's own Spanish above its English: a Spanish part from anywhere else
/// is wrong. A compare that would only repeat the pieces (the same order, part for part, with
/// nothing left over) says nothing and is left out quietly.
pub fn keep_to_text(check: &mut SectionCheck, selection: &str, sentence: Option<&str>) {
    let joined = |s: &str| {
        let words: Vec<String> = tokenize(s).iter().map(|t| fold(t.text)).collect();
        format!(" {} ", words.join(" "))
    };
    let text = joined(&format!("{selection} {}", sentence.unwrap_or("")));
    let before = check.blocks.len();
    check.blocks.retain(|b| {
        !matches!(b, EsLessonBlock::Compare { spanish, .. }
            if spanish.iter().any(|p| !text.contains(&joined(p))))
    });
    if check.blocks.len() < before {
        check
            .dropped
            .push("The compare block has Spanish that is not in the sentence.".to_owned());
    }
    let pieces = piece_count(&check.blocks);
    check.blocks.retain(|b| {
        let EsLessonBlock::Compare { spanish, english } = b else {
            return true;
        };
        let linked: Vec<u32> = english.iter().filter_map(|m| m.of).collect();
        let crosses = linked.windows(2).any(|w| w[1] < w[0]);
        let left_over = linked.len() < english.len()
            || (0..spanish.len()).any(|i| !linked.contains(&(i as u32)));
        let words = |it: &mut dyn Iterator<Item = &String>| -> usize {
            it.map(|s| s.split_whitespace().count()).sum()
        };
        let uneven = words(&mut spanish.iter()) != words(&mut english.iter().map(|m| &m.en));
        // With pieces beside it, only another order or a word with no partner is news.
        crosses || left_over || (pieces == 0 && uneven)
    });
}

/// How many pieces the pieces block of a section has; 0 with no such block.
fn piece_count(blocks: &[EsLessonBlock]) -> usize {
    blocks
        .iter()
        .find_map(|b| match b {
            EsLessonBlock::Pieces { parts } => Some(parts.len()),
            _ => None,
        })
        .unwrap_or(0)
}

/// Cut a section down to its word bound: first a compare that sits beside the pieces, then a third
/// example, then the other drawings from the end, the pieces, and a second example. The meaning,
/// the watch-out and one example always stay.
pub fn trim_too_long(mut blocks: Vec<EsLessonBlock>, max_words: usize) -> Vec<EsLessonBlock> {
    let over = |blocks: &[EsLessonBlock]| {
        blocks.iter().map(EsLessonBlock::words).sum::<usize>() > max_words
    };
    let examples_to = |blocks: &mut Vec<EsLessonBlock>, keep: usize| {
        for b in blocks {
            if let EsLessonBlock::Examples { items } = b {
                items.truncate(keep);
            }
        }
    };
    if over(&blocks) && piece_count(&blocks) > 0 {
        blocks.retain(|b| !matches!(b, EsLessonBlock::Compare { .. }));
    }
    if over(&blocks) {
        examples_to(&mut blocks, 2);
    }
    while over(&blocks) {
        let spare = blocks
            .iter()
            .rposition(|b| b.drawn() && !matches!(b, EsLessonBlock::Pieces { .. }))
            .or_else(|| blocks.iter().position(EsLessonBlock::drawn));
        let Some(i) = spare else { break };
        blocks.remove(i);
    }
    if over(&blocks) {
        examples_to(&mut blocks, 1);
    }
    blocks
}

/// One block of the model's answer, checked: the shape is one of the fixed ones and its values are
/// in bounds. `Err` is the reason it was dropped.
fn check_block(b: &Value, selection: &str) -> Result<EsLessonBlock, String> {
    let kind = b.get("kind").and_then(Value::as_str).unwrap_or("");
    let text = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let clean = |s: String| s.replace(['⟦', '⟧'], "");
    match kind {
        "meaning" => {
            let t = clean(text(b, "text"));
            if t.is_empty() {
                return Err("The meaning block is empty.".into());
            }
            if slipped(&t, selection) {
                return Err("The meaning block has a Spanish word in an English sentence.".into());
            }
            Ok(EsLessonBlock::Meaning { text: t })
        }
        "pieces" => {
            let mut parts: Vec<EsLessonPiece> = Vec::new();
            for p in b
                .get("parts")
                .and_then(Value::as_array)
                .ok_or("The pieces block has no parts.")?
            {
                let es = clean(text(p, "es"));
                let en = clean(text(p, "en"));
                if es.is_empty()
                    || en.is_empty()
                    || es.chars().count() > 40
                    || en.chars().count() > 60
                {
                    continue;
                }
                if !parts.iter().any(|o: &EsLessonPiece| o.es == es) {
                    parts.push(EsLessonPiece { es, en });
                }
            }
            if !(2..=6).contains(&parts.len()) {
                return Err("The pieces block needs two to six pieces.".into());
            }
            Ok(EsLessonBlock::Pieces { parts })
        }
        "compare" => {
            let spanish: Vec<String> = b
                .get("es")
                .and_then(Value::as_array)
                .ok_or("The compare block has no Spanish parts.")?
                .iter()
                .filter_map(Value::as_str)
                .map(|s| clean(s.trim().to_owned()))
                .filter(|s| !s.is_empty() && s.chars().count() <= 60)
                .collect();
            let mut english: Vec<EsLessonMatch> = Vec::new();
            for m in b
                .get("en")
                .and_then(Value::as_array)
                .ok_or("The compare block has no English parts.")?
            {
                let en = clean(text(m, "en"));
                if en.is_empty() || en.chars().count() > 60 {
                    continue;
                }
                let of = fold_of(&clean(text(m, "of")));
                let of = spanish
                    .iter()
                    .position(|s| !of.is_empty() && fold_of(s) == of)
                    .map(|i| i as u32);
                english.push(EsLessonMatch { en, of });
            }
            if !(2..=6).contains(&spanish.len())
                || !(1..=8).contains(&english.len())
                || !english.iter().any(|m| m.of.is_some())
            {
                return Err(
                    "The compare block needs two to six Spanish parts and English that matches."
                        .into(),
                );
            }
            Ok(EsLessonBlock::Compare { spanish, english })
        }
        "roles" => {
            let mut nodes: Vec<EsLessonRoleNode> = Vec::new();
            for n in b
                .get("nodes")
                .and_then(Value::as_array)
                .ok_or("The roles block has no nodes.")?
            {
                let es = clean(text(n, "es"));
                if es.is_empty() || es.chars().count() > 40 {
                    continue;
                }
                nodes.push(EsLessonRoleNode {
                    es,
                    en: clean(text(n, "en")),
                });
            }
            if !(2..=5).contains(&nodes.len()) {
                return Err("The roles block needs two to five nodes.".into());
            }
            Ok(EsLessonBlock::Roles { nodes })
        }
        "table" => {
            let lemma = clean(text(b, "lemma"));
            if lemma.is_empty() || word_table().lookup(&lemma).is_none() {
                return Err("The table's word is not in the word list.".into());
            }
            let mut forms: Vec<EsLessonForm> = Vec::new();
            for f in b
                .get("forms")
                .and_then(Value::as_array)
                .ok_or("The table block has no forms.")?
            {
                let form = clean(text(f, "form"));
                if form.is_empty()
                    || form.chars().count() > 30
                    || word_table().lookup(&form).is_none()
                {
                    return Err("A form of the table is not in the word list.".into());
                }
                if !forms.iter().any(|o: &EsLessonForm| o.form == form) {
                    forms.push(EsLessonForm {
                        form,
                        marked: false,
                    });
                }
            }
            if !(2..=8).contains(&forms.len()) {
                return Err("The table block needs two to eight forms.".into());
            }
            // The reader's own form is the one the part says, whatever the model marked.
            let own: HashSet<String> = tokenize(selection)
                .iter()
                .map(|t| t.text.to_lowercase())
                .collect();
            if let Some(f) = forms
                .iter_mut()
                .find(|f| own.contains(&f.form.to_lowercase()))
            {
                f.marked = true;
            }
            Ok(EsLessonBlock::Table { lemma, forms })
        }
        "scene" => {
            let mut icons: Vec<String> = Vec::new();
            for i in b
                .get("icons")
                .and_then(Value::as_array)
                .ok_or("The scene block has no icons.")?
            {
                let Some(s) = i.as_str() else { continue };
                let bare = s.replace('\u{fe0f}', "");
                if !SCENE_ICONS.contains(&bare.as_str()) {
                    return Err("The scene block has a picture outside the bundled set.".into());
                }
                if !icons.contains(&bare) {
                    icons.push(bare);
                }
            }
            if icons.is_empty() || icons.len() > 3 {
                return Err("The scene block needs one to three pictures.".into());
            }
            Ok(EsLessonBlock::Scene { icons })
        }
        "watch_out" => {
            let t = clean(text(b, "text"));
            if t.is_empty() {
                return Err("The watch_out block is empty.".into());
            }
            if slipped(&t, selection) {
                return Err(
                    "The watch_out block has a Spanish word in an English sentence.".into(),
                );
            }
            if rules_out_forgetting(&t) {
                return Err("The watch_out block calls a correct way of saying it wrong.".into());
            }
            Ok(EsLessonBlock::WatchOut { text: t })
        }
        "examples" => {
            let mut items = example_items(b);
            items.retain(|e| example_carries(&e.es, selection));
            items.truncate(3);
            if items.is_empty() {
                return Err("No example uses the phrase or a form of it.".into());
            }
            Ok(EsLessonBlock::Examples { items })
        }
        _ => Err("The block is not one of the fixed shapes.".into()),
    }
}

/// The sentences of an examples block that are whole and in bounds, each once.
fn example_items(b: &Value) -> Vec<EsLessonExample> {
    let mut items: Vec<EsLessonExample> = Vec::new();
    for it in b
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let side = |key: &str| {
            it.get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .replace(['⟦', '⟧'], "")
        };
        let (es, en) = (side("es"), side("en"));
        let fits = |s: &str| !s.is_empty() && s.chars().count() <= 240;
        if fits(&es) && fits(&en) && !items.iter().any(|o| o.es == es) {
            items.push(EsLessonExample { es, en });
        }
    }
    items
}

/// One example for a section whose answers gave none that passes: the one that shares the most
/// words with the part, so that no section goes without. `None` when none shares any.
pub fn nearest_example(answer: &Value, part: &str) -> Option<EsLessonBlock> {
    let words = |s: &str| -> HashSet<String> { tokenize(s).iter().map(|t| fold(t.text)).collect() };
    let want = words(part);
    let best = answer
        .get("blocks")?
        .as_array()?
        .iter()
        .filter(|b| b.get("kind").and_then(Value::as_str) == Some("examples"))
        .flat_map(example_items)
        .map(|e| (words(&e.es).intersection(&want).count(), e))
        .filter(|(shared, _)| *shared > 0)
        // The first of the equals.
        .rev()
        .max_by_key(|(shared, _)| *shared)?;
    Some(EsLessonBlock::Examples {
        items: vec![best.1],
    })
}

/// Whether an example uses the phrase or a form of it: the phrase itself, or the dictionary forms
/// of its content words among the example's words, every one for a short phrase and half for a
/// longer one. Function words (articles, pronouns, prepositions…) are not required: "se me ha
/// olvidado" is carried by "Olvidé las llaves". A phrase the word list does not know must appear
/// as written.
fn example_carries(example: &str, selection: &str) -> bool {
    let ex = fold(example);
    let sel = fold(selection);
    if !ex.is_empty() && ex.contains(&sel) {
        return true;
    }
    let table = word_table();
    let mut want: Vec<String> = Vec::new();
    for t in tokenize(selection) {
        let Some(info) = table.lookup(t.text) else {
            continue;
        };
        if FUNCTION_POS.contains(&info.pos.as_str()) {
            continue;
        }
        let lemma = fold(&info.lemma);
        // The small words are not required in an example: "se me ha olvidado" is carried by
        // "Olvidé la llave", and the table's part of speech is empty for most of them.
        if FUNCTION_LEMMAS.contains(&lemma.as_str()) {
            continue;
        }
        if !want.contains(&lemma) {
            want.push(lemma);
        }
    }
    // A part made only of small words ("se", "me") is carried by those words themselves.
    if want.is_empty() {
        let have: HashSet<String> = tokenize(example).iter().map(|t| fold(t.text)).collect();
        return tokenize(selection)
            .iter()
            .all(|t| have.contains(&fold(t.text)));
    }
    let have: HashSet<String> = tokenize(example)
        .iter()
        .map(|t| {
            table
                .lookup(t.text)
                .map(|i| fold(&i.lemma))
                .unwrap_or_else(|| fold(t.text))
        })
        .collect();
    // A longer phrase is explained by its pattern: an example that swaps a noun or two still
    // shows it, so half of its words are enough.
    let found = want.iter().filter(|w| have.contains(*w)).count();
    if tokenize(selection).len() >= LONG_PHRASE_WORDS {
        found * 2 >= want.len()
    } else {
        found == want.len()
    }
}

/// The parts of speech a word may be and still not be required in an example.
const FUNCTION_POS: [&str; 7] = [
    "article",
    "det",
    "pron",
    "prep",
    "contraction",
    "conj",
    "num",
];

/// The small words an example need not carry: pronouns, articles, the common prepositions and
/// conjunctions, and the auxiliary "haber" ("se me ha olvidado" is carried by "Olvidé la llave").
const FUNCTION_LEMMAS: [&str; 34] = [
    "me", "te", "se", "nos", "os", "lo", "la", "los", "las", "le", "les", "el", "un", "una",
    "unos", "unas", "de", "del", "a", "al", "con", "por", "para", "en", "que", "y", "o", "u", "e",
    "no", "ni", "sin", "haber", "hay",
];

/// The dictionary data for the words of a part: what the bundled table knows about each, so the
/// model does not have to guess.
pub fn dictionary_lines(part: &str) -> String {
    let table = word_table();
    let mut out: Vec<String> = Vec::new();
    for t in tokenize(part).into_iter().take(12) {
        if let Some(info) = table.lookup(t.text) {
            let mut line = format!("{} — {}", t.text, info.lemma);
            if !info.pos.is_empty() {
                line.push_str(&format!(": {}", info.pos));
            }
            if !info.gender.is_empty() {
                line.push_str(&format!(", {}", info.gender));
            }
            if !info.senses.is_empty() {
                let senses: Vec<&str> = info.senses.iter().take(2).map(String::as_str).collect();
                line.push_str(&format!(": {}", senses.join("; ")));
            }
            if !info.form_desc.is_empty() {
                line.push_str(&format!(" ({})", info.form_desc));
            }
            out.push(line);
        }
    }
    out.join("\n")
}

/// Lower case with accents and case folded away, and whitespace run together: what parts are
/// matched on.
fn fold_of(s: &str) -> String {
    fold(s).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The whole section as plain text, for the votes an agent reads: the heading, then each block in
/// its own words.
pub fn section_text(heading: &str, blocks: &[EsLessonBlock]) -> String {
    let mut out = vec![heading.to_owned()];
    for b in blocks {
        match b {
            EsLessonBlock::Meaning { text } => out.push(text.clone()),
            EsLessonBlock::Pieces { parts } => out.push(
                parts
                    .iter()
                    .map(|p| format!("{} = {}", p.es, p.en))
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
            EsLessonBlock::Compare { spanish, english } => out.push(format!(
                "{} / {}",
                spanish.join(" | "),
                english
                    .iter()
                    .map(|m| match m.of.and_then(|i| spanish.get(i as usize)) {
                        Some(es) => format!("{} ({es})", m.en),
                        None => m.en.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(" | ")
            )),
            EsLessonBlock::Roles { nodes } => out.push(
                nodes
                    .iter()
                    .map(|n| {
                        if n.en.is_empty() {
                            n.es.clone()
                        } else {
                            format!("{} ({})", n.es, n.en)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" -> "),
            ),
            EsLessonBlock::Table { lemma, forms } => out.push(format!(
                "{}: {}",
                lemma,
                forms
                    .iter()
                    .map(|f| if f.marked {
                        format!("{}*", f.form)
                    } else {
                        f.form.clone()
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            EsLessonBlock::Scene { icons } => out.push(format!("pictures: {}", icons.join(" "))),
            EsLessonBlock::WatchOut { text } => out.push(format!("Watch out: {text}")),
            EsLessonBlock::Examples { items } => out.push(
                items
                    .iter()
                    .map(|i| format!("{} ({})", i.es, i.en))
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
        }
    }
    out.join("\n")
}
