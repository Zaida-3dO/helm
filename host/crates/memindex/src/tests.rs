//! The indexer against a stand-in hub (it keeps what it is sent, like the real one), a stand-in
//! embedder and temporary folders. Nothing here reaches a hub or a model.

use crate::engine::{EmbedErr, Embedder, Indexer, Pacing};
use crate::feeds::Env;
use crate::hub::{HubStatus, IndexHub, Responder};
use crate::model::{Kind, Scope, Settings, Source};
use crate::seed::{self, defaults, SeedPaths};
use crate::store;
use helm_core::db::{Database, MigrationRegistry};
use rusqlite::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A hub that keeps docs by source and key, answers every frame the indexer sends, and refuses a
/// doc owned by person `999` the way the real one refuses a person it may not act for.
#[derive(Default)]
struct FakeHub {
    down: AtomicBool,
    epoch: AtomicU64,
    docs: Mutex<BTreeMap<(String, String), Value>>,
    vectors: Mutex<HashSet<(String, i64)>>,
    frames: Mutex<Vec<String>>,
    /// Runs after each put is stored.
    on_put: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl FakeHub {
    fn count(&self, kind: &str) -> usize {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .filter(|f| *f == kind)
            .count()
    }

    fn keys(&self, source_end: &str) -> Vec<String> {
        self.docs
            .lock()
            .unwrap()
            .keys()
            .filter(|(s, _)| s.ends_with(source_end))
            .map(|(_, k)| k.clone())
            .collect()
    }

    fn doc(&self, key: &str) -> Value {
        self.docs
            .lock()
            .unwrap()
            .iter()
            .find(|((_, k), _)| k == key)
            .map(|(_, d)| d.clone())
            .unwrap_or(Value::Null)
    }

    /// Chunk ids are `ord` plus a thousand per doc position: stable, and unique enough here.
    fn chunk_ids(&self) -> Vec<(String, i64)> {
        let docs = self.docs.lock().unwrap();
        docs.iter()
            .enumerate()
            .flat_map(|(i, ((_, key), d))| {
                (0..d["chunks"].as_array().map_or(0, Vec::len))
                    .map(move |n| (key.clone(), (i * 1000 + n) as i64))
            })
            .collect()
    }
}

impl IndexHub for FakeHub {
    fn ask(&self, frame: Value) -> Result<Value, String> {
        if self.down.load(Ordering::SeqCst) {
            return Err("The hub line dropped.".into());
        }
        let kind = frame["type"].as_str().unwrap_or("").to_owned();
        self.frames.lock().unwrap().push(kind.clone());
        let mut docs = self.docs.lock().unwrap();
        let source = frame["source"].as_str().unwrap_or("").to_owned();
        Ok(match kind.as_str() {
            "ix_hello" => {
                let out: Vec<Value> = frame["sources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| {
                        let id = s["id"].as_str().unwrap();
                        let lines: Vec<String> = docs
                            .iter()
                            .filter(|((sid, _), _)| sid == id)
                            .map(|((_, k), d)| format!("{k}:{}", d["hash"].as_str().unwrap()))
                            .collect();
                        json!({"id": id, "docs": lines.len(),
                               "digest": format!("{:x}", Sha256::digest(lines.join("\n").as_bytes()))})
                    })
                    .collect();
                json!({"ok": true, "sources": out, "features": ["index"]})
            }
            "ix_manifest" => {
                let items: Vec<Value> = docs
                    .iter()
                    .filter(|((s, _), _)| *s == source)
                    .map(|((_, k), d)| json!({"key": k, "hash": d["hash"]}))
                    .collect();
                json!({"ok": true, "items": items, "more": false})
            }
            "ix_put" => {
                let results: Vec<Value> = frame["docs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|d| {
                        let key = d["key"].as_str().unwrap().to_owned();
                        if d["owner"].as_str() == Some("999") {
                            return json!({"key": key, "status": "refused", "reason": "not this machine's person"});
                        }
                        let slot = (source.clone(), key.clone());
                        let status = match docs.get(&slot) {
                            Some(old) if old["hash"] == d["hash"] => "unchanged",
                            Some(_) => "replaced",
                            None => "inserted",
                        };
                        docs.insert(slot, d.clone());
                        json!({"key": key, "status": status})
                    })
                    .collect();
                if let Some(f) = self.on_put.lock().unwrap().as_ref() {
                    f();
                }
                json!({"ok": true, "results": results})
            }
            "ix_delete" => {
                let mut n = 0;
                for k in frame["keys"].as_array().unwrap() {
                    n += docs
                        .remove(&(source.clone(), k.as_str().unwrap().to_owned()))
                        .is_some() as i64;
                }
                json!({"ok": true, "deleted": n})
            }
            "ix_pending" => {
                drop(docs);
                let have = self.vectors.lock().unwrap().clone();
                let limit = frame["limit"].as_u64().unwrap_or(10) as usize;
                let chunks: Vec<Value> = self
                    .chunk_ids()
                    .into_iter()
                    .filter(|(k, id)| !have.contains(&(k.clone(), *id)))
                    .take(limit)
                    .map(|(k, id)| json!({"chunk": id, "text": format!("text of {k}")}))
                    .collect();
                json!({"ok": true, "chunks": chunks, "model": "nomic-embed-text"})
            }
            "ix_vectors" => {
                drop(docs);
                let by_id: BTreeMap<i64, String> = self
                    .chunk_ids()
                    .into_iter()
                    .map(|(k, id)| (id, k))
                    .collect();
                let mut stored = 0;
                for it in frame["items"].as_array().unwrap() {
                    let id = it["chunk"].as_i64().unwrap();
                    assert_eq!(it["model"], "nomic-embed-text", "the tag is dropped");
                    if let Some(k) = by_id.get(&id) {
                        self.vectors.lock().unwrap().insert((k.clone(), id));
                        stored += 1;
                    }
                }
                json!({"ok": true, "stored": stored})
            }
            _ => json!({"ok": false, "error": "unknown frame"}),
        })
    }

    fn status(&self) -> HubStatus {
        if self.down.load(Ordering::SeqCst) {
            HubStatus::Down
        } else {
            HubStatus::Ready
        }
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    fn on_change(&self, _f: Arc<dyn Fn() + Send + Sync>) {}

    fn set_responder(&self, _r: Arc<dyn Responder>) {}
}

