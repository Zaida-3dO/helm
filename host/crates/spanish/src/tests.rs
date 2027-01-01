//! The learner and the settings, as tables: each test is one table of cases (or one flow) rather
//! than a test per case.

use crate::learner::band::{grammar_band, pick, vocab_band, GrammarEvidence};
use crate::learner::import::{candidates, parse_list};
use crate::learner::strength::{apply, Cell, Kind};
use crate::learner::types::{
    Analysis, Band, EsActive, EsActiveReason as Why, EsChatMode, Glossed, Lang, Level, Snapshot,
    Source, Strictness, View, Writing,
};
use crate::learner::{load_cell, Learner};
use crate::lexicon::{fold, tokenize, Lexicon};
use crate::settings::{arrived_active, effective, off_today_until, parse_strict, save, FixedZone};
use helm_core::db::{Database, MigrationRegistry};
use std::sync::Arc;

/// 2026-12-21 00:00 UTC.
const D: i64 = 1_797_811_200_000;
const H: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

fn test_db() -> (tempfile::TempDir, Arc<Database>) {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = MigrationRegistry::new();
    helm_chats::register_migrations(&mut reg);
    helm_profiles::register_migrations(&mut reg);
    reg.initializer("spanish", crate::learner::schema::init);
    let db = Arc::new(Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap());
    (dir, db)
}

