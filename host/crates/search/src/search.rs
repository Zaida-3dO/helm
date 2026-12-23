//! Running a search: title matches first, then ranked text hits, one per chat; the viewer's own
//! chats on this PC lead, then theirs on the household's other PCs, then everyone else's here.

use crate::query::{fts_expression, words};
use crate::rank::{score, snippet};
use crate::remote;
use crate::signals::{boost, decayed, Facts};
use crate::types::*;
use helm_core::db::Database;
use helm_ipc::ApiError;
use rusqlite::{params, Transaction};
use std::collections::{HashMap, HashSet};

/// Text hits read from the index before they are reduced to one per chat (chats section 15 item 3).
pub const MAX_TEXT_HITS: i64 = 1_000;
/// Text results kept after ranking.
pub const KEEP_TEXT: usize = 60;
/// Title matches listed.
pub const KEEP_TITLES: usize = 30;
/// Title matches re-ranked by the boost before the cut to [`KEEP_TITLES`] (newest first on ties).
pub const TITLE_CANDIDATES: usize = 200;

struct TextHit {
    message_id: i64,
    chat_id: String,
    text: String,
    score: f64,
    title: String,
    project: String,
}

struct TitleHit {
    chat_id: String,
    title: String,
    project: String,
}

fn sql(e: rusqlite::Error) -> ApiError {
    ApiError::internal(e.to_string())
}

pub fn run(db: &Database, args: &SearchArgs, now_ms: i64) -> Result<SearchResult, ApiError> {
    let query = args.query.trim();
    if query.len() > MAX_QUERY_BYTES {
        return Err(ApiError::bad_args("The search is too long."));
    }
    if query.is_empty() {
        return Ok(SearchResult { hits: Vec::new() });
    }
    let ws = words(query);
    let fts = fts_expression(&ws);
    let project = args.project_id.as_deref();
    let current = args.current_project_id.as_deref();
    let (titles, texts, mine, elsewhere) = db
        .snapshot(|tx| {
            let titles = title_hits(tx, query, args.archived, project, current, now_ms)?;
            let texts = match &fts {
                Some(f) => text_hits(tx, f, args.archived, project, current, now_ms)?,
                None => Vec::new(),
            };
            let who = viewer(tx);
            let mine = own_chats(tx, &who)?;
            let elsewhere = remote::hits(tx, query, &ws, args.archived, project, &who)?;
            Ok::<_, rusqlite::Error>((titles, texts, mine, elsewhere))
        })
        .map_err(sql)?;
    Ok(SearchResult {
        hits: in_tiers(combine(titles, texts, &ws), mine, elsewhere),
    })
}

/// Whose chats lead the results.
pub(crate) enum Who {
    /// Every profile is shown (or the install has none): every chat counts as the viewer's own.
    Everyone,
    /// One profile is shown: its chats here, and those of its household person on other PCs.
    Profile { id: String, person: Option<String> },
}

/// The profile the window shows (the home profile when none was chosen), as the sidebar reads it.
fn viewer(conn: &rusqlite::Connection) -> Who {
    let chosen =
        helm_core::prefs::read(conn, "activeProfile").and_then(|v| v.as_str().map(str::to_owned));
    let id = match chosen {
        Some(id) if id == "all" => return Who::Everyone,
        Some(id) => Some(id),
        None => conn
            .query_row("SELECT id FROM profiles WHERE is_home = 1", [], |r| {
                r.get::<_, String>(0)
            })
            .ok(),
    };
    let Some(id) = id else {
        return Who::Everyone;
    };
    // A profile that is gone (or an install without the profiles table) leads with no one.
    match conn.query_row(
        "SELECT hub_person_id FROM profiles WHERE id = ?1",
        [&id],
        |r| r.get::<_, Option<String>>(0),
    ) {
        Ok(person) => Who::Profile { id, person },
        Err(_) => Who::Everyone,
    }
}

