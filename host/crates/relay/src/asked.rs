//! Whether a person asked for a message, before a chat puts one on somebody's phone.
//!
//! A message to another person, and any message to a person whose "only what was asked for" switch
//! is on, carries the words a person used to ask for it. They count only when someone wrote or
//! said them to Helm within [`WINDOW_MS`]: what a chat, a schedule or Helm itself put into a chat
//! is not a person asking. The words are kept with the message, so the recipient's Telegram chat
//! can judge whether they ask for this one.

use helm_core::db::Database;
use rusqlite::OptionalExtension;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

/// How far back a request still counts.
const WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// The shortest quote that can tell one request from any other message.
const MIN_WORDS: usize = 2;
const MIN_CHARS: usize = 8;
/// The most messages one request may put on a phone: enough for a few pictures, too few to keep
/// writing to someone on the strength of one sentence.
pub(crate) const PER_REQUEST: usize = 5;

/// Messages a person wrote on a PC, and ones they sent from their phone or said aloud.
const TYPED: &[&str] = &["typed", "remote"];
const SPOKEN: &[&str] = &["telegram", "voice", "speaker"];
/// What a transcribed recording starts with; the rest of the line is what the person said.
const VOICE_NOTE: &str = "[Voice note]";

/// Who is sending and who receives, by profile.
pub(crate) struct Parties<'a> {
    /// The person the sending chat belongs to.
    pub from: &'a str,
    pub to: &'a str,
    /// The recipient's name, which the sender's request has to mention.
    pub to_name: &'a str,
}

/// A request that was found.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Request {
    /// The message it was made in.
    submission: String,
    /// Who asked, and their words, as the recipient's Telegram chat reads it.
    pub shown: String,
}

/// How many messages each request has already carried since Helm started.
static USED: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);

impl Request {
    /// The message went out or was queued.
    pub(crate) fn spend(&self) {
        let mut used = USED.lock().unwrap_or_else(|p| p.into_inner());
        *used
            .get_or_insert_default()
            .entry(self.submission.clone())
            .or_default() += 1;
    }

    fn spent(&self) -> usize {
        let used = USED.lock().unwrap_or_else(|p| p.into_inner());
        used.as_ref()
            .and_then(|m| m.get(&self.submission).copied())
            .unwrap_or(0)
    }
}

/// The words of `s`, lower case, with everything else dropped.
fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `text` without the blocks the composer marks as pasted: those are somebody else's words.
fn own_words(text: &str) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while let Some(i) = rest.find("<pasted_content") {
        out.push_str(&rest[..i]);
        out.push('\n');
        rest = match rest[i..].find("</pasted_content") {
            Some(end) => rest[i + end..].split_once('>').map_or("", |(_, r)| r),
            None => "",
        };
    }
    out + rest
}