fn cell(s: f64, h: f64) -> Cell {
    Cell {
        s,
        h,
        updated_at: 0,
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

#[test]
fn strength_rules() {
    use Kind::*;
    type Row = (
        &'static str,
        Option<(f64, f64)>,
        Vec<(Kind, i64)>,
        (f64, f64),
    );
    let rows: Vec<Row> = vec![
        (
            "a first lookup starts from nothing",
            None,
            vec![(Hover, 0)],
            (0.0, 1.8),
        ),
        ("a first sighting", None, vec![(Shown, 0)], (15.0, 4.5)),
        (
            "the second sighting inside 8 hours does nothing",
            None,
            vec![(Shown, 0), (Shown, H)],
            (15.0, 4.5),
        ),
        (
            "a sighting 9 hours later counts, after fading",
            None,
            vec![(Shown, 0), (Shown, 9 * H)],
            (27.03, 6.75),
        ),
        (
            "a first correct use",
            None,
            vec![(ProducedOk, 0)],
            (35.0, 6.0),
        ),
        (
            "a wrong use",
            Some((60.0, 10.0)),
            vec![(ProducedWrong, 0)],
            (51.0, 8.0),
        ),
        (
            "a word in a translated span",
            Some((50.0, 10.0)),
            vec![(Span, 0)],
            (40.0, 8.0),
        ),
        (
            "the half-life never goes under a day",
            Some((50.0, 1.2)),
            vec![(Hover, 0)],
            (30.0, 1.0),
        ),
        ("marked known", None, vec![(MarkedKnown, 0)], (85.0, 30.0)),
        (
            "marked unknown",
            Some((90.0, 60.0)),
            vec![(MarkedUnknown, 0)],
            (15.0, 3.0),
        ),
        (
            "an imported word on an existing row changes nothing",
            Some((40.0, 5.0)),
            vec![(Seed, 0)],
            (40.0, 5.0),
        ),
        ("an imported word", None, vec![(Seed, 0)], (85.0, 30.0)),
        ("a starter word", None, vec![(Basics, 0)], (90.0, 60.0)),
        (
            "ten days of fading first",
            Some((80.0, 10.0)),
            vec![(Shown, 10 * DAY_MS)],
            (49.0, 15.0),
        ),
    ];
    for (name, start, steps, (es, eh)) in rows {
        let mut cur = start.map(|(s, h)| cell(s, h));
        let mut now = 0;
        for (kind, later) in steps {
            now += later;
            cur = Some(apply(cur.as_ref(), kind, now).cell);
        }
        let c = cur.unwrap();
        assert!((c.s - es).abs() < 0.5, "{name}: strength {} not {es}", c.s);
        assert!(
            (c.h - eh).abs() < 0.05,
            "{name}: half-life {} not {eh}",
            c.h
        );
    }
}

#[test]
fn a_word_seen_daily_follows_the_worked_example() {
    // Looked up twenty times (strength near nothing, half-life at its floor of a day), then only
    // seen, once a day.
    let expected_s = [
        17.0, 24.0, 30.0, 36.0, 41.0, 47.0, 53.0, 58.0, 63.0, 68.0, 72.0, 75.0, 79.0, 81.0,
    ];
    let expected_h = [
        1.5, 2.3, 3.4, 5.1, 7.6, 11.0, 17.0, 26.0, 38.0, 58.0, 86.0, 120.0, 120.0, 120.0,
    ];
    let mut cur = cell(5.0, 1.0);
    for day in 1..=14usize {
        let applied = apply(Some(&cur), Kind::Shown, day as i64 * DAY_MS);
        cur = applied.cell;
        assert!(
            (cur.s - expected_s[day - 1]).abs() < 1.0,
            "day {day}: {}",
            cur.s
        );
        assert!(
            (cur.h - expected_h[day - 1]).abs() < 0.6,
            "day {day}: {}",
            cur.h
        );
        // The word crosses the known line on day 9 and only then.
        assert_eq!(applied.crossed, day == 9, "day {day}");
        assert_eq!(cur.known_since.is_some(), day >= 9, "day {day}");
    }
    // A month without seeing it still leaves it known.
    assert!(cur.current(14 * DAY_MS + 30 * DAY_MS) > 60.0);
}

#[test]
fn learned_since_clears_only_well_below_the_line() {
    let up = apply(Some(&cell(55.0, 100.0)), Kind::ProducedOk, 0);
    assert!(up.crossed && up.cell.known_since.is_some());
    // 70.75 -> 42.45: below the line but above the clearing point.
    let down = apply(Some(&up.cell), Kind::Hover, 0);
    assert!(down.crossed && down.cell.known_since.is_some());
    // -> 25.5: cleared.
    let gone = apply(Some(&down.cell), Kind::Hover, 0);
    assert!(!gone.crossed && gone.cell.known_since.is_none());
}

#[test]
fn bands() {
    let none: &[&str] = &[];
    let present: &[&str] = &["present"];
    let a2: &[&str] = &["present", "preterite", "perfect"];
    let b1: &[&str] = &["present", "preterite", "perfect", "imperfect", "future"];
    let b2: &[&str] = &[
        "present",
        "preterite",
        "perfect",
        "imperfect",
        "future",
        "subjunctive",
    ];
    type Row<'a> = (&'a str, u32, &'a [&'a str], f32, Level, Band);
    let rows: Vec<Row> = vec![
        (
            "an imported list and nothing written",
            452,
            present,
            0.0,
            Level::Auto,
            Band::A1,
        ),
        (
            "many words but no tenses: one step up",
            700,
            none,
            0.0,
            Level::Auto,
            Band::A2,
        ),
        (
            "many more words still only one step up",
            1_600,
            none,
            0.0,
            Level::Auto,
            Band::A2,
        ),
        (
            "past tenses lift the cap",
            1_600,
            a2,
            6.0,
            Level::Auto,
            Band::B1,
        ),
        (
            "past tenses but short sentences",
            1_600,
            b1,
            4.0,
            Level::Auto,
            Band::A2,
        ),
        (
            "imperfect and future with longer sentences",
            3_200,
            b1,
            9.0,
            Level::Auto,
            Band::B2,
        ),
        (
            "the subjunctive and long sentences",
            5_000,
            b2,
            15.0,
            Level::Auto,
            Band::C1,
        ),
        ("a fixed level wins", 100, none, 0.0, Level::B1, Band::B1),
    ];
    for (name, v, features, wps, level, want) in rows {
        let evidence = GrammarEvidence {
            features: features.iter().map(|f| f.to_string()).collect(),
            words_per_sentence: wps,
        };
        let got = pick(vocab_band(v), grammar_band(&evidence), level);
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn the_window_and_what_it_means() {
    let (_dir, db) = test_db();
    let this: String = db
        .snapshot(|tx| tx.query_row("SELECT uid FROM device_self LIMIT 1", [], |r| r.get(0)))
        .unwrap();
    db.write(|tx| {
        tx.execute_batch(&format!(
            "INSERT INTO projects (id, name, created_at) VALUES ('p', 'P', 0);
             INSERT INTO chats (id, project_id, created_at, updated_at, host_device_id) VALUES
               ('c-follow', 'p', 0, 0, '{this}'), ('c-on', 'p', 0, 0, '{this}'),
               ('c-off', 'p', 0, 0, '{this}'), ('c-remote', 'p', 0, 0, 'another-device');
             INSERT INTO es_chat (chat_id, mode) VALUES ('c-on', 'on'), ('c-off', 'off'),
               ('c-remote', 'on');"
        ))
    })
    .unwrap();
    let zone = FixedZone(3600);
    // Local time is an hour ahead of UTC: 19:30 local is 18:30 UTC.
    let local = |h: i64, m: i64| D + (h * 60 + m) * 60_000 - H;
    let a = |active, reason, until| EsActive {
        active,
        reason,
        until,
        phone: true,
    };
    let off_at_1930 = off_today_until(local(19, 30), &zone);
    assert_eq!(
        off_at_1930,
        local(28, 0),
        "off today at 19:30 lasts to 04:00 tomorrow"
    );
    assert_eq!(
        off_today_until(local(1, 0), &zone),
        local(4, 0),
        "off today at 01:00 lasts to 04:00 the same morning"
    );
    type Row = (&'static str, String, Option<&'static str>, i64, EsActive);
    let rows: Vec<Row> = vec![
        (
            "disabled",
            r#"{"enabled": false}"#.into(),
            None,
            local(19, 30),
            a(false, Why::Disabled, None),
        ),
        (
            "before the window",
            r#"{"enabled": true}"#.into(),
            None,
            local(18, 0),
            a(false, Why::OutsideWindow, Some(local(19, 0))),
        ),
        (
            "inside the window",
            r#"{"enabled": true}"#.into(),
            None,
            local(19, 30),
            a(true, Why::Window, Some(local(23, 0))),
        ),
        (
            "the window's end is outside it",
            r#"{"enabled": true}"#.into(),
            None,
            local(23, 0),
            a(false, Why::OutsideWindow, Some(local(24 + 19, 0))),
        ),
        (
            "a window across midnight, before it",
            r#"{"enabled": true, "window": {"from": "22:00", "to": "02:00"}}"#.into(),
            None,
            local(23, 30),
            a(true, Why::Window, Some(local(24 + 2, 0))),
        ),
        (
            "a window across midnight, after it",
            r#"{"enabled": true, "window": {"from": "22:00", "to": "02:00"}}"#.into(),
            None,
            local(1, 0),
            a(true, Why::Window, Some(local(2, 0))),
        ),
        (
            "a window across midnight, in the day",
            r#"{"enabled": true, "window": {"from": "22:00", "to": "02:00"}}"#.into(),
            None,
            local(12, 0),
            a(false, Why::OutsideWindow, Some(local(22, 0))),
        ),
        (
            "all day",
            r#"{"enabled": true, "window": null}"#.into(),
            None,
            local(12, 0),
            a(true, Why::AllDay, None),
        ),
        (
            "off today, in the evening",
            format!(r#"{{"enabled": true, "offUntil": {off_at_1930}}}"#),
            None,
            local(19, 30),
            a(false, Why::OffToday, Some(off_at_1930)),
        ),
        (
            "off today, long over",
            r#"{"enabled": true, "offUntil": 1000}"#.into(),
            None,
            local(19, 30),
            a(true, Why::Window, Some(local(23, 0))),
        ),
        (
            "a chat that is on while the layer is off",
            r#"{"enabled": false}"#.into(),
            Some("c-on"),
            local(12, 0),
            a(true, Why::ChatOn, None),
        ),
        (
            "a chat that is off",
            r#"{"enabled": true, "window": null}"#.into(),
            Some("c-off"),
            local(12, 0),
            a(false, Why::ChatOff, None),
        ),
        (
            "a chat on another computer",
            r#"{"enabled": true, "window": null}"#.into(),
            Some("c-remote"),
            local(12, 0),
            a(false, Why::Remote, None),
        ),
        (
            "a chat that follows",
            r#"{"enabled": true}"#.into(),
            Some("c-follow"),
            local(19, 30),
            a(true, Why::Window, Some(local(23, 0))),
        ),
        (
            "only chosen chats: a chat that follows stays off inside the hours",
            r#"{"enabled": true, "everyChat": false}"#.into(),
            Some("c-follow"),
            local(19, 30),
            a(false, Why::NotChosen, None),
        ),
        (
            "only chosen chats: one set to on is on",
            r#"{"enabled": true, "everyChat": false}"#.into(),
            Some("c-on"),
            local(12, 0),
            a(true, Why::ChatOn, None),
        ),
    ];
    for (name, json, chat, now, want) in rows {
        let s = parse_strict(&serde_json::from_str(&json).unwrap()).unwrap();
        db.write(|tx| save(tx, "p1", &s)).unwrap();
        let got = db
            .snapshot(|tx| Ok::<_, rusqlite::Error>(effective(tx, "p1", chat, now, &zone)))
            .unwrap();
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn settings_are_checked_strictly() {
    let rows: &[(&str, &str, bool)] = &[
        ("defaults", r#"{}"#, true),
        ("all day", r#"{"window": null}"#, true),
        (
            "a local model",
            r#"{"model": "local/server/model-3b"}"#,
            true,
        ),
        ("an unknown field", r#"{"colour": "red"}"#, false),
        (
            "start equal to end",
            r#"{"window": {"from": "19:00", "to": "19:00"}}"#,
            false,
        ),
        (
            "a time without its zero",
            r#"{"window": {"from": "7:00", "to": "19:00"}}"#,
            false,
        ),
        (
            "an hour past 23",
            r#"{"window": {"from": "24:00", "to": "19:00"}}"#,
            false,
        ),
        ("an unknown level", r#"{"level": "B3"}"#, false),
        ("a model that is not local", r#"{"model": "sonnet"}"#, false),
        ("a negative pause", r#"{"offUntil": -5}"#, false),
        ("enabled as a word", r#"{"enabled": "yes"}"#, false),
    ];
    for (name, json, ok) in rows {
        let v: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(parse_strict(&v).is_ok(), *ok, "{name}");
    }
}

#[test]
fn words_become_their_dictionary_form() {
    let lex = Lexicon::load().unwrap();
    let rows: &[(&str, &str, bool)] = &[
        ("hablamos", "hablar", true),
        ("Hablo", "hablar", true),
        ("QUIERO", "querer", true),
        ("café", "café", true),
        ("cafe", "café", true),
        ("gatos", "gato", true),
        // A word that is a dictionary form itself stays one, whatever else it could be.
        ("casa", "casa", true),
        ("leche", "leche", true),
        // Several readings: the most common wins.
        ("vino", "venir", true),
        // A pronoun joined to the end.
        ("hacerlo", "hacer", true),
        ("dármelo", "dar", true),
        ("zzzqx", "zzzqx", false),
        // The most common words keep their own dictionary form, whatever a more frequent word
        // shares a spelling with.
        ("el", "el", true),
        ("los", "el", true),
        ("nos", "nosotros", true),
        ("sé", "saber", true),
        ("al", "al", true),
        ("del", "del", true),
        ("ese", "ese", true),
        ("muy", "muy", true),
        // The exact form wins over the same letters with other accents.
        ("esta", "este", true),
        ("está", "estar", true),
    ];
    for (word, lemma, found) in rows {
        let l = lex.lemmatize(word);
        assert_eq!((l.lemma.as_str(), l.found), (*lemma, *found), "{word}");
    }
    for (lemma, gloss) in [
        ("mi", "my"),
        ("bien", "well, fine"),
        ("sí", "yes"),
        ("al", "to the"),
    ] {
        assert_eq!(lex.gloss(lemma).as_deref(), Some(gloss), "{lemma}");
    }
    // Every correction names a dictionary form the bundled list has, so none is skipped.
    for row in include_str!("../data/es-overrides.tsv").lines() {
        if row.is_empty() || row.starts_with('#') {
            continue;
        }
        let mut f = row.split('\t');
        let (form, lemma) = (f.next().unwrap(), f.next().unwrap());
        assert_eq!(lex.lemmatize(form).lemma, lemma, "{row}");
    }
    let unknown = lex.lemmatize("zzzqx");
    assert_eq!((unknown.rank, unknown.band), (99_999, Band::C1));
    for (word, folded) in [
        ("Árbol", "arbol"),
        ("PEÑA", "peña"),
        ("güero", "guero"),
        ("café", "cafe"),
    ] {
        assert_eq!(fold(word), folded);
    }
    let toks: Vec<_> = tokenize("¿Cómo estás? Bien-gracias")
        .iter()
        .map(|t| t.text)
        .collect();
    assert_eq!(toks, ["Cómo", "estás", "Bien", "gracias"]);
}

#[test]
fn languages_are_told_apart() {
    let lex = Lexicon::load().unwrap();
    let rows = [
        ("Please fix the failing test in the parser.", Lang::English),
        (
            "Hola, ¿cómo estás? Quiero un café con leche, por favor.",
            Lang::Spanish,
        ),
        ("quiero un cafe con leche por favor", Lang::Spanish),
        ("Quiero please fix the thing por favor", Lang::Mixed),
        ("", Lang::English),
    ];
    for (text, want) in rows {
        assert_eq!(lex.detect_language(text), want, "{text}");
    }
    // Only what was meant as Spanish is translated on its way to an agent, however mixed it looks.
    for (text, want) in [
        ("i don't see it", false),
        ("restart local", false),
        ("continue", false),
        ("send this to José please", false),
        ("vale", true),
        ("reinicia la casa", true),
        ("continúa", true),
        ("quiero que fix the login", true),
        ("¿is it ready?", false),
    ] {
        assert_eq!(lex.meant_as_spanish(text), want, "{text}");
    }
}

#[test]
fn word_lists_are_read_leniently() {
    let rows: &[(&str, &[&str])] = &[
        ("hola\thello\ngato\tcat", &["hola", "gato"]),
        ("buenos días (greeting)\tgood morning", &["buenos", "días"]),
        ("hola - hello\nadiós, goodbye", &["hola", "adiós"]),
        ("# a comment\nHola\nhola\n\n", &["hola"]),
    ];
    for (text, want) in rows {
        assert_eq!(parse_list(text), *want, "{text}");
    }
}

#[test]
fn import_pitch_and_rotation() {
    let (dir, db) = test_db();
    let learner = Learner::new(db.clone());
    let now = D;
    let list = "hola\thello\nbuenos días\tgood morning\ngracias\tthanks\nel gato\tthe cat\nquiero\tI want\n\
                zzqxv\tnothing\ncomer\tto eat\nagua\twater\nla casa\tthe house\ntengo\tI have\n";
    let first = learner.import_text("p1", list, now).unwrap();
    assert!(first.added >= 10 && first.already == 0, "{first:?}");
    assert_eq!(first.unknown, ["zzqxv"]);
    let again = learner.import_text("p1", list, now + 1).unwrap();
    assert_eq!((again.added, again.already), (0, first.added));
    let basics = learner.import_basics("p1", now + 2).unwrap();
    assert!(basics.added > 100, "{basics:?}");

    // The pitch for a learner who knows only the starter words.
    let snap = learner.snapshot("p1", now + 3).unwrap();
    assert_eq!((snap.version, snap.band), (1, Band::A1));
    assert!(snap.known.len() > 100 && snap.known.contains(&"hola".to_string()));
    assert!(!snap.targets.is_empty() && snap.targets.len() <= 8);
    assert!(snap
        .targets
        .iter()
        .all(|t| t.new && !snap.known.contains(&t.lemma)));
    assert_eq!(snap.coverage, 0.95);
    let more = |s: Strictness, words: usize| {
        Snapshot {
            strictness: s,
            ..snap.clone()
        }
        .max_new(words)
    };
    for (s, words, want) in [
        (Strictness::Normal, 100, 4),
        (Strictness::Normal, 10, 2),
        (Strictness::Normal, 400, 6),
        (Strictness::Gentle, 100, 2),
        (Strictness::Gentle, 10, 1),
        (Strictness::Stretch, 100, 6),
        (Strictness::Stretch, 400, 9),
    ] {
        assert_eq!(more(s, words), want, "{s:?} {words}");
    }

    // A target offered three times and never used rests.
    let first_target = snap.targets[0].lemma.clone();
    for i in 0..3 {
        learner
            .rotation
            .note("p1", std::slice::from_ref(&first_target), &[], now + 10 + i);
    }
    let rested = learner.snapshot("p1", now + 20).unwrap();
    assert!(rested.targets.iter().all(|t| t.lemma != first_target));
    assert_eq!(rested.version, 1);

    // Reading a rendering against what is known.
    let ana = learner
        .analyse(
            "p1",
            "Hola, quiero un café con Zoraida.",
            "Hello, I want a coffee with someone.",
            &[],
            now + 30,
        )
        .unwrap();
    let words: Vec<&str> = ana.tokens.iter().map(|t| t.surface.as_str()).collect();
    assert_eq!(words, ["Hola", "quiero", "un", "café", "con", "Zoraida"]);
    assert_eq!(ana.counted, 5, "the name is not counted");
    assert_eq!(ana.new_lemmas, ["café"]);
    assert!((ana.known_share - 0.8).abs() < 0.001);
    let cafe = &ana.tokens[3];
    assert!(cafe.weak && cafe.new && cafe.gloss.as_deref() == Some("coffee"));
    let said = [Glossed {
        surface: "café".into(),
        lemma: "coffee-lemma".into(),
        gloss: Some("the drink".into()),
    }];
    let ana = learner
        .analyse("p1", "un café", "a coffee", &said, now + 30)
        .unwrap();
    assert_eq!(ana.tokens[1].lemma, "coffee-lemma");
    assert_eq!(ana.tokens[1].gloss.as_deref(), Some("the drink"));
    // Words are told apart by their exact form: a hint for `está` (is) leaves `esta` (this) alone.
    let said = [Glossed {
        surface: "está".into(),
        lemma: "estar".into(),
        gloss: Some("is".into()),
    }];
    let ana = learner
        .analyse(
            "p1",
            "Esta casa está bien.",
            "This house is fine.",
            &said,
            now + 30,
        )
        .unwrap();
    let read: Vec<(&str, &str, Option<&str>)> = ana
        .tokens
        .iter()
        .map(|t| (t.key.as_str(), t.lemma.as_str(), t.gloss.as_deref()))
        .collect();
    assert_eq!(read[0], ("esta", "este", Some("this")));
    assert_eq!(read[2], ("está", "estar", Some("is")));
    learner.note_targets(
        "p1",
        &snap.targets,
        &Analysis {
            tokens: vec![],
            known_share: 1.0,
            new_lemmas: vec![],
            counted: 0,
        },
        now + 31,
    );

    // Looking a word up weakens it; writing it correctly strengthens it, once per message.
    let seen = |lemma: &str| {
        db.snapshot(|tx| load_cell(tx, "p1", lemma))
            .unwrap()
            .map(|c| c.current(now + 40))
    };
    learner
        .record_view(
            "p1",
            &View {
                chat_id: None,
                message_id: None,
                lemmas: vec!["gato".into(), "hola".into()],
                seen: true,
                hovered: vec!["gato".into(), "gato".into()],
                spans: vec![vec!["agua".into()]],
                weak_at_view: vec![],
                source: Source::Desktop,
            },
            now + 40,
        )
        .unwrap();
    assert!(
        (seen("gato").unwrap() - 51.0).abs() < 1.0,
        "hovered once, not twice"
    );
    assert!(
        (seen("agua").unwrap() - 68.0).abs() < 1.0,
        "a span of one word counts in full"
    );
    // "hola" was on screen and only gets stronger.
    assert!(seen("hola").unwrap() > 84.0);
    let wrote = Writing {
        chat_id: Some("c".into()),
        message_id: Some(7),
        ok: vec!["nuevo".into()],
        wrong: vec!["otro".into()],
        grammar: vec!["preterite".into(), "nonsense".into()],
        words: 12,
        sentences: 2,
        source: Source::Desktop,
    };
    learner.record_writing("p1", &wrote, now + 50).unwrap();
    learner.record_writing("p1", &wrote, now + 51).unwrap();
    let produced: i64 = db
        .snapshot(|tx| load_cell(tx, "p1", "nuevo"))
        .unwrap()
        .unwrap()
        .produced;
    assert_eq!(produced, 1);
    let features: i64 = db
        .snapshot(|tx| {
            tx.query_row(
                "SELECT COUNT(*) FROM es_grammar WHERE profile_id = 'p1' AND feature = 'preterite'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(features, 1);

    // Enough words crossing the known line start a new version.
    for i in 0..25 {
        learner
            .mark("p1", &format!("zzword{i}"), true, now + 60)
            .unwrap();
    }
    assert_eq!(learner.snapshot("p1", now + 70).unwrap().version, 2);

    // The page the reader sees.
    let active = EsActive {
        active: true,
        reason: Why::AllDay,
        until: None,
        phone: true,
    };
    let stats = learner.stats("p1", active, now + 80).unwrap();
    assert_eq!(stats.band, Band::A1);
    assert!(stats.reason.starts_with("A1 · "), "{}", stats.reason);
    assert_eq!(stats.buckets.len(), 5);
    assert!(stats.known_words > 100 && stats.starter_words > 100);
    assert!(stats.week.lookups >= 2);
    assert_eq!(stats.most_looked_up[0].count, 1);
    let page = learner.words("p1", "learned", "", 50, 0, now + 80).unwrap();
    assert!(page.rows.iter().all(|r| r.source == "marked"));
    assert_eq!(page.total, 25);
    let page = learner
        .words("p1", "starter", "hol", 50, 0, now + 80)
        .unwrap();
    assert!(page.rows.iter().any(|r| r.lemma == "hola"));
    assert_eq!(learner.mark("p1", "hola", false, now + 90).unwrap(), "hola");
    assert!(seen("hola").unwrap() <= 15.1);

    // Word files among a person's own files are offered; nothing else is.
    let skills = dir.path().join("knowledge/people/person-1/skills");
    std::fs::create_dir_all(skills.join("one")).unwrap();
    std::fs::create_dir_all(skills.join("two")).unwrap();
    std::fs::write(
        skills.join("one/known-words.txt"),
        "hola\thello\ngato\tcat\n",
    )
    .unwrap();
    std::fs::write(skills.join("two/notes.txt"), "no").unwrap();
    let found = candidates(dir.path(), "person-1");
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].label.as_str(), found[0].lines), ("one", 2));
    assert!(candidates(dir.path(), "../person-1").is_empty());
    assert!(candidates(dir.path(), "someone-else").is_empty());
    assert_eq!(EsChatMode::parse("on"), Some(EsChatMode::On));
}

#[test]
fn the_arrival_gate_reads_the_state_at_the_messages_moment() {
    let (_dir, db) = test_db();
    let this: String = db
        .snapshot(|tx| tx.query_row("SELECT uid FROM device_self LIMIT 1", [], |r| r.get(0)))
        .unwrap();
    db.write(|tx| {
        tx.execute_batch(&format!(
            "INSERT INTO projects (id, name, created_at) VALUES ('p', 'P', 0);
             INSERT INTO chats (id, project_id, created_at, updated_at, host_device_id) VALUES
               ('c1', 'p', 0, 0, '{this}'), ('c-on', 'p', 0, 0, '{this}'),
               ('c-off', 'p', 0, 0, '{this}'), ('c-remote', 'p', 0, 0, 'another-device'),
               ('c-carried', 'p', 0, 0, '{this}');
             INSERT INTO es_chat (chat_id, mode) VALUES ('c-carried', 'off');"
        ))
    })
    .unwrap();
    let zone = FixedZone(0);
    let hour = |h: i64| D + h * 3_600_000;
    fn hist(tx: &rusqlite::Transaction<'_>, profile: &str, at: i64, value: &str) {
        tx.execute(
            "INSERT INTO es_settings_hist (profile_id, at, value) VALUES (?1, ?2, ?3)",
            rusqlite::params![profile, at, value],
        )
        .unwrap();
    }
    fn chat_hist(tx: &rusqlite::Transaction<'_>, chat: &str, at: i64, mode: &str) {
        tx.execute(
            "INSERT INTO es_chat_hist (chat_id, at, mode) VALUES (?1, ?2, ?3)",
            rusqlite::params![chat, at, mode],
        )
        .unwrap();
    }
    db.write(|tx| {
        hist(tx, "p", hour(0), r#"{"enabled": true, "window": null}"#);
        hist(tx, "p", hour(6), r#"{"enabled": false}"#);
        hist(
            tx,
            "w",
            hour(0),
            r#"{"enabled": true, "window": {"from": "19:00", "to": "23:00"}}"#,
        );
        hist(
            tx,
            "m",
            hour(0),
            r#"{"enabled": true, "window": {"from": "22:00", "to": "02:00"}}"#,
        );
        hist(
            tx,
            "o",
            hour(0),
            &format!(
                r#"{{"enabled": true, "window": null, "offUntil": {}}}"#,
                hour(5)
            ),
        );
        hist(
            tx,
            "n",
            hour(0),
            r#"{"enabled": true, "everyChat": false, "window": null}"#,
        );
        chat_hist(tx, "c-on", hour(0), "on");
        chat_hist(tx, "c-off", hour(0), "off");
        Ok::<(), rusqlite::Error>(())
    })
    .unwrap();
    type Row = (&'static str, &'static str, &'static str, i64, bool);
    let rows: Vec<Row> = vec![
        (
            "nothing recorded yet: nothing that arrived then is on",
            "q",
            "c1",
            hour(3),
            false,
        ),
        ("on when it arrived", "p", "c1", hour(3), true),
        (
            "only chosen chats: a chat that follows",
            "n",
            "c1",
            hour(3),
            false,
        ),
        (
            "only chosen chats: one set to on",
            "n",
            "c-on",
            hour(3),
            true,
        ),
        (
            "a switch carried over from the session before holds from the chat's start",
            "p",
            "c-carried",
            hour(3),
            false,
        ),
        (
            "the record in force at the moment is what counts",
            "p",
            "c1",
            hour(5),
            true,
        ),
        ("off by the time it arrived", "p", "c1", hour(9), false),
        (
            "outside the hours when it arrived",
            "w",
            "c1",
            hour(12),
            false,
        ),
        (
            "inside the hours when it arrived",
            "w",
            "c1",
            hour(20),
            true,
        ),
        (
            "a window across midnight, inside it",
            "m",
            "c1",
            hour(23),
            true,
        ),
        (
            "a window across midnight, after midnight",
            "m",
            "c1",
            hour(25),
            true,
        ),
        (
            "a window across midnight, outside it",
            "m",
            "c1",
            hour(24 + 12),
            false,
        ),
        ("off today when it arrived", "o", "c1", hour(3), false),
        ("back on after off today", "o", "c1", hour(6), true),
        ("the chat's switch off", "p", "c-off", hour(3), false),
        (
            "the chat's switch on although the person is off",
            "p",
            "c-on",
            hour(9),
            true,
        ),
        (
            "a chat on another computer",
            "p",
            "c-remote",
            hour(3),
            false,
        ),
    ];
    db.snapshot(|tx| {
        for (name, profile, chat, at, want) in rows {
            assert_eq!(arrived_active(tx, profile, chat, at, &zone), want, "{name}");
        }
        Ok::<_, rusqlite::Error>(())
    })
    .unwrap();
}

#[test]
fn a_form_is_read_as_every_word_it_can_be_with_its_dictionary_forms_meanings() {
    let table = crate::lexicon::word_table();
    let of = |word: &str| table.readings(word);
    // A form of a verb carries what form it is; what it means is its dictionary form's.
    let tengas = of("tengas");
    assert_eq!(tengas[0].lemma, "tener");
    assert_eq!(tengas[0].pos, "verb");
    assert!(tengas[0].senses.iter().any(|s| s.contains("to hold")));
    // "lista" is both the feminine of "listo" and a list.
    let lista = of("lista");
    let lemmas: Vec<&str> = lista.iter().map(|r| r.lemma.as_str()).collect();
    assert!(
        lemmas.contains(&"listo") && lemmas.contains(&"lista"),
        "{lemmas:?}"
    );
    assert!(lista
        .iter()
        .all(|r| !r.senses.is_empty() || r.lemma == "listar"));
    assert!(of("zzzz").is_empty());
}