/// The chats here that belong to the viewer's profile or are shared with it; `None` when every
/// chat counts.
fn own_chats(tx: &Transaction<'_>, who: &Who) -> rusqlite::Result<Option<HashSet<String>>> {
    let Who::Profile { id, .. } = who else {
        return Ok(None);
    };
    let mut st = tx.prepare_cached(
        "SELECT id FROM chats WHERE profile_id = ?1
         UNION SELECT chat_id FROM chat_shares WHERE profile_id = ?1",
    )?;
    let ids = st.query_map([id], |r| r.get::<_, String>(0))?;
    Ok(Some(ids.collect::<rusqlite::Result<_>>()?))
}

/// The viewer's chats on this PC first, then theirs on the household's other PCs, then everyone
/// else's chats here. Within each part the order the hits came in stands (titles, then text).
fn in_tiers(
    here: Vec<SearchHit>,
    mine: Option<HashSet<String>>,
    elsewhere: Vec<SearchHit>,
) -> Vec<SearchHit> {
    let (own, others): (Vec<_>, Vec<_>) = here
        .into_iter()
        .partition(|h| mine.as_ref().is_none_or(|m| m.contains(&h.chat_id)));
    own.into_iter().chain(elsewhere).chain(others).collect()
}

/// The facts the boost reads, as columns after `c.id`: pinned, status, project, opens, opens time.
/// A chat's project is the one it is shown under (its board), else the folder it runs in.
const FACT_COLUMNS: &str = "c.pinned, c.status, COALESCE(g.project_id, c.project_id), COALESCE(o.opens, 0.0), COALESCE(o.updated_at, 0)";
const FACT_JOIN: &str = "LEFT JOIN search_opens o ON o.chat_id = c.id";
/// The project a chat is shown under, when it is not the folder it runs in.
const GROUP_JOIN: &str = "LEFT JOIN chat_groups g ON g.chat_id = c.id";