#[derive(Default)]
struct FakeEmbedder {
    locked: AtomicBool,
    calls: AtomicU64,
}

impl Embedder for FakeEmbedder {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedErr> {
        if self.locked.load(Ordering::SeqCst) {
            return Err(EmbedErr::Locked);
        }
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(texts.iter().map(|_| vec![0.5, -1.0, 0.25]).collect())
    }

    fn busy(&self) -> bool {
        false
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    db: Arc<Database>,
    hub: Arc<FakeHub>,
    emb: Arc<FakeEmbedder>,
    env: Arc<Env>,
    ix: Indexer,
}

impl Rig {
    fn new() -> Rig {
        let mut reg = MigrationRegistry::new();
        helm_chats::register_migrations(&mut reg);
        helm_profiles::register_migrations(&mut reg);
        helm_consent::register_migrations(&mut reg);
        crate::register_migrations(&mut reg);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let db = Arc::new(Database::open(&root.join("t.sqlite3"), &reg).unwrap());
        db.write(|tx| {
            store::save_settings(
                tx,
                &Settings {
                    enabled: true,
                    server_id: "ollama".into(),
                    ..Default::default()
                },
            )
        })
        .unwrap();
        let hub = Arc::new(FakeHub::default());
        let emb = Arc::new(FakeEmbedder::default());
        let env = Arc::new(Env::new(
            db.clone(),
            Some(root.join("claude")),
            root.join("sessions"),
        ));
        let ix = Self::indexer(&db, &hub, &env, &emb);
        Rig {
            _dir: dir,
            root,
            db,
            hub,
            emb,
            env,
            ix,
        }
    }

    fn indexer(
        db: &Arc<Database>,
        hub: &Arc<FakeHub>,
        env: &Arc<Env>,
        emb: &Arc<FakeEmbedder>,
    ) -> Indexer {
        Indexer::new(
            db.clone(),
            hub.clone(),
            env.clone(),
            emb.clone(),
            Pacing {
                between_frames: Duration::ZERO,
            },
            Arc::new(|| {}),
        )
    }

    fn add_source(&self, id: &str, kind: Kind, path: &Path, person: &str, scope: Scope) {
        self.db
            .write(|tx| {
                store::save_source(
                    tx,
                    &Source {
                        id: id.into(),
                        kind,
                        path: path.to_string_lossy().into_owned(),
                        person_id: person.into(),
                        scope,
                        include: vec![],
                        exclude: vec![],
                        enabled: true,
                        created_at: 1,
                    },
                )
            })
            .unwrap();
    }