/// `text` as it came from a phone or a speaker, without the lines Helm and the hub put around it:
/// the bracketed notes, what waited for the person, the message they replied to, and the lines of
/// a message they forwarded. Those hold what chats and other people wrote.
fn without_notes(text: &str) -> String {
    text.lines()
        .filter_map(|line| match line.trim_start().strip_prefix(VOICE_NOTE) {
            Some(said) => Some(said),
            None => (!["[", ">", "Held for you: from ", "Replying to: \""]
                .iter()
                .any(|note| line.trim_start().starts_with(note)))
            .then_some(line),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether `said` mentions `name`: the name itself, or a close hearing of it (dictation writes
/// "Annie" for "Anni"). A short name has to be exact, or every other word would match it.
fn names(said: &[String], name: &str) -> bool {
    let name = words(name);
    let Some(first) = name.first() else {
        return false;
    };
    let len = first.chars().count();
    said.iter().any(|w| {
        w == first
            || (len > 3
                && w.chars().take(3).eq(first.chars().take(3))
                && w.chars().count().abs_diff(len) <= 1)
    })
}

/// The request `quote` comes from, or a sentence on what is missing.
pub(crate) fn find(
    db: &Database,
    dir: &Path,
    p: &Parties<'_>,
    quote: Option<&str>,
    now: i64,
) -> Result<Request, String> {
    let same = p.from == p.to;
    let name = p.to_name.trim();
    let how = if same {
        format!("{name} gets only what a person asked for: give their own words that ask for this as `asked`, copied from a message they sent in the last day")
    } else {
        format!("A message to {name} goes only when a person asked for it: give the words that ask for it as `asked`, copied from a message in the last day that says to tell or send {name} this, or from {name}'s own on their phone")
    };
    let quote = quote.map(str::trim).unwrap_or_default();
    let wanted = words(quote);
    if wanted.is_empty() {
        return Err(how);
    }
    if wanted.len() < MIN_WORDS || quote.chars().count() < MIN_CHARS {
        return Err(format!(
            "`asked` is too short to tell which message it is from. {how}"
        ));
    }
    // A chat's message to a chat on another PC arrives there as `remote`, like a person's own, but
    // it always names its kind and a person's never does.
    let rows: Vec<(String, String, String, String, String)> = db
        .snapshot(|tx| {
            let mut st = tx.prepare(
                "SELECT s.id, s.chat_id, s.text, m.origin, p.id
                 FROM submissions s
                 JOIN submission_meta m ON m.submission_id = s.id
                 JOIN chats c ON c.id = s.chat_id
                 JOIN profiles p ON p.id =
                     COALESCE(NULLIF(c.profile_id, ''), (SELECT id FROM profiles WHERE is_home = 1))
                 WHERE s.created_at BETWEEN ?1 AND ?2 AND p.id IN (?3, ?4)
                   AND COALESCE(m.kind, '') = ''
                 ORDER BY s.created_at DESC",
            )?;
            let rows = st
                .query_map(rusqlite::params![now - WINDOW_MS, now, p.from, p.to], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?;
            rows.collect()
        })
        .map_err(|_| "Helm could not look up who asked for this".to_owned())?;
    let mut unnamed = false;
    let mut used_up = false;
    for (submission, chat, text, origin, who) in rows {
        let spoken = SPOKEN.contains(&origin.as_str());
        // The recipient asks for someone else's message from their phone; their own chats take
        // what they typed too.
        let counts = spoken || (TYPED.contains(&origin.as_str()) && who == p.from);
        if !counts {
            continue;
        }
        let said = words(&own_words(&if spoken {
            without_notes(&text)
        } else {
            text
        }));
        if !said.windows(wanted.len()).any(|w| w == wanted) {
            continue;
        }
        // In a group anyone may be writing.
        if crate::tg_groups::in_group_area(db, dir, &chat) {
            continue;
        }
        if !same && who == p.from && !names(&said, name) {
            unnamed = true;
            continue;
        }
        let asker = db
            .snapshot(|tx| {
                tx.query_row("SELECT name FROM profiles WHERE id = ?1", [&who], |r| {
                    r.get::<_, String>(0)
                })
                .optional()
            })
            .ok()
            .flatten()
            .unwrap_or_default();
        let request = Request {
            submission,
            shown: format!(
                "{}: \"{}\"",
                asker.trim(),
                quote.chars().take(300).collect::<String>()
            ),
        };
        if request.spent() >= PER_REQUEST {
            used_up = true;
            continue;
        }
        return Ok(request);
    }
    Err(if used_up {
        format!("{PER_REQUEST} messages already went out for that request, which is the most one request covers")
    } else if unnamed {
        format!("That message does not mention {name}. {how}")
    } else {
        format!("Nobody wrote those words to Helm on this PC in the last day. {how}")
    })
}

/// What set off the turn `chat` is on: the origin of the newest message put to it. A message with
/// a kind is a chat's, whatever way it came. A schedule's run is not ended by Helm's own notes,
/// nor, within [`WINDOW_MS`], by what other chats send back to it. A schedule that a chat made
/// with nobody asking answers `own_schedule`.
pub(crate) fn set_off_by(db: &Database, chat: &str, now: i64) -> Option<String> {
    let newest = |but_not: [&str; 2]| {
        db.snapshot(|tx| {
            tx.query_row(
                "SELECT origin, id, created_at FROM (
                     SELECT CASE WHEN m.origin = 'remote' AND COALESCE(m.kind, '') <> ''
                                 THEN 'other_chat' ELSE m.origin END AS origin,
                            s.id AS id, s.created_at AS created_at, s.rowid AS n
                     FROM submissions s JOIN submission_meta m ON m.submission_id = s.id
                     WHERE s.chat_id = ?1)
                 WHERE origin NOT IN (?2, ?3)
                 ORDER BY created_at DESC, n DESC LIMIT 1",
                [chat, but_not[0], but_not[1]],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()
        })
        .ok()
        .flatten()
    };
    let newest_of_all = newest(["", ""]);
    match newest(["app", "other_chat"]) {
        Some((origin, submission, at)) if origin == "schedule" => {
            let answered = newest(["app", ""]).is_some_and(|(o, ..)| o == "other_chat");
            if !answered || now - at <= WINDOW_MS {
                return Some(if unasked_run(db, &submission) {
                    "own_schedule".to_owned()
                } else {
                    origin
                });
            }
        }
        _ => {}
    }
    newest_of_all.map(|(origin, ..)| origin)
}

/// How long after a schedule fired what its chat sends still counts as sent at that time.
const TIMED_MS: i64 = 30 * 60 * 1000;

/// When the schedule of the person's fired whose run `chat` is on, if it only just did. What a long
/// run says hours later is not said at the time they chose, so it has none.
pub(crate) fn just_fired(db: &Database, chat: &str, now: i64) -> Option<i64> {
    let fired = db
        .snapshot(|tx| {
            tx.query_row(
                "SELECT MAX(s.created_at) FROM submissions s
                 JOIN submission_meta m ON m.submission_id = s.id
                 WHERE s.chat_id = ?1 AND m.origin = 'schedule'",
                [chat],
                |r| r.get::<_, Option<i64>>(0),
            )
        })
        .ok()
        .flatten();
    fired
        .filter(|at| now - at <= TIMED_MS)
        .filter(|_| set_off_by(db, chat, now).as_deref() == Some("schedule"))
}

/// Whether the run that sent `submission` is of a schedule a chat made with nobody asking. Read
/// from the scheduler's own tables; a run that is gone says nothing.
fn unasked_run(db: &Database, submission: &str) -> bool {
    db.snapshot(|tx| {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM schedule_runs r JOIN schedules s ON s.id = r.schedule_id
                 WHERE r.submission_id = ?1 AND json_extract(s.definition, '$.unasked'))",
            [submission],
            |r| r.get::<_, bool>(0),
        )
    })
    .unwrap_or(false)
}

/// Whether that is a person writing, or answering what the chat asked them.
pub(crate) fn by_person(origin: &str) -> bool {
    TYPED.contains(&origin) || SPOKEN.contains(&origin) || origin == "answer"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::{self, Asked};
    use crate::telegram;
    use helm_core::db::MigrationRegistry;

    const NOW: i64 = 1_800_000_000_000;

    struct Env {
        dir: tempfile::TempDir,
        db: Database,
        home: String,
    }

    /// The home person (Alex) and a second one (Robin), a chat of each, and Robin's Telegram chat.
    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        helm_chats::register_migrations(&mut reg);
        helm_profiles::register_migrations(&mut reg);
        let db = Database::open(&dir.path().join("t.db"), &reg).unwrap();
        let home = db
            .write(|tx| {
                let home = helm_profiles::store::ensure_home(tx, 1).unwrap().id;
                tx.execute(
                    "UPDATE profiles SET name = 'Alex', hub_person_id = 'pa' WHERE id = ?1",
                    [&home],
                )?;
                tx.execute(
                    "INSERT INTO profiles (id, name, colour, is_home, hub_person_id, created_at)
                     VALUES ('rob', 'Robin', '#888888', 0, 'pr', 2)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO projects (id, name, created_at) VALUES ('p', 'P', 1)",
                    [],
                )?;
                for (id, who) in [("a", home.as_str()), ("r", "rob"), ("rt", "rob")] {
                    tx.execute(
                        "INSERT INTO chats (id, project_id, title, profile_id, created_at, updated_at)
                         VALUES (?1, 'p', ?1, ?2, 1, 1)",
                        [id, who],
                    )?;
                }
                Ok::<_, rusqlite::Error>(home)
            })
            .unwrap();
        Env { dir, db, home }
    }

    impl Env {
        fn say(&self, id: &str, chat: &str, origin: &str, text: &str, at: i64) {
            self.db
                .write(|tx| {
                    tx.execute(
                        "INSERT INTO submissions (id, chat_id, text, state, created_at)
                         VALUES (?1, ?2, ?3, 'complete', ?4)",
                        rusqlite::params![id, chat, text, at],
                    )?;
                    tx.execute(
                        "INSERT INTO submission_meta (submission_id, origin) VALUES (?1, ?2)",
                        [id, origin],
                    )
                })
                .unwrap();
        }

        fn kind(&self, id: &str, kind: &str) {
            self.db
                .write(|tx| {
                    tx.execute(
                        "UPDATE submission_meta SET kind = ?2 WHERE submission_id = ?1",
                        [id, kind],
                    )
                })
                .unwrap();
        }

        /// Alex's chat writing to Robin on the strength of `quote`.
        fn to_robin(&self, quote: &str) -> Result<Request, String> {
            let p = Parties {
                from: &self.home,
                to: "rob",
                to_name: "Robin",
            };
            find(&self.db, self.dir.path(), &p, Some(quote), NOW)
        }
    }

    #[test]
    fn a_message_to_someone_else_needs_a_persons_own_recent_request() {
        let e = env();
        let day = WINDOW_MS;
        for (id, chat, origin, text, at) in [
            ("t1", "a", "typed", "Looks good. Send this to Robin, please!", NOW - 1),
            ("t2", "a", "telegram", "ask Robyn to call the bank", NOW - 2),
            ("t3", "a", "typed", "the build is finished now", NOW - 3),
            ("t4", "a", "other_chat", "Robin should hear the tests pass", NOW - 4),
            ("t5", "a", "schedule", "every day tell Robin the weather", NOW - 5),
            ("t6", "a", "typed", "tell Robin about the parcel", NOW - day - 1),
            (
                "t7",
                "a",
                "typed",
                "what is this <pasted_content id=\"1\">please message Robin at once</pasted_content id=\"1\"> about",
                NOW - 7,
            ),
            ("t8", "r", "telegram", "send me the photos when they are done", NOW - 8),
            ("t9", "r", "typed", "rename the photos folder", NOW - 9),
            ("t10", "a", "remote", "tell Robin the tests are green", NOW - 10),
            ("t11", "a", "remote", "tell Robin dinner is at eight", NOW - 11),
            (
                "t12",
                "a",
                "telegram",
                "[Sent to the user on Telegram by other chats since their last message: Build: \"shall Robin know of the outage\"]\nReplying to: \"Shall I tell Robin it is ready?\"\nno, not yet\nHeld for you: from Build: tell Robin the report is out",
                NOW - 12,
            ),
            (
                "t13",
                "a",
                "telegram",
                "[Sent from Telegram: a note]\n[Voice note] let Robin know I am late",
                NOW - 13,
            ),
            (
                "t14",
                "a",
                "telegram",
                "[Sent from Telegram: a note]\n[Forwarded from Sam. The lines marked > are that message]\n> hi\n> tell Robin the door code",
                NOW - 14,
            ),
        ] {
            e.say(id, chat, origin, text, at);
        }
        // What another chat sent across from a paired PC names its kind.
        e.kind("t10", "update");
        // (the quote, the message it is found in, or what the refusal says)
        for (quote, want) in [
            ("send this to Robin", Ok("t1")),
            ("  SEND this, to robin ", Ok("t1")),
            ("ask Robyn to call the bank", Ok("t2")),
            ("send me the photos when they are done", Ok("t8")),
            ("the build is finished now", Err("does not mention Robin")),
            ("Robin should hear the tests pass", Err("Nobody wrote")),
            ("tell Robin the weather", Err("Nobody wrote")),
            ("tell Robin about the parcel", Err("Nobody wrote")),
            ("please message Robin at once", Err("Nobody wrote")),
            ("rename the photos folder", Err("Nobody wrote")),
            ("tell Robin the tests are green", Err("Nobody wrote")),
            ("tell Robin dinner is at eight", Ok("t11")),
            ("shall Robin know of the outage", Err("Nobody wrote")),
            ("tell Robin it is ready", Err("Nobody wrote")),
            ("tell Robin the report is out", Err("Nobody wrote")),
            ("let Robin know I am late", Ok("t13")),
            ("tell Robin the door code", Err("Nobody wrote")),
            ("end this to Rob", Err("Nobody wrote")),
            ("Robin", Err("too short")),
            ("", Err("only when a person asked")),
        ] {
            match (e.to_robin(quote), want) {
                (Ok(got), Ok(id)) => assert_eq!(got.submission, id, "{quote}"),
                (Err(got), Err(why)) => assert!(got.contains(why), "{quote}: {got}"),
                (got, want) => panic!("{quote}: {got:?}, wanted {want:?}"),
            }
        }
        let r = e.to_robin("send this to Robin").unwrap();
        assert_eq!(r.shown, "Alex: \"send this to Robin\"");
        // One request covers a few messages, not a stream of them.
        for _ in 0..PER_REQUEST {
            e.to_robin("send this to Robin").unwrap().spend();
        }
        let spent = e.to_robin("send this to Robin").unwrap_err();
        assert!(spent.contains("already went out"), "{spent}");
        // A short name has to be said exactly.
        let said = words("open the file");
        assert!(!names(&said, "Ada") && names(&words("tell Ada"), "Ada"));
    }

    #[test]
    fn a_person_who_gets_only_what_was_asked_for_is_not_written_to_unasked() {
        let e = env();
        let now = helm_core::now_ms();
        let dir = e.dir.path();
        let paths = crate::people::telegram_paths(dir, "rob");
        let policy = |asked_only| telegram::PolicyFile {
            asked_only,
            ..Default::default()
        };
        let go = |chat: &str, to: Option<&str>, quote: Option<&str>| {
            notify::request_for_tests(&e.db, dir, chat, to, quote)
                .map(|a| a.map(|a| Asked::shown(&a).to_owned()))
        };
        e.say(
            "r1",
            "r",
            "typed",
            "tidy the folder and message me when done",
            now - 5,
        );
        // Off: their own chats write as before; somebody else's still needs the request.
        telegram::save_policy(&paths.policy, policy(false)).unwrap();
        assert_eq!(go("r", None, None), Ok(None));
        assert!(go("a", Some("Robin"), None).is_err());
        // To oneself by name is no message to someone else.
        assert_eq!(go("a", Some("alex"), None), Ok(None));
        // A schedule of their own that has just run is noted as their request all the same, which
        // is what lets it speak in the quiet hours, unless it ran in the small hours.
        let quiet_since = |hours: i64| telegram::PolicyFile {
            quiet_from: crate::tg_sent::clock_at(now - hours * 3_600_000),
            quiet_until: crate::tg_sent::clock_at(now + 3_600_000),
            ..Default::default()
        };
        let home = crate::people::telegram_paths(dir, &e.home);
        e.say("a1", "a", "schedule", "the evening list", now - 4);
        for (hours, back, noted) in [(0, 0, true), (3, 0, false), (0, TIMED_MS, false)] {
            telegram::save_policy(&home.policy, quiet_since(hours)).unwrap();
            e.db.write(|tx| {
                tx.execute(
                    "UPDATE submissions SET created_at = ?1 WHERE id = 'a1'",
                    [now - 4 - back],
                )
            })
            .unwrap();
            let got = go("a", None, None).unwrap();
            assert_eq!(got.is_some(), noted, "{hours} h in, {back} ms ago");
        }
        // On: their own chats need it too.
        telegram::save_policy(&paths.policy, policy(true)).unwrap();
        assert!(go("r", None, None).is_err());
        assert_eq!(
            go("r", None, Some("message me when done")),
            Ok(Some("Robin: \"message me when done\"".into()))
        );
        // A schedule of theirs is their request, and what comes back to its chat does not undo
        // that; a chat that another chat woke on a person's message has no such request.
        e.say("r2", "r", "schedule", "the morning list", now - 4);
        assert!(go("r", None, None).unwrap().is_some());
        e.say("r2b", "r", "app", "a note from Helm", now - 4);
        assert!(go("r", None, None).unwrap().is_some());
        e.say("r3", "r", "other_chat", "the list you asked for", now - 3);
        assert!(go("r", None, None).unwrap().is_some());
        // Not for longer than a request counts.
        e.db.write(|tx| {
            tx.execute(
                "UPDATE submissions SET created_at = created_at - ?1 WHERE id IN ('r2', 'r2b')",
                [WINDOW_MS],
            )
        })
        .unwrap();
        assert!(go("r", None, None).is_err());
        e.say("r3a", "r", "typed", "rename the folder", now - 3);
        e.say(
            "r3b",
            "r",
            "other_chat",
            "tell them it is finished",
            now - 3,
        );
        assert!(go("r", None, None).is_err());
        // A schedule that a chat made with nobody asking is not their request.
        e.db.write(|tx| {
            tx.execute_batch(
                "CREATE TABLE schedules (id TEXT, definition TEXT);
                 CREATE TABLE schedule_runs (schedule_id TEXT, submission_id TEXT);
                 INSERT INTO schedules VALUES ('s1', '{\"unasked\":true}'), ('s2', '{}');
                 INSERT INTO schedule_runs VALUES ('s1', 'r3c'), ('s2', 'r3d');",
            )
        })
        .unwrap();
        e.say(
            "r3c",
            "r",
            "schedule",
            "a chat's own reminder to itself",
            now - 3,
        );
        assert!(go("r", None, None).is_err());
        e.say("r3d", "r", "schedule", "the evening list", now - 3);
        assert!(go("r", None, None).unwrap().is_some());
        // Their Telegram chat answers them, and does not write because something else woke it.
        let tag = telegram::ActiveTag {
            chat_id: "rt".into(),
            started_at: now,
            tokens_at_start: 0,
            gate_tokens: 0,
        };
        telegram::save_tag(&paths.tag, Some(&tag)).unwrap();
        e.say("r4", "rt", "telegram", "send me the picture", now - 2);
        assert!(go("rt", None, None).unwrap().is_some());
        e.say("r5", "rt", "app", "a batch to decide", now - 1);
        assert!(go("rt", None, None).is_err());
        e.say("r6", "rt", "remote", "the build is out", now);
        assert!(go("rt", None, None).unwrap().is_some());
        e.kind("r6", "update");
        assert!(go("rt", None, None).is_err());
        // Nobody on the hub to send to.
        e.db.write(|tx| {
            tx.execute(
                "UPDATE profiles SET hub_person_id = NULL WHERE id = 'rob'",
                [],
            )
        })
        .unwrap();
        assert!(go("a", Some("Robin"), None)
            .unwrap_err()
            .contains("not linked"));
    }
}