fn facts(
    r: &rusqlite::Row<'_>,
    first: usize,
    current: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<Facts> {
    let pinned: i64 = r.get(first)?;
    let status: String = r.get(first + 1)?;
    let project: String = r.get(first + 2)?;
    let opens: f64 = r.get(first + 3)?;
    let at: i64 = r.get(first + 4)?;
    Ok(Facts {
        pinned: pinned != 0,
        running: matches!(status.as_str(), "starting" | "running" | "stopping"),
        current_project: current == Some(project.as_str()),
        decayed_opens: decayed(opens, at, now_ms),
    })
}

/// The session a hit is reported under: the newest of the matched chat's roll-over stack when it
/// has one — every older session reads as part of that one chat, so a stack must not fill the
/// results (or double-count in them) once per session. Opening any hit lands on that successor.
const STACK_TAIL_JOIN: &str =
    "LEFT JOIN chats t ON t.stack_id = c.stack_id AND t.next_session_id IS NULL";

fn title_hits(
    tx: &Transaction<'_>,
    query: &str,
    archived: bool,
    project: Option<&str>,
    current: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<Vec<TitleHit>> {
    let needle = query.to_lowercase();
    let sql = format!(
        "SELECT COALESCE(t.id, c.id), c.title, COALESCE(t.title, c.title), p.name, {FACT_COLUMNS}
         FROM chats c {STACK_TAIL_JOIN} {GROUP_JOIN}
         JOIN projects p ON p.id = COALESCE(g.project_id, c.project_id) {FACT_JOIN}
         WHERE c.side_source_id IS NULL AND (?1 OR c.archived = 0)
           AND (?2 IS NULL OR COALESCE(g.project_id, c.project_id) = ?2)
         ORDER BY c.updated_at DESC, c.id"
    );
    let mut st = tx.prepare_cached(&sql)?;
    let mut rows = st.query(params![archived, project])?;
    let mut out: Vec<(f64, TitleHit)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    while let Some(r) = rows.next()? {
        let title: String = r.get(1)?;
        if !title.to_lowercase().contains(&needle) {
            continue;
        }
        // The stack reports once, under its successor: skip the other sessions' rows.
        let chat_id: String = r.get(0)?;
        if !seen.insert(chat_id.clone()) {
            continue;
        }
        let b = boost(facts(r, 4, current, now_ms)?);
        out.push((
            b,
            TitleHit {
                chat_id,
                title: r.get(2)?,
                project: r.get(3)?,
            },
        ));
        if out.len() == TITLE_CANDIDATES {
            break;
        }
    }
    // Stable: equal boosts keep the newest-first order they were read in.
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    Ok(out.into_iter().take(KEEP_TITLES).map(|(_, h)| h).collect())
}

/// The best message of each chat, best chat first.
fn text_hits(
    tx: &Transaction<'_>,
    fts: &str,
    archived: bool,
    project: Option<&str>,
    current: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<Vec<TextHit>> {
    let sql = format!(
        "SELECT s.message_id, COALESCE(t.id, s.chat_id), s.text, bm25(message_search), c.updated_at, COALESCE(t.title, c.title), p.name, {FACT_COLUMNS}
         FROM message_search f
         JOIN chat_search_source s ON s.message_id = f.rowid
         JOIN chats c ON c.id = s.chat_id {STACK_TAIL_JOIN} {GROUP_JOIN}
         JOIN projects p ON p.id = COALESCE(g.project_id, c.project_id) {FACT_JOIN}
         WHERE message_search MATCH ?1 AND (?2 OR s.archived = 0)
           AND (?3 IS NULL OR COALESCE(g.project_id, c.project_id) = ?3)
         ORDER BY bm25(message_search) LIMIT ?4"
    );
    let mut st = tx.prepare_cached(&sql)?;
    let rows = st.query_map(params![fts, archived, project, MAX_TEXT_HITS], |r| {
        let bm25: f64 = r.get(3)?;
        let updated: i64 = r.get(4)?;
        Ok(TextHit {
            message_id: r.get(0)?,
            // Keyed and reported under the stack's successor, so one chat counts once however
            // many of its sessions match.
            chat_id: r.get(1)?,
            text: r.get(2)?,
            // Multiplied by (1 + B); B is never added.
            score: score(-bm25, updated, now_ms) * (1.0 + boost(facts(r, 7, current, now_ms)?)),
            title: r.get(5)?,
            project: r.get(6)?,
        })
    })?;
    let mut best: HashMap<String, TextHit> = HashMap::new();
    for h in rows {
        let h = h?;
        match best.get(&h.chat_id) {
            Some(cur) if cur.score >= h.score => {}
            _ => {
                best.insert(h.chat_id.clone(), h);
            }
        }
    }
    let mut out: Vec<TextHit> = best.into_values().collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.chat_id.cmp(&b.chat_id))
    });
    Ok(out)
}