    fn status(&self, id: &str) -> String {
        self.ix.source_state(id).status
    }
}

fn write(dir: &Path, name: &str, text: &str) {
    let p = dir.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

#[test]
fn a_folder_is_pushed_kept_in_step_held_back_from_a_mass_delete_and_resumed() {
    let r = Rig::new();
    let notes = r.root.join("notes");
    write(&notes, "a.md", "# A\n\nalpha words here\n");
    write(&notes, "b.md", "# B\n\nbeta words here\n");
    write(&notes, "secret/x.md", "# X\n\nexcluded\n");
    r.db.write(|tx| {
        store::save_source(
            tx,
            &Source {
                id: "notes".into(),
                kind: Kind::Folder,
                path: notes.to_string_lossy().into_owned(),
                person_id: String::new(),
                scope: Scope::Me,
                include: vec![],
                exclude: vec!["secret".into()],
                enabled: true,
                created_at: 1,
            },
        )
    })
    .unwrap();

    // First pass: both files go up as private docs of the line's own person, then get vectors.
    r.ix.pass(None, false);
    assert_eq!(r.hub.keys(":notes"), ["a.md", "b.md"]);
    let a = r.hub.doc("a.md");
    assert_eq!(
        (a["scope"].as_str(), a["owner"].is_null()),
        (Some("me"), true)
    );
    assert_eq!(a["tier"], "note");
    assert!(
        r.ix.source_state("notes")
            .status
            .starts_with("2 docs, 2 sent"),
        "{}",
        r.status("notes")
    );
    assert!(
        r.hub.vectors.lock().unwrap().len() >= 2,
        "pass two embedded what was pending"
    );
    assert_eq!(r.ix.pending(), Some(0));

    // Edit, add and delete: put replaces, puts a new one, deletes the gone one.
    write(&notes, "a.md", "# A\n\nalpha words changed\n");
    write(&notes, "c.md", "# C\n\ngamma\n");
    std::fs::remove_file(notes.join("b.md")).unwrap();
    r.ix.pass(None, false);
    assert_eq!(r.hub.keys(":notes"), ["a.md", "c.md"]);
    assert!(
        r.status("notes").contains("1 removed"),
        "{}",
        r.status("notes")
    );

    // A restart (new indexer, new line) resends nothing: the digests agree.
    let puts = r.hub.count("ix_put");
    r.hub.epoch.fetch_add(1, Ordering::SeqCst);
    let again = Rig::indexer(&r.db, &r.hub, &r.env, &r.emb);
    again.pass(None, false);
    assert_eq!(r.hub.count("ix_put"), puts);
    assert_eq!(
        r.hub.count("ix_manifest"),
        0,
        "equal digests need no manifest"
    );

    // A hub restored from an older copy is brought back by the manifest walk.
    r.hub.docs.lock().unwrap().retain(|(_, k), _| k != "c.md");
    r.hub.epoch.fetch_add(1, Ordering::SeqCst);
    Rig::indexer(&r.db, &r.hub, &r.env, &r.emb).pass(None, false);
    assert_eq!(r.hub.keys(":notes"), ["a.md", "c.md"]);

    // Ten more files, then eight vanish: the guard holds the deletes until Index now.
    for i in 0..10 {
        write(
            &notes,
            &format!("n{i}.md"),
            &format!("# N{i}\n\nnote {i}\n"),
        );
    }
    r.ix.pass(None, false);
    assert_eq!(r.hub.keys(":notes").len(), 12);
    for i in 0..8 {
        std::fs::remove_file(notes.join(format!("n{i}.md"))).unwrap();
    }
    r.ix.pass(None, false);
    assert_eq!(r.hub.keys(":notes").len(), 12, "held back");
    assert!(
        r.status("notes").contains("Held back 8"),
        "{}",
        r.status("notes")
    );
    r.ix.pass(None, true);
    assert_eq!(r.hub.keys(":notes").len(), 4);

    // A folder that has gone missing deletes nothing, forced or not.
    std::fs::remove_dir_all(&notes).unwrap();
    r.ix.pass(None, false);
    assert_eq!(r.hub.keys(":notes").len(), 4);

    // The card reserved: text still goes up, vectors wait; unreserved, they catch up.
    std::fs::create_dir_all(&notes).unwrap();
    write(&notes, "a.md", "# A\n\nalpha words changed\n");
    write(&notes, "c.md", "# C\n\ngamma\n");
    write(&notes, "d.md", "# D\n\ndelta\n");
    write(&notes, "n8.md", "# N8\n\nnote 8\n");
    write(&notes, "n9.md", "# N9\n\nnote 9\n");
    r.emb.locked.store(true, Ordering::SeqCst);
    let before = r.hub.vectors.lock().unwrap().len();
    r.ix.pass(None, false);
    assert!(r.hub.keys(":notes").contains(&"d.md".to_owned()));
    assert_eq!(
        r.hub.vectors.lock().unwrap().len(),
        before,
        "no vectors while locked"
    );
    assert!(r.ix.note().contains("graphics card"), "{}", r.ix.note());
    r.emb.locked.store(false, Ordering::SeqCst);
    r.ix.pass(None, false);
    assert_eq!(r.ix.pending(), Some(0));

    // A hub that drops mid-pass leaves rows to resume from.
    write(&notes, "e.md", "# E\n\nepsilon\n");
    r.hub.down.store(true, Ordering::SeqCst);
    r.ix.pass(None, false);
    assert!(r.ix.note().contains("Waiting for the hub"));
    r.hub.down.store(false, Ordering::SeqCst);
    r.ix.pass(None, false);
    assert!(r.hub.keys(":notes").contains(&"e.md".to_owned()));
}

#[test]
fn a_session_a_helm_chat_ran_is_left_to_the_chat_and_a_long_one_goes_in_parts() {
    let r = Rig::new();
    let projects = r.root.join("claude");
    let line = |text: &str, n: usize| {
        format!(
            "{}\n{}\n",
            json!({"type":"user","uuid":format!("u{n}"),"timestamp":"2026-11-01T10:00:00Z",
                   "message":{"role":"user","content":text}}),
            json!({"type":"assistant","uuid":format!("a{n}"),"timestamp":"2026-11-01T10:00:05Z",
                   "message":{"role":"assistant","content":[{"type":"text","text":format!("answer {n}")}]}}),
        )
    };
    write(
        &projects.join("proj"),
        "own-session.jsonl",
        &line("ask one", 1),
    );
    write(
        &projects.join("proj"),
        "other-session.jsonl",
        &line("ask two", 2),
    );
    let long: String = (0..230)
        .map(|n| line(&format!("question {n}"), n))
        .collect();
    write(&projects.join("proj"), "long-session.jsonl", &long);
    // A subagent file in a session folder is not a main session.
    write(
        &projects
            .join("proj")
            .join("other-session")
            .join("subagents"),
        "agent-1.jsonl",
        &line("deep", 9),
    );
    // Helm's binding for a chat names own-session.
    std::fs::create_dir_all(r.root.join("sessions")).unwrap();
    std::fs::write(
        r.root.join("sessions").join("chat1.claude.json"),
        json!({"nativeSessionId": "own-session", "cwd": "", "updatedAt": 1}).to_string(),
    )
    .unwrap();
    // And a turn of another chat ran in a second one.
    r.db.write(|tx| {
        let chat = helm_chats::store::create_chat(tx, "C:/w", None, None, 1)?;
        tx.execute(
            "INSERT INTO chat_turn_usage(chat_id, entry_id, timestamp, native_session, input_tokens,
                 output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, running)
             VALUES (?1, 's:1', 1, 'other-session', 0, 0, 0, 0, 0, '{}')",
            [chat],
        )
    })
    .unwrap();
    r.add_source("code", Kind::ClaudeCode, Path::new(""), "", Scope::Me);
    r.ix.pass(None, false);
    let keys = r.hub.keys(":code");
    assert_eq!(
        keys,
        ["long-session", "long-session#2"],
        "{} / {}",
        r.status("code"),
        r.ix.note()
    );
    assert!(
        r.hub.doc("long-session")["chunks"]
            .as_array()
            .unwrap()
            .len()
            <= 200
    );
    assert_eq!(
        r.hub.doc("long-session")["locator"],
        "claude-code:long-session"
    );
}

#[test]
fn helm_chats_are_filed_under_their_profiles_person_and_shares_to_unknown_people_stay_private() {
    let r = Rig::new();
    let (pat, sam) =
        r.db.write(|tx| {
            let pat = helm_profiles::store::create(tx, "Pat", None, Some("7"), 5).unwrap();
            let sam = helm_profiles::store::create(tx, "Sam", None, None, 6).unwrap();
            tx.execute(
                "INSERT INTO projects(id, kind, name, created_at) VALUES ('p1','folder','Proj',1)",
                [],
            )?;
            Ok::<_, rusqlite::Error>((pat, sam))
        })
        .unwrap();
    let home = r.env.home().unwrap();
    let chat = |id: &str, profile: &str, shared: &[&str]| {
        r.db.write(|tx| {
            tx.execute(
                "INSERT INTO chats(id, project_id, title, profile_id, created_at, updated_at)
                 VALUES (?1, 'p1', ?2, ?3, 1, 1)",
                params![id, format!("chat {id}"), profile],
            )?;
            for (i, (role, text)) in [
                ("user", "what is the plan"),
                ("assistant", "the plan is this"),
            ]
            .iter()
            .enumerate()
            {
                tx.execute(
                    "INSERT INTO messages(chat_id, source_key, role, text, timestamp, sequence)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id, format!("k{i}"), role, text, 1_000 + i as i64, i as i64],
                )?;
            }
            for s in shared {
                tx.execute(
                    "INSERT INTO chat_shares(chat_id, profile_id) VALUES (?1, ?2)",
                    params![id, s],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    };
    chat("own", &home.id, &[]);
    chat("toPat", &home.id, &[&pat.id]);
    chat("patToSam", &pat.id, &[&sam.id]);
    chat("samOwn", &sam.id, &[]);
    r.add_source("chats", Kind::HelmChats, Path::new(""), "", Scope::Me);
    r.ix.pass(None, false);
    assert_eq!(
        r.hub.keys(":chats"),
        ["own", "patToSam", "toPat"],
        "every profile the hub knows is read; Sam has no hub person, so nothing of theirs"
    );
    let field = |k: &str, f: &str| r.hub.doc(k)[f].clone();
    assert_eq!(
        (field("own", "scope"), field("own", "owner")),
        (json!("me"), Value::Null)
    );
    assert_eq!(
        (field("toPat", "scope"), field("toPat", "readers")),
        (json!("some"), json!(["7"]))
    );
    assert_eq!(field("toPat", "locator"), json!("helm://chats/toPat"));
    // Owned by Pat, shared only to a profile the hub does not know: private, owner 7.
    assert_eq!(
        (
            field("patToSam", "scope"),
            field("patToSam", "owner"),
            field("patToSam", "readers")
        ),
        (json!("me"), json!("7"), json!([]))
    );
    // Sharing more is a change the hub hears of; the words did not move.
    let before = r.hub.doc("own")["hash"].clone();
    r.db.write(|tx| {
        tx.execute(
            "INSERT INTO chat_shares(chat_id, profile_id) VALUES ('own', ?1)",
            [&pat.id],
        )
    })
    .unwrap();
    r.ix.pass(None, false);
    assert_ne!(r.hub.doc("own")["hash"], before);
    assert_eq!(field("own", "scope"), json!("some"));
    // The household default: with the source's scope `everyone` every chat is found by everyone,
    // shares or not, and each is still filed under its own person.
    let mut chats =
        r.db.snapshot(|tx| store::source(tx, "chats"))
            .unwrap()
            .unwrap();
    chats.scope = Scope::Everyone;
    r.db.write(|tx| store::save_source(tx, &chats)).unwrap();
    r.ix.pass(None, false);
    for (key, owner) in [
        ("own", Value::Null),
        ("toPat", Value::Null),
        ("patToSam", json!("7")),
    ] {
        assert_eq!(
            (
                field(key, "scope"),
                field(key, "owner"),
                field(key, "readers")
            ),
            (json!("everyone"), owner, json!([])),
            "{key}"
        );
    }
}

#[test]
fn the_hubs_questions_are_answered_only_for_a_viewer_who_may_see_the_chat() {
    use crate::answer::Answerer;
    use crate::hub::{Embedded, Responder};
    let r = Rig::new();
    let (pat, sam, home) =
        r.db.write(|tx| {
            let pat = helm_profiles::store::create(tx, "Pat", None, Some("7"), 5).unwrap();
            let sam = helm_profiles::store::create(tx, "Sam", None, Some("8"), 6).unwrap();
            let home = helm_profiles::store::home(tx).unwrap().unwrap();
            helm_profiles::store::update(
                tx,
                &home.id,
                helm_profiles::store::Patch {
                    hub_person_id: Some(Some("1".into())),
                    ..Default::default()
                },
            )
            .unwrap();
            tx.execute(
                "INSERT INTO projects(id, kind, name, created_at) VALUES ('p1','folder','Proj',1)",
                [],
            )?;
            Ok::<_, rusqlite::Error>((pat, sam, home))
        })
        .unwrap();
    for (id, owner, shared) in [("mine", &pat.id, None), ("homes", &home.id, Some(&pat.id))] {
        r.db.write(|tx| {
            tx.execute(
                "INSERT INTO chats(id, project_id, title, profile_id, created_at, updated_at)
                 VALUES (?1, 'p1', 't', ?2, 1, 1)",
                params![id, owner],
            )?;
            tx.execute(
                "INSERT INTO messages(chat_id, source_key, role, text, thinking, timestamp, sequence)
                 VALUES (?1, 'k0', 'assistant', 'plain words', 'secretly the zebra plan', 50, 0)",
                [id],
            )?;
            if let Some(p) = shared {
                tx.execute(
                    "INSERT INTO chat_shares(chat_id, profile_id) VALUES (?1, ?2)",
                    params![id, p],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    }
    r.add_source("chats", Kind::HelmChats, Path::new(""), "", Scope::Me);
    r.add_source("cc", Kind::ClaudeCode, Path::new(""), "", Scope::Me);
    let answerer = Answerer {
        env: r.env.clone(),
        embedder: r.emb.clone(),
    };
    let ask = |viewer: &str, kind: &str, chat: &str, query: &str| {
        answerer.trace(&json!({"viewer": viewer, "kind": kind, "chat": chat, "query": query}))
    };
    let rows = [
        ("7", "mine", "zebra", true, 1),
        ("8", "mine", "zebra", false, 0),
        ("7", "homes", "zebra", true, 1),
        ("8", "homes", "zebra", false, 0),
        ("1", "homes", "ZEBRA", true, 1),
        ("1", "mine", "zebra", false, 0),
        ("7", "mine", "nothing like it", true, 0),
        ("99", "mine", "zebra", false, 0),
    ];
    for (viewer, chat, query, ok, hits) in rows {
        let got = ask(viewer, "helm_chats", chat, query);
        assert_eq!(got["ok"], json!(ok), "{viewer} on {chat}: {got}");
        if ok {
            assert_eq!(got["results"].as_array().unwrap().len(), hits, "{got}");
        }
    }
    let hit = ask("7", "helm_chats", "mine", "zebra");
    assert!(hit["results"][0]["snippet"]
        .as_str()
        .unwrap()
        .contains("zebra"));
    assert_eq!(hit["results"][0]["link"], "helm://chats/mine/messages/1");
    let _ = sam;

    // A Claude Code session is its home person's alone, and its id cannot name a path.
    let projects = r.root.join("claude").join("proj");
    write(
        &projects,
        "sess1.jsonl",
        &format!(
            "{}\n{}\n",
            json!({"type":"user","uuid":"u1","timestamp":"2026-11-01T10:00:00Z","message":{"content":"hello"}}),
            json!({"type":"assistant","uuid":"a1","timestamp":"2026-11-01T10:00:05Z",
                   "message":{"content":[{"type":"thinking","thinking":"the zebra again"}]}}),
        ),
    );
    let got = ask("1", "claude_code", "sess1", "zebra");
    assert_eq!(got["results"].as_array().unwrap().len(), 1, "{got}");
    assert_eq!(got["results"][0]["link"], "claude-code:sess1@a1");
    assert_eq!(ask("7", "claude_code", "sess1", "zebra")["ok"], false);
    assert_eq!(ask("1", "claude_code", "../sess1", "zebra")["ok"], false);

    // The hub's date window arrives as ISO strings (or milliseconds) and is honoured.
    let window = |after: Value, before: Value| {
        answerer.trace(
            &json!({"viewer": "7", "kind": "helm_chats", "chat": "mine", "query": "zebra",
                               "after": after, "before": before}),
        )["results"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(
        window(json!("1970-01-01T00:00:00Z"), json!("1970-01-01T00:00:01Z")),
        1
    );
    assert_eq!(window(json!("2026-01-01T00:00:00Z"), json!(null)), 0);
    assert_eq!(window(json!(0), json!(100)), 1);
    assert_eq!(window(json!(100), json!(200)), 0);

    // A message or record that looks like a credential is never shown, wherever the match is.
    let token = format!("ghp_{}", "a1B2".repeat(6));
    r.db.write(|tx| {
        tx.execute(
            "INSERT INTO messages(chat_id, source_key, role, text, thinking, timestamp, sequence)
             VALUES ('mine', 'k1', 'assistant', ?1, '', 60, 1)",
            [format!("the zebra key is {token}")],
        )
    })
    .unwrap();
    write(
        &projects,
        "sess2.jsonl",
        &format!(
            "{}
",
            json!({"type":"user","uuid":"u9","timestamp":"2026-11-01T10:00:00Z",
                   "message":{"content":[{"type":"tool_result","content":format!("zebra {token}")}]}}),
        ),
    );
    assert_eq!(
        ask("7", "helm_chats", "mine", "zebra")["results"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "the message with the token is left out"
    );
    assert_eq!(
        ask("1", "claude_code", "sess2", "zebra")["results"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        ask("7", "helm_chats", "mine", "ghp_")["results"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // With the home profile not linked to a person, the hub names the session's owner.
    r.db.write(|tx| {
        helm_profiles::store::update(
            tx,
            &home.id,
            helm_profiles::store::Patch {
                hub_person_id: Some(None),
                ..Default::default()
            },
        )
    })
    .unwrap();
    let owned = |viewer: &str, owner: Value| {
        answerer.trace(
            &json!({"viewer": viewer, "owner": owner, "kind": "claude_code",
                               "chat": "sess1", "query": "zebra"}),
        )["ok"]
            .clone()
    };
    assert_eq!(owned("1", json!(1)), true);
    assert_eq!(owned("7", json!(1)), false);
    assert_eq!(owned("1", json!(null)), false);

    // Nothing is read for a search once indexing, or that kind of source, is switched off.
    r.db.write(|tx| {
        let mut s = store::load_settings(tx)?;
        s.enabled = false;
        store::save_settings(tx, &s)
    })
    .unwrap();
    assert_eq!(ask("7", "helm_chats", "mine", "zebra")["ok"], false);
    r.db.write(|tx| {
        let mut s = store::load_settings(tx)?;
        s.enabled = true;
        store::save_settings(tx, &s)?;
        tx.execute(
            "UPDATE memindex_sources SET enabled = 0 WHERE kind = 'helm_chats'",
            [],
        )
    })
    .unwrap();
    assert_eq!(ask("7", "helm_chats", "mine", "zebra")["ok"], false);

    // The query embed: a vector with the model's name, or "locked" while the card is reserved.
    assert_eq!(
        answerer.embed("search_query: zebra"),
        Embedded::Vector(vec![0.5, -1.0, 0.25], "nomic-embed-text".into())
    );
    r.emb.locked.store(true, Ordering::SeqCst);
    assert_eq!(answerer.embed("search_query: zebra"), Embedded::Locked);
}

#[test]
fn credential_looking_passages_and_hidden_files_stay_home_and_switching_off_stops_the_next_frame() {
    let r = Rig::new();
    let notes = r.root.join("notes");
    // Built here so no real-looking secret sits in the source.
    let token = format!("ghp_{}", "a1B2".repeat(6));
    write(
        &notes,
        "a.md",
        &format!(
            "# Plain\n\nsome plain words {}\n\n# Keys\n\ntoken: {token}\n",
            "filler ".repeat(270)
        ),
    );
    write(&notes, "only.md", &format!("# Keys\n\n{token}\n"));
    write(&notes, ".quiet.md", "# Quiet\n\nhidden words\n");
    // Archived folders, backups, dependency and hidden folders are never read.
    for skipped in [
        "archived/old.md",
        "sub/Archived/older.md",
        "draft.bak.md",
        "copy.bak/x.md",
        "node_modules/n.md",
        ".git/g.md",
    ] {
        write(&notes, skipped, "# Old\n\nsuperseded words\n");
    }
    r.add_source("notes", Kind::Folder, &notes, "", Scope::Me);
    r.ix.pass(None, false);
    assert_eq!(r.hub.keys(":notes"), ["a.md"], "{}", r.status("notes"));
    let sent = r.hub.doc("a.md").to_string();
    assert!(sent.contains("some plain words"), "{sent}");
    assert!(!sent.contains(&token), "the credential was sent: {sent}");
    let status = r.status("notes");
    assert!(
        status.contains("1 passages held back") && status.contains("1 left out"),
        "{status}"
    );

    // A private key longer than a chunk: the lines that open and close it and the body between
    // are all held back, and the plain parts around it are sent.
    let pem = r.root.join("pem");
    let body: Vec<String> = (0..60)
        .map(|i| format!("MIIEow{i:03}{}", "QUJD".repeat(14)))
        .collect();
    write(
        &pem,
        "k.md",
        &format!(
            "# Before

plain words before {}

# Key

-----{} RSA PRIVATE KEY-----
{}
-----{} RSA PRIVATE KEY-----

# After

{} plain words after
",
            "filler ".repeat(400),
            "BEGIN",
            body.join(
                "
"
            ),
            "END",
            "filler ".repeat(400)
        ),
    );
    r.add_source("pem", Kind::Folder, &pem, "", Scope::Me);
    r.ix.pass(Some(&HashSet::from(["pem".to_owned()])), false);
    let sent = r.hub.doc("k.md").to_string();
    assert!(sent.contains("plain words before") && sent.contains("plain words after"));
    assert!(
        !sent.contains("MIIEow") && !sent.contains("QUJD"),
        "a piece of the key was sent: {sent}"
    );

    // Indexing switched off while a pass is sending: the next frame is not sent.
    let many = r.root.join("many");
    for i in 0..250 {
        write(
            &many,
            &format!("n{i}.md"),
            &format!("# N{i}\n\nnote number {i}\n"),
        );
    }
    r.add_source("many", Kind::Folder, &many, "", Scope::Me);
    let db = r.db.clone();
    *r.hub.on_put.lock().unwrap() = Some(Box::new(move || {
        db.write(|tx| {
            let mut s = store::load_settings(tx)?;
            s.enabled = false;
            store::save_settings(tx, &s)
        })
        .unwrap();
    }));
    let puts = r.hub.count("ix_put");
    r.ix.pass(Some(&HashSet::from(["many".to_owned()])), false);
    assert_eq!(r.hub.count("ix_put") - puts, 1, "{}", r.status("many"));
    assert_eq!(r.ix.note(), "Memory indexing is off.");
}

#[test]
fn an_agent_may_only_narrow_memory_indexing_and_files_sources_under_its_own_person() {
    use helm_consent::kinds::AllowKinds;
    use helm_hosttools::{CallOrigin, HostToolRegistry, ToolCtx, ToolHandler};
    let r = Rig::new();
    let (pat, home) =
        r.db.write(|tx| {
            let pat = helm_profiles::store::create(tx, "Pat", None, Some("7"), 5).unwrap();
            let home = helm_profiles::store::home(tx).unwrap().unwrap();
            helm_profiles::store::update(
                tx,
                &home.id,
                helm_profiles::store::Patch {
                    hub_person_id: Some(Some("1".into())),
                    ..Default::default()
                },
            )
            .unwrap();
            tx.execute(
                "INSERT INTO projects(id, kind, name, created_at) VALUES ('p1','folder','Proj',1)",
                [],
            )?;
            for (chat, owner) in [("mine", &home.id), ("pats", &pat.id)] {
                tx.execute(
                    "INSERT INTO chats(id, project_id, title, profile_id, created_at, updated_at)
                     VALUES (?1, 'p1', 't', ?2, 1, 1)",
                    params![chat, owner],
                )?;
            }
            // Indexing starts off.
            let mut s = store::load_settings(tx)?;
            s.enabled = false;
            store::save_settings(tx, &s)?;
            Ok::<_, rusqlite::Error>((pat, home))
        })
        .unwrap();
    let mut kinds = AllowKinds::new();
    crate::tool::register_allow_kinds(&mut kinds);
    let kinds = Arc::new(kinds);
    let mut services = helm_ipc::Services::new();
    services.insert(r.db.clone());
    services.insert(kinds.clone());
    services.insert(Arc::new(helm_core::profile::Profile {
        dir: r.root.clone(),
        hash: String::new(),
    }));
    let sink: Arc<dyn helm_ipc::EventSink> = Arc::new(helm_ipc::RecordingSink::default());
    crate::service::register_services(&mut services, &sink, r.hub.clone());
    let services = Arc::new(services);
    let svc = services.get::<crate::service::Service>().unwrap();
    let mut reg = HostToolRegistry::new();
    crate::tool::register_host_tools(&mut reg);
    let ToolHandler::Blocking(tool) = reg.get("app_memory_index").unwrap().handler.clone() else {
        panic!("blocking tool")
    };
    let call = |chat: &str, args: Value| {
        tool(
            &helm_hosttools::ToolCtx {
                caller_chat_id: chat.into(),
                is_child: false,
                tool_call_id: None,
                origin: CallOrigin::Agent,
                services: services.clone(),
                events: sink.clone(),
                ops: None,
            },
            args,
        )
        .map_err(|e| e.public)
    };
    let _: Option<ToolCtx> = None;

    // What widens what leaves the PC needs the user's card; nothing changes meanwhile.
    for args in [
        json!({"action": "switch", "enabled": true}),
        json!({"action": "switch", "enabled": true, "serverId": "other"}),
    ] {
        let why = call("mine", args).unwrap_err();
        assert!(why.contains("permission"), "{why}");
        assert!(!svc.view().enabled);
    }
    // A malformed name is refused before any card is asked for, so no approval is spent on it.
    let why = call(
        "mine",
        json!({"action": "switch", "enabled": true, "model": "a b"}),
    )
    .unwrap_err();
    assert!(why.contains("model name"), "{why}");
    // A household member's chat changes the switches as the PC's own person's chat does.
    call("pats", json!({"action": "switch", "enabled": false})).unwrap();
    let why = call("pats", json!({"action": "switch", "enabled": true})).unwrap_err();
    assert!(why.contains("permission"), "{why}");
    // Another model on the same server needs no card.
    call(
        "mine",
        json!({"action": "switch", "model": "nomic-embed-text"}),
    )
    .unwrap();
    // Moving the embedding to another server needs one; naming the same one, and turning off,
    // do not.
    r.db.write(|tx| {
        let mut s = store::load_settings(tx)?;
        s.enabled = true;
        store::save_settings(tx, &s)
    })
    .unwrap();
    let why = call("mine", json!({"action": "switch", "serverId": "other"})).unwrap_err();
    assert!(why.contains("permission"), "{why}");
    assert_eq!(svc.view().server_id, "ollama");
    call(
        "mine",
        json!({"action": "switch", "serverId": "ollama", "enabled": true}),
    )
    .unwrap();
    call("mine", json!({"action": "switch", "enabled": false})).unwrap();
    assert!(!svc.view().enabled);

    // A household member's chat can file a source under any profile; its own when none is named.
    let folder = r.root.join("pats-notes");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.to_string_lossy().into_owned();
    // The card says whose person the source is filed under.
    let card = |chat: &str, person: &str| {
        let kind = kinds.get(crate::tool::KIND).unwrap();
        r.db.snapshot(|tx| {
            Ok::<_, rusqlite::Error>((kind.canonical)(
                tx,
                chat,
                &json!({"action": "add", "kind": "folder", "path": path, "personId": person}),
            ))
        })
        .unwrap()
        .map(|c| (c.details, c.target["personId"].as_str().unwrap().to_owned()))
    };
    let (details, filed) = card("pats", "").unwrap();
    assert_eq!(details[0], "Filed under: Pat");
    assert_eq!(filed, pat.id);
    assert_eq!(card("pats", &home.id).unwrap().1, home.id);
    assert_eq!(card("mine", &pat.id).unwrap().0[0], "Filed under: Pat");
    assert_eq!(
        card("mine", "").unwrap().0[0],
        format!("Filed under: {}", home.name)
    );
}

#[test]
fn a_new_install_registers_its_own_sources_once_and_a_removed_one_stays_removed() {
    // A new install has never saved any settings (the rig saves some to switch indexing on).
    let new_install = || {
        let r = Rig::new();
        r.db.write(|tx| tx.execute("DELETE FROM memindex_settings", []))
            .unwrap();
        r
    };
    let r = new_install();
    let home = r.root.join("home").join(".claude");
    let projects = home.join("projects");
    write(&projects.join("p"), "s.jsonl", "");
    write(
        &home.join("chat-imports"),
        "talk.md",
        "# Talk

words
",
    );
    let vault = r.root.join("vault");
    write(
        &vault,
        "note.md",
        "# Note

words
",
    );
    let config = r.root.join("obsidian.json");
    let registry = |dirs: &[&Path]| {
        let vaults: serde_json::Map<String, Value> = dirs
            .iter()
            .enumerate()
            .map(|(i, d)| (format!("v{i}"), json!({"path": d.to_string_lossy()})))
            .collect();
        std::fs::write(&config, json!({"vaults": vaults}).to_string()).unwrap();
    };
    registry(&[&vault, &r.root.join("gone")]);
    let paths = SeedPaths {
        claude_projects: Some(projects.clone()),
        obsidian_config: Some(config.clone()),
    };
    let have = |r: &Rig| -> Vec<(String, Kind, Vec<String>)> {
        let mut v: Vec<_> =
            r.db.snapshot(store::sources)
                .unwrap()
                .into_iter()
                .map(|s| (s.id, s.kind, s.exclude))
                .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    };
    assert_eq!(seed::seed(&r.db, &paths).unwrap(), 4);
    // Indexing is switched on afterwards, as the person would.
    r.db.write(|tx| {
        let mut s = store::load_settings(tx)?;
        s.enabled = true;
        s.server_id = "ollama".into();
        store::save_settings(tx, &s)
    })
    .unwrap();
    let first = have(&r);
    // Everything set up for you is the household's.
    assert!(r
        .db
        .snapshot(store::sources)
        .unwrap()
        .iter()
        .all(|s| s.scope == Scope::Everyone));
    let ids: Vec<&str> = first.iter().map(|(id, _, _)| id.as_str()).collect();
    assert!(ids.contains(&"helm_chats") && ids.len() == 4, "{ids:?}");
    assert!(first
        .iter()
        .any(|(id, _, ex)| id == "claude_code" && ex.contains(&"*helm-live*".to_owned())));
    assert!(first
        .iter()
        .any(|(id, _, ex)| id == "chat-imports" && ex.contains(&"*.opening.md".to_owned())));
    assert!(first.iter().any(|(id, _, ex)| id.starts_with("vault-")
        && ex.contains(&"archived".to_owned())
        && ex.contains(&"Bible Study Kit".to_owned())));
    // Those excludes work on a built tree: the study kit and archived folders stay home.
    let tree = r.root.join("tree");
    write(
        &tree,
        "keep.md",
        "# Keep

words
",
    );
    write(
        &tree,
        "Bible Study Kit/lesson.md",
        "# Lesson

words
",
    );
    write(
        &tree,
        "deep/Bible Study Kit/lesson2.md",
        "# Lesson

words
",
    );
    write(
        &tree,
        "archived/old.md",
        "# Old

words
",
    );
    let mut vault_src = defaults(&paths, 1)
        .into_iter()
        .find(|s| s.id.starts_with("vault-"))
        .unwrap();
    vault_src.id = "tree".into();
    vault_src.path = tree.to_string_lossy().into_owned();
    r.db.write(|tx| store::save_source(tx, &vault_src)).unwrap();
    r.ix.pass(None, false);
    assert_eq!(r.hub.keys(":tree"), ["keep.md"]);
    assert_eq!(
        seed::seed(&r.db, &paths).unwrap(),
        0,
        "a second start adds nothing"
    );
    // A source the person removed is not brought back; a vault found later is added once.
    r.ix.remove_source("chat-imports").unwrap();
    seed::note_removed(&r.db, "chat-imports").unwrap();
    let other = r.root.join("vault2");
    write(
        &other,
        "n.md",
        "# N

words
",
    );
    registry(&[&vault, &other]);
    assert_eq!(seed::seed(&r.db, &paths).unwrap(), 1);
    assert_eq!(
        have(&r).len(),
        5,
        "three kept, the new vault, and the test tree"
    );
    // A debug build with no folders named seeds only the Helm chats, which need no folder.
    let fresh = new_install();
    assert_eq!(seed::seed(&fresh.db, &SeedPaths::default()).unwrap(), 1);

    // A vault someone added by hand and kept private is never registered again as a shared
    // copy, however its path is spelled (case, slashes, a trailing slash, a folder above it), and a
    // vault is not registered as shared over a folder inside it that someone kept private.
    std::fs::create_dir_all(vault.join("Private")).unwrap();
    for spelled in [
        vault.join("Private").to_string_lossy().into_owned(),
        vault.to_string_lossy().to_uppercase(),
        format!("{}/", vault.to_string_lossy().replace('\\', "/")),
        r.root.to_string_lossy().into_owned(),
    ] {
        let mine = new_install();
        // Seeded before, so the ordinary rules apply rather than the upgrade rule.
        mine.db
            .write(|tx| {
                let mut s = store::load_settings(tx)?;
                s.seeded = true;
                store::save_settings(tx, &s)
            })
            .unwrap();
        mine.db
            .write(|tx| {
                store::save_source(
                    tx,
                    &Source {
                        id: "mine".into(),
                        kind: Kind::Folder,
                        path: spelled.clone(),
                        person_id: String::new(),
                        scope: Scope::Me,
                        include: Vec::new(),
                        exclude: vec!["Journal/**".into()],
                        enabled: true,
                        created_at: 1,
                    },
                )
            })
            .unwrap();
        let only_vaults = SeedPaths {
            claude_projects: None,
            obsidian_config: Some(config.clone()),
        };
        seed::seed(&mine.db, &only_vaults).unwrap();
        // The vault that is already someone's is not registered a second time; the others are.
        let mine_vault = defaults(&only_vaults, 1)
            .into_iter()
            .find(|s| s.path == vault.to_string_lossy())
            .unwrap()
            .id;
        let ids: Vec<String> = mine
            .db
            .snapshot(store::sources)
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert!(ids.contains(&"mine".to_owned()), "{spelled}");
        assert!(!ids.contains(&mine_vault), "{spelled}: {ids:?}");
    }

    // An install that was set up before seeding remembered anything gets nothing added: what it
    // lacks was removed on purpose. Sources found after that are still added once.
    let old = Rig::new();
    old.db
        .write(|tx| {
            let mut s = store::load_settings(tx)?;
            s.enabled = true;
            store::save_settings(tx, &s)
        })
        .unwrap();
    assert_eq!(seed::seed(&old.db, &paths).unwrap(), 0);
    assert!(old.db.snapshot(store::sources).unwrap().is_empty());
    assert_eq!(
        seed::seed(&old.db, &paths).unwrap(),
        0,
        "and it stays that way"
    );
    let later = r.root.join("vault3");
    write(
        &later,
        "n.md",
        "# N

words
",
    );
    registry(&[&vault, &later]);
    assert_eq!(seed::seed(&old.db, &paths).unwrap(), 1);

    // A second Claude Code source is allowed when it names the project folders it claims.
    let have = r.db.snapshot(store::sources).unwrap();
    let claim = vec!["proj*".to_owned()];
    let is_single = crate::service::is_single;
    assert!(is_single(Kind::ClaudeCode, None, &have));
    assert!(is_single(Kind::ClaudeCode, Some(&[]), &have));
    assert!(!is_single(Kind::ClaudeCode, Some(&claim), &have));
    assert!(is_single(Kind::ClaudeCode, Some(&claim), &[]));
    assert!(is_single(Kind::HelmChats, Some(&claim), &have));
    assert!(!is_single(Kind::Folder, None, &have));
}

#[test]
fn claude_code_sessions_leave_out_scratch_projects_and_take_the_desktop_apps_title_and_notes_marked_retired_stay_out(
) {
    let r = Rig::new();
    let projects = r.root.join("claude");
    let ask = |text: &str| {
        format!(
            "{}
",
            json!({"type":"user","uuid":"u","timestamp":"2026-11-01T10:00:00Z",
                   "message":{"role":"user","content":text}})
        )
    };
    write(
        &projects.join("real"),
        "s-real.jsonl",
        &ask("a real question"),
    );
    write(
        &projects.join("Temp-helm-live-chat-x"),
        "s-test.jsonl",
        &ask("a test run"),
    );
    // The desktop app's own record for the session names it.
    let desktop = r.root.join("desktop").join("acct").join("org");
    write(
        &desktop,
        "local_1.json",
        &json!({"cliSessionId": "s-real", "title": "Relay work", "permissionMode": "secret"})
            .to_string(),
    );
    write(&desktop, "local_2.json", "not json");
    let env = Arc::new(
        Env::new(
            r.db.clone(),
            Some(projects.clone()),
            r.root.join("sessions"),
        )
        .with_desktop_sessions(Some(r.root.join("desktop"))),
    );
    let ix = Rig::indexer(&r.db, &r.hub, &env, &r.emb);
    let mut code = Source {
        id: "code".into(),
        kind: Kind::ClaudeCode,
        path: String::new(),
        person_id: String::new(),
        scope: Scope::Everyone,
        include: vec![],
        exclude: vec!["*helm-live*".into()],
        enabled: true,
        created_at: 1,
    };
    r.db.write(|tx| store::save_source(tx, &code)).unwrap();
    // A note marked superseded in its front matter is left out; one marked live is not.
    let notes = r.root.join("notes");
    write(
        &notes,
        "old.md",
        "---
name: old
metadata:
  status: superseded
---
# Old

words
",
    );
    write(
        &notes,
        "live.md",
        "---
status: active
---
# Live

words
",
    );
    r.add_source("notes", Kind::Folder, &notes, "", Scope::Me);
    ix.pass(None, false);
    assert_eq!(r.hub.keys(":code"), ["s-real"]);
    assert_eq!(r.hub.doc("s-real")["scope"], "everyone");
    assert_eq!(r.hub.doc("s-real")["title"], "Relay work");
    assert!(!r.hub.doc("s-real").to_string().contains("secret"));
    assert_eq!(r.hub.keys(":notes"), ["live.md"]);
    // A second source claims some project folders for another profile: their sessions are filed
    // under that person, and the first source leaves those folders to it.
    let pat =
        r.db.write(|tx| helm_profiles::store::create(tx, "Pat", None, Some("7"), 5))
            .unwrap();
    write(
        &projects.join("claimed-one"),
        "s-pat.jsonl",
        &ask("a question of theirs"),
    );
    r.db.write(|tx| {
        store::save_source(
            tx,
            &Source {
                id: "pat-code".into(),
                kind: Kind::ClaudeCode,
                path: String::new(),
                person_id: pat.id.clone(),
                scope: Scope::Everyone,
                include: vec!["claimed-*".into()],
                exclude: vec![],
                enabled: true,
                created_at: 2,
            },
        )
    })
    .unwrap();
    ix.pass(None, false);
    assert_eq!(r.hub.keys(":pat-code"), ["s-pat"]);
    assert_eq!(
        (
            r.hub.doc("s-pat")["owner"].clone(),
            r.hub.doc("s-pat")["scope"].clone()
        ),
        (json!("7"), json!("everyone"))
    );
    assert_eq!(
        r.hub.keys(":code"),
        ["s-real"],
        "the claimed folder is left to its own source"
    );
    // Without the exclude the test run is read too.
    code.exclude.clear();
    r.db.write(|tx| store::save_source(tx, &code)).unwrap();
    ix.pass(None, false);
    assert_eq!(r.hub.keys(":code"), ["s-real", "s-test"]);
    assert_eq!(r.hub.keys(":pat-code"), ["s-pat"]);
}