fn combine(titles: Vec<TitleHit>, texts: Vec<TextHit>, words: &[String]) -> Vec<SearchHit> {
    let by_chat: HashMap<&str, &TextHit> = texts.iter().map(|t| (t.chat_id.as_str(), t)).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut hits = Vec::new();
    for t in &titles {
        seen.insert(t.chat_id.clone());
        let text = by_chat.get(t.chat_id.as_str());
        hits.push(SearchHit {
            chat_id: t.chat_id.clone(),
            title: t.title.clone(),
            project: t.project.clone(),
            message_id: text.map(|h| h.message_id.to_string()),
            snippet: text.map(|h| snippet(&h.text, words)).unwrap_or_default(),
            title_only: text.is_none(),
            device: None,
        });
    }
    for h in texts
        .iter()
        .filter(|h| !seen.contains(&h.chat_id))
        .take(KEEP_TEXT)
    {
        hits.push(SearchHit {
            chat_id: h.chat_id.clone(),
            title: h.title.clone(),
            project: h.project.clone(),
            message_id: Some(h.message_id.to_string()),
            snippet: snippet(&h.text, words),
            title_only: false,
            device: None,
        });
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::db::MigrationRegistry;

    pub(crate) fn db() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        helm_chats::register_migrations(&mut reg);
        crate::register_migrations(&mut reg);
        let db = Database::open(&dir.path().join("t.db"), &reg).unwrap();
        // Where a chat is shown, when it is not its folder (the projects crate's table).
        db.write(|tx| {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS chat_groups (chat_id TEXT PRIMARY KEY, project_id TEXT NOT NULL)",
            )
        })
        .unwrap();
        (dir, db)
    }

    /// A chat in folder `cwd` with the given title, last updated at `updated`, and messages.
    fn chat(
        db: &Database,
        cwd: &str,
        title: &str,
        updated: i64,
        msgs: &[(&str, &str, i64)],
    ) -> String {
        chat_as(db, None, cwd, title, updated, msgs)
    }

    /// [`chat`] under a chosen id, for a test that must not depend on how random ids sort.
    fn chat_as(
        db: &Database,
        fixed_id: Option<&str>,
        cwd: &str,
        title: &str,
        updated: i64,
        msgs: &[(&str, &str, i64)],
    ) -> String {
        db.write(|tx| {
            let mut id = helm_chats::store::create_chat(tx, cwd, None, None, updated)?;
            if let Some(f) = fixed_id {
                // Nothing refers to the new chat yet, so its id can be swapped before messages go in.
                tx.execute("UPDATE chats SET id = ?1 WHERE id = ?2", [f, id.as_str()])?;
                id = f.to_owned();
            }
            tx.execute(
                "UPDATE chats SET title = ?1, updated_at = ?2 WHERE id = ?3",
                params![title, updated, id],
            )?;
            for (i, (role, text, active)) in msgs.iter().enumerate() {
                tx.execute(
                    "INSERT INTO messages(chat_id, source_key, role, text, timestamp, active)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id, format!("k{i}"), role, text, updated, active],
                )?;
            }
            Ok::<_, rusqlite::Error>(id)
        })
        .unwrap()
    }

    fn args(q: &str) -> SearchArgs {
        SearchArgs {
            query: q.into(),
            project_id: None,
            archived: false,
            current_project_id: None,
        }
    }

    const NOW: i64 = 2_000_000_000_000;

    fn ids(r: &SearchResult) -> Vec<&str> {
        r.hits.iter().map(|h| h.title.as_str()).collect()
    }

    #[test]
    fn text_hits_match_prefixes_and_are_one_per_chat() {
        let (_d, db) = db();
        chat(
            &db,
            "C:/a",
            "Login work",
            NOW,
            &[
                ("user", "please fix the login form", 1),
                ("assistant", "login form fixed", 1),
            ],
        );
        chat(&db, "C:/a", "Other", NOW, &[("user", "nothing here", 1)]);
        let r = run(&db, &args("logi fo"), NOW).unwrap();
        assert_eq!(
            ids(&r),
            ["Login work"],
            "prefix words, ANDed, one hit for the chat"
        );
        assert!(!r.hits[0].title_only);
        assert!(r.hits[0].snippet.to_lowercase().contains("login"));
        assert!(r.hits[0].message_id.is_some());
    }

    #[test]
    fn all_words_must_match() {
        let (_d, db) = db();
        chat(&db, "C:/a", "A", NOW, &[("user", "alpha beta", 1)]);
        chat(&db, "C:/a", "B", NOW, &[("user", "alpha gamma", 1)]);
        assert_eq!(ids(&run(&db, &args("alpha beta"), NOW).unwrap()), ["A"]);
    }

    #[test]
    fn title_matches_come_first_and_are_labelled_when_the_chat_has_no_matching_text() {
        let (_d, db) = db();
        chat(
            &db,
            "C:/a",
            "Unrelated",
            NOW,
            &[("user", "the zebra crossing", 1)],
        );
        chat(
            &db,
            "C:/a",
            "Zebra plans",
            NOW - 1000,
            &[("user", "nothing", 1)],
        );
        let r = run(&db, &args("zebra"), NOW).unwrap();
        assert_eq!(ids(&r), ["Zebra plans", "Unrelated"]);
        assert!(
            r.hits[0].title_only && r.hits[0].message_id.is_none() && r.hits[0].snippet.is_empty()
        );
        assert!(!r.hits[1].title_only);
    }

    #[test]
    fn a_chat_matching_by_title_and_text_is_listed_once_with_its_snippet() {
        let (_d, db) = db();
        chat(
            &db,
            "C:/a",
            "Zebra",
            NOW,
            &[("user", "all about zebra stripes", 1)],
        );
        let r = run(&db, &args("zebra"), NOW).unwrap();
        assert_eq!(r.hits.len(), 1);
        assert!(!r.hits[0].title_only);
        assert!(r.hits[0].snippet.contains("zebra"));
    }

    #[test]
    fn title_match_is_a_case_insensitive_substring_of_the_whole_query() {
        let (_d, db) = db();
        chat(&db, "C:/a", "Fix Login Flow", NOW, &[]);
        assert_eq!(
            ids(&run(&db, &args("login fl"), NOW).unwrap()),
            ["Fix Login Flow"]
        );
        assert!(
            run(&db, &args("flow login"), NOW).unwrap().hits.is_empty(),
            "word order matters for titles"
        );
    }

    #[test]
    fn at_most_30_title_matches_newest_first() {
        let (_d, db) = db();
        for i in 0..35 {
            chat(&db, "C:/a", &format!("note {i}"), NOW - i * 1000, &[]);
        }
        let r = run(&db, &args("note"), NOW).unwrap();
        assert_eq!(r.hits.len(), 30);
        assert_eq!(r.hits[0].title, "note 0");
        assert_eq!(r.hits[29].title, "note 29");
    }

    #[test]
    fn text_results_are_trimmed_to_60() {
        let (_d, db) = db();
        for i in 0..70 {
            chat(
                &db,
                "C:/a",
                &format!("chat {i}"),
                NOW - i,
                &[("user", "common phrase", 1)],
            );
        }
        assert_eq!(run(&db, &args("common"), NOW).unwrap().hits.len(), 60);
    }

    #[test]
    fn a_newer_chat_outranks_an_older_one_with_the_same_text() {
        let (_d, db) = db();
        let week = 7 * 24 * 60 * 60 * 1000;
        // Ties break by chat id, ascending: the older chat gets the lower id, so only the recency
        // boost can put the newer one first.
        chat_as(
            &db,
            Some("chat-a"),
            "C:/a",
            "old",
            NOW - 52 * week,
            &[("user", "the quarterly report", 1)],
        );
        chat_as(
            &db,
            Some("chat-b"),
            "C:/a",
            "new",
            NOW,
            &[("user", "the quarterly report", 1)],
        );
        assert_eq!(
            ids(&run(&db, &args("quarterly"), NOW).unwrap()),
            ["new", "old"]
        );
    }

    #[test]
    fn inactive_branches_side_chats_and_archived_chats_stay_out_unless_asked() {
        let (_d, db) = db();
        chat(&db, "C:/a", "branch", NOW, &[("user", "kiwi abandoned", 0)]);
        let side = chat(&db, "C:/a", "side", NOW, &[("assistant", "kiwi side", 1)]);
        let arch = chat(
            &db,
            "C:/a",
            "archived",
            NOW,
            &[("assistant", "kiwi archived", 1)],
        );
        let main = chat(&db, "C:/a", "main", NOW, &[("assistant", "kiwi main", 1)]);
        db.write(|tx| {
            tx.execute(
                "UPDATE chats SET side_source_id = ?1 WHERE id = ?2",
                [&main, &side],
            )?;
            tx.execute("UPDATE chats SET archived = 1 WHERE id = ?1", [&arch])
        })
        .unwrap();
        assert_eq!(ids(&run(&db, &args("kiwi"), NOW).unwrap()), ["main"]);
        let mut a = args("kiwi");
        a.archived = true;
        let mut got = ids(&run(&db, &a, NOW).unwrap())
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        got.sort();
        assert_eq!(got, ["archived", "main"]);
        // Title search respects the same scopes.
        assert!(run(&db, &args("archived"), NOW).unwrap().hits.is_empty());
        assert!(run(&db, &args("side"), NOW).unwrap().hits.is_empty());
    }

    #[test]
    fn a_roll_over_stack_counts_once_under_its_successor() {
        let (_d, db) = db();
        // One automated family chained like a roll over: two archived sessions and their open
        // successor, all sharing the title and matching the words.
        for (id, arch, next) in [
            ("stk-1", 1, Some("stk-2")),
            ("stk-2", 1, Some("stk-3")),
            ("stk-3", 0, None),
        ] {
            chat_as(
                &db,
                Some(id),
                "C:/a",
                "Fix the speech service",
                NOW,
                &[("user", "restart the listening port", 1)],
            );
            db.write(|tx| {
                tx.execute(
                    "UPDATE chats SET stack_id = 'stk-1', archived = ?2, next_session_id = ?3 WHERE id = ?1",
                    params![id, arch, next],
                )?;
                if id != "stk-1" {
                    tx.execute(
                        "UPDATE chats SET prev_session_id = ?2 WHERE id = ?1",
                        [id, match id { "stk-2" => "stk-1", _ => "stk-2" }],
                    )?;
                }
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap();
        }
        // Title and text alike report the stack once, under the session where the chat lives now.
        for q in ["speech", "restart"] {
            let mut a = args(q);
            a.archived = true;
            let r = run(&db, &a, NOW).unwrap();
            assert_eq!(r.hits.len(), 1, "{q}: one entry per stack");
            assert_eq!(r.hits[0].chat_id, "stk-3");
        }
        // Deleting the tail must not split the report in two. The delete removes the session and
        // clears the forward pointer its predecessor held, so one session of what is left still
        // reads as the stack's newest — and search reports under the same session the Archived
        // sidebar entry shows.
        let refused = db
            .write(|tx| {
                tx.execute("UPDATE chats SET archived = 1 WHERE id = 'stk-3'", [])?;
                Ok::<_, rusqlite::Error>(helm_chats::delete::delete_in_tx(
                    tx,
                    "stk-3",
                    helm_chats::delete::DeleteRule::Archived,
                    NOW,
                ))
            })
            .unwrap();
        assert!(refused.is_ok(), "the archived tail deletes");
        for q in ["speech", "restart"] {
            let mut a = args(q);
            a.archived = true;
            let r = run(&db, &a, NOW).unwrap();
            assert_eq!(r.hits.len(), 1, "{q}: one entry after the tail was deleted");
            assert_eq!(r.hits[0].chat_id, "stk-2", "reported under the new tail");
        }
    }

    #[test]
    fn the_project_filter_applies_to_text_and_titles() {
        let (_d, db) = db();
        chat(&db, "C:/one", "Mango one", NOW, &[("user", "mango", 1)]);
        let two = chat(&db, "C:/two", "Mango two", NOW, &[("user", "mango", 1)]);
        chat(&db, "C:/two", "Mango three", NOW, &[("user", "mango", 1)]);
        let project = |path: &str| -> String {
            db.snapshot(|tx| {
                tx.query_row("SELECT id FROM projects WHERE path = ?1", [path], |r| {
                    r.get(0)
                })
            })
            .unwrap()
        };
        let (one, folder_two) = (project("C:/one"), project("C:/two"));
        // "Mango two" runs in C:/two but is shown under C:/one (as a chat on a board is).
        db.write(|tx| {
            tx.execute(
                "INSERT INTO chat_groups(chat_id, project_id) VALUES (?1, ?2)",
                [&two, &one],
            )
        })
        .unwrap();
        for (filter, want) in [
            (one, vec!["Mango one", "Mango two"]),
            (folder_two, vec!["Mango three"]),
        ] {
            let mut a = args("mango");
            a.project_id = Some(filter);
            let r = run(&db, &a, NOW).unwrap();
            let mut got = ids(&r);
            got.sort();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn tool_output_is_not_searched() {
        let (_d, db) = db();
        chat(
            &db,
            "C:/a",
            "t",
            NOW,
            &[("toolResult", "secretword in output", 1)],
        );
        assert!(run(&db, &args("secretword"), NOW).unwrap().hits.is_empty());
    }

    #[test]
    fn blank_hostile_and_oversized_queries() {
        let (_d, db) = db();
        chat(&db, "C:/a", "plain", NOW, &[("user", "hello world", 1)]);
        assert!(run(&db, &args("   "), NOW).unwrap().hits.is_empty());
        for q in [
            "\"", "\"\"\"", "NEAR(", "a OR", "*", "- &", "(((", "x:y", "a\"b",
        ] {
            run(&db, &args(q), NOW).unwrap_or_else(|e| panic!("{q:?} failed: {e}"));
        }
        let big = "x".repeat(513);
        assert_eq!(run(&db, &args(&big), NOW).unwrap_err().code, "bad_args");
    }

    #[test]
    fn a_pinned_chat_outranks_an_equal_one_and_the_boost_multiplies() {
        let (_d, db) = db();
        let plain = chat(
            &db,
            "C:/a",
            "plain",
            NOW,
            &[("user", "the quarterly report", 1)],
        );
        let pinned = chat(
            &db,
            "C:/a",
            "pinned",
            NOW,
            &[("user", "the quarterly report", 1)],
        );
        let _ = plain;
        db.write(|tx| tx.execute("UPDATE chats SET pinned = 1 WHERE id = ?1", [&pinned]))
            .unwrap();
        assert_eq!(
            ids(&run(&db, &args("quarterly"), NOW).unwrap()),
            ["pinned", "plain"]
        );
    }

    #[test]
    fn running_current_project_and_opens_each_lift_a_chat() {
        // Same text and age; chat "b" gets one boost factor per scenario and must come first.
        for scenario in ["running", "project", "opens"] {
            let (_dir, db) = db();
            let a = chat(&db, "C:/one", "a", NOW, &[("user", "shared phrase", 1)]);
            let b = chat(&db, "C:/two", "b", NOW, &[("user", "shared phrase", 1)]);
            let mut q = args("shared");
            match scenario {
                "running" => {
                    db.write(|tx| {
                        tx.execute("UPDATE chats SET status = 'running' WHERE id = ?1", [&b])
                    })
                    .unwrap();
                }
                "project" => {
                    let p: String = db
                        .snapshot(|tx| {
                            tx.query_row("SELECT project_id FROM chats WHERE id = ?1", [&b], |r| {
                                r.get(0)
                            })
                        })
                        .unwrap();
                    q.current_project_id = Some(p);
                }
                _ => crate::signals::record_open(&db, &b, NOW).unwrap(),
            }
            let _ = a;
            assert_eq!(ids(&run(&db, &q, NOW).unwrap()), ["b", "a"], "{scenario}");
        }
    }

    #[test]
    fn title_matches_are_reranked_by_the_boost_with_newest_first_on_ties() {
        let (_d, db) = db();
        let old = chat(&db, "C:/a", "note old", NOW - 5000, &[]);
        chat(&db, "C:/a", "note new", NOW, &[]);
        chat(&db, "C:/a", "note newer", NOW + 1, &[]);
        db.write(|tx| tx.execute("UPDATE chats SET pinned = 1 WHERE id = ?1", [&old]))
            .unwrap();
        assert_eq!(
            ids(&run(&db, &args("note"), NOW + 1).unwrap()),
            ["note old", "note newer", "note new"]
        );
    }

    #[test]
    fn own_chats_here_lead_then_own_chats_on_other_pcs_then_everyone_elses() {
        let (_d, db) = db();
        let plans = chat(&db, "C:/a", "Ming plans", NOW, &[]);
        let notes = chat(&db, "C:/a", "Ming notes", NOW - 1000, &[]);
        let talk = chat(
            &db,
            "C:/a",
            "talk",
            NOW - 2000,
            &[("user", "met Ming today", 1)],
        );
        db.write(|tx| {
            tx.execute_batch(
                "CREATE TABLE profiles (id TEXT PRIMARY KEY, name TEXT, is_home INTEGER, hub_person_id TEXT);
                 INSERT INTO profiles VALUES ('p-me', 'Me', 1, 'per-me'), ('p-you', 'You', 0, NULL);
                 CREATE TABLE devices (uid TEXT PRIMARY KEY, name TEXT NOT NULL);
                 CREATE TABLE mirror_chats (chat_id TEXT PRIMARY KEY, device_uid TEXT NOT NULL,
                     record TEXT NOT NULL, person_id TEXT, shared_with TEXT NOT NULL DEFAULT '[]');
                 CREATE TABLE mirror_rows (chat_id TEXT NOT NULL, row_id INTEGER NOT NULL,
                     revision INTEGER NOT NULL, ts INTEGER NOT NULL DEFAULT 0, row TEXT NOT NULL);
                 INSERT INTO devices VALUES ('d-desk', 'Desk PC');",
            )?;
            for (id, owner) in [(&plans, "p-me"), (&talk, "p-me"), (&notes, "p-you")] {
                tx.execute("UPDATE chats SET profile_id = ?2 WHERE id = ?1", [id, owner])?;
            }
            // The copy of the desk PC's chats: the viewer's, someone else's, one shared with the
            // viewer, one whose message only has the letters mid-word, an archived one.
            for (id, person, shared, title, at, archived) in [
                ("r-own", "per-me", "[]", "Ming on desk", 3, false),
                ("r-theirs", "per-you", "[]", "Ming theirs", 2, false),
                ("r-shared", "per-you", "[\"per-me\"]", "Shared", 1, false),
                ("r-clock", "per-me", "[]", "Clock", 1, false),
                ("r-old", "per-me", "[]", "Ming old", 1, true),
            ] {
                let record = serde_json::json!({
                    "title": title, "projectName": "shop", "lastActivityAt": at,
                    "archived": archived, "sideSourceId": null,
                });
                tx.execute(
                    "INSERT INTO mirror_chats VALUES (?1, 'd-desk', ?2, ?3, ?4)",
                    params![id, record.to_string(), person, shared],
                )?;
            }
            for (chat, row_id, text) in [("r-shared", 42, "ask Ming first"), ("r-clock", 43, "the timing was off")] {
                let row = serde_json::json!({ "id": row_id, "role": "assistant", "text": text });
                tx.execute(
                    "INSERT INTO mirror_rows VALUES (?1, ?2, 1, ?2, ?3)",
                    params![chat, row_id, row.to_string()],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

        // No profile chosen reads as the home one.
        let r = run(&db, &args("ming"), NOW).unwrap();
        assert_eq!(
            ids(&r),
            ["Ming plans", "talk", "Ming on desk", "Shared", "Ming notes"]
        );
        let devices: Vec<_> = r.hits.iter().map(|h| h.device.as_deref()).collect();
        assert_eq!(
            devices,
            [None, None, Some("Desk PC"), Some("Desk PC"), None]
        );
        assert!(r.hits[2].title_only && r.hits[2].project == "shop");
        assert_eq!(r.hits[3].message_id.as_deref(), Some("42"));
        assert!(r.hits[3].snippet.contains("ask Ming"));

        // Archived chats on the other PC come in only when asked.
        let mut a = args("ming");
        a.archived = true;
        assert!(ids(&run(&db, &a, NOW).unwrap()).contains(&"Ming old"));

        let show = |profile: &str| {
            db.write(|tx| {
                helm_core::prefs::set_raw(tx, "activeProfile", &serde_json::json!(profile))
                    .map_err(|e| rusqlite::Error::InvalidParameterName(format!("{e:?}")))
            })
            .unwrap()
        };
        // Every profile shown: every chat here leads, then every chat on the other PC.
        show("all");
        assert_eq!(
            ids(&run(&db, &args("ming"), NOW).unwrap()),
            [
                "Ming plans",
                "Ming notes",
                "talk",
                "Ming on desk",
                "Ming theirs",
                "Shared"
            ]
        );
        // A profile with no household person: its own chats here first, none from the other PC.
        show("p-you");
        assert_eq!(
            ids(&run(&db, &args("ming"), NOW).unwrap()),
            ["Ming notes", "Ming plans", "talk"]
        );
    }

    #[test]
    fn only_the_first_twelve_words_count() {
        let (_d, db) = db();
        chat(
            &db,
            "C:/a",
            "t",
            NOW,
            &[("user", "w1 w2 w3 w4 w5 w6 w7 w8 w9 w10 w11 w12", 1)],
        );
        // Word 13 does not appear in the text, but is ignored.
        let q = "w1 w2 w3 w4 w5 w6 w7 w8 w9 w10 w11 w12 nothere";
        assert_eq!(run(&db, &args(q), NOW).unwrap().hits.len(), 1);
    }
}
