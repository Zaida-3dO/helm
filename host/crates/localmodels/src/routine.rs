//! The model a chat opens on for each source it starts from: new chats that schedules, Telegram,
//! the phone's voice line, room speakers and the app itself start, when they name no model.
//!
//! The user lists up to four models per source, in order (`LocalSettings::source_models`). The pick
//! for a source is the first entry already loaded on the graphics card, else the first installed or
//! startable, else none (the caller then uses the new-chat model, as it did before the lists
//! existed). Preferring what is loaded keeps a new chat from evicting the model the user is working
//! with; the order says which model to load when none of them is. An entry may name a Claude model
//! as well as a local one: a Claude entry never counts as loaded, and is usable while Claude's limits
//! let the chat start. With nothing usable the first Claude entry is the pick, and its chat waits.
//!
//! **Asking which model is loaded never loads one.** Only the servers the list names are asked,
//! side by side with the short timeout, and only through reads that change nothing: Ollama's
//! `/api/ps`, Strata's `/health` (never the probe that can launch Strata) and a llama.cpp server's
//! `/health`. Nothing is asked while local models are unloaded or the card is held: a chat then
//! opens on the list's first Claude model, so Telegram and schedules keep going during a game.

use crate::net::{self, Conn, Http};
use crate::servers::{self as srv, CallError};
use crate::settings::{Server, SourceEntry};
use helm_chats::types::LocalServerKind;
use std::collections::BTreeMap;

/// What a quick read found a server holding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Holds {
    /// It did not answer.
    Down,
    /// It answered, holding these models (`*`: something, without saying what).
    Models(Vec<String>),
    /// A llama.cpp server with its one model loaded, or loading.
    Serving,
    /// Not asked: local servers are switched off for this run.
    Unknown,
}

/// The same model, as a server names it: Ollama's names are compared without `:latest` and
/// without Helm's variant suffix.
pub(crate) fn same(kind: LocalServerKind, a: &str, b: &str) -> bool {
    match kind {
        LocalServerKind::Ollama => {
            srv::norm(srv::variant_base(a)) == srv::norm(srv::variant_base(b))
        }
        _ => a == b,
    }
}

/// Whether a server's last-seen list is known and lacks `model`. An empty or unknown list says
/// nothing: the check before the turn covers that case.
pub(crate) fn missing(kind: LocalServerKind, seen: &[String], model: &str) -> bool {
    !seen.is_empty() && !seen.iter().any(|m| same(kind, m, model))
}

/// The pick for one source: the model (and the effort its entry gives, when it gives one). `seen`
/// is each server's last-seen list of models that can chat, by server id; `startable` says whether
/// Helm starts a server that is down when a turn needs it; `read` asks the named servers what they
/// hold now, and is called at most once, never while `locked`, and only with enabled servers the
/// list names (never for a list whose every entry is a Claude model, which asks nothing).
/// `claude_open` says whether Claude's limits let the chat start on a model now.
pub(crate) fn resolve(
    locked: bool,
    list: &[SourceEntry],
    servers: &[Server],
    seen: &BTreeMap<String, Vec<String>>,
    startable: &dyn Fn(&Server) -> bool,
    claude_open: &dyn Fn(&str) -> bool,
    read: &dyn Fn(&[&Server]) -> BTreeMap<String, Holds>,
) -> Option<(String, Option<String>)> {
    let on_claude = |open: bool| {
        list.iter()
            .filter(|e| !e.model.starts_with(helm_chats::local::PREFIX))
            .find(|e| !open || claude_open(&e.model))
            .map(|e| (e.model.clone(), e.effort.clone()))
    };
    if locked {
        // A local model could not answer now: a Claude entry, or none.
        return on_claude(true).or_else(|| on_claude(false));
    }
    // Each entry and the server it names, when it is a local id. A Claude entry names no server.
    let entries: Vec<(&SourceEntry, Option<(&Server, &str)>)> = list
        .iter()
        .map(|e| {
            let local = helm_chats::local::split(&e.model).and_then(|(server, model)| {
                servers
                    .iter()
                    .find(|s| s.id == server && s.enabled)
                    .map(|s| (s, model))
            });
            (e, local)
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    let mut targets: Vec<&Server> = Vec::new();
    for &(_, local) in &entries {
        if let Some((s, _)) = local {
            if !targets.iter().any(|t| t.id == s.id) {
                targets.push(s);
            }
        }
    }
    // A list of only Claude models asks no server: there is nothing to load.
    let holds = if targets.is_empty() {
        BTreeMap::new()
    } else {
        read(&targets)
    };
    let none: Vec<String> = Vec::new();
    let facts = |s: &Server| {
        (
            seen.get(&s.id).unwrap_or(&none),
            holds.get(&s.id).unwrap_or(&Holds::Unknown),
        )
    };
    // The first entry already loaded on the graphics card. A Claude entry is never loaded.
    for &(e, local) in &entries {
        let Some((s, model)) = local else { continue };
        let (seen_list, holds) = facts(s);
        let loaded = match holds {
            Holds::Models(names) => names.iter().any(|n| {
                same(s.kind, n, model)
                    // A Strata that says only that something is loaded: it is this model when
                    // this is the one model it lists.
                    || (n == "*" && seen_list.len() == 1 && same(s.kind, &seen_list[0], model))
            }),
            Holds::Serving => !missing(s.kind, seen_list, model),
            Holds::Down | Holds::Unknown => false,
        };
        if loaded {
            return Some((e.model.clone(), e.effort.clone()));
        }
    }
    // The first entry installed or startable, or that Claude's limits let start. A local entry
    // whose server is switched off or not set up is not usable.
    for &(e, local) in &entries {
        let Some((s, model)) = local else {
            // No server resolved: usable only when the entry names a Claude model, never when it
            // is a local id whose server is off or missing.
            if !e.model.starts_with(helm_chats::local::PREFIX) && claude_open(&e.model) {
                return Some((e.model.clone(), e.effort.clone()));
            }
            continue;
        };
        let (seen_list, holds) = facts(s);
        let can_start = startable(s);
        let listed = seen_list.iter().any(|m| same(s.kind, m, model));
        // Installed: on its last list, or on a llama.cpp server Helm starts that has no list
        // yet (it serves only the model file its settings name). A Strata loads whatever is
        // named, fetching it when it is not there, so only its own list counts for it. A
        // server that is down and that Helm does not start would refuse the chat's turns.
        let startable_unlisted = can_start && s.kind != LocalServerKind::Strata;
        if (listed || startable_unlisted)
            && !missing(s.kind, seen_list, model)
            && (can_start || *holds != Holds::Down)
        {
            return Some((e.model.clone(), e.effort.clone()));
        }
    }
    on_claude(false)
}

/// The model that can chat which a server has loaded, as the server names it: `seen` is its
/// last-seen list of models that can chat.
pub(crate) fn loaded(kind: LocalServerKind, holds: &Holds, seen: &[String]) -> Option<String> {
    match holds {
        Holds::Models(names) => names.iter().find_map(|n| match (n.as_str(), seen) {
            // Something is loaded, without saying what: the one model it lists.
            ("*", [only]) => Some(only.clone()),
            _ => seen.iter().any(|m| same(kind, n, m)).then(|| n.clone()),
        }),
        Holds::Serving => seen.first().cloned(),
        Holds::Down | Holds::Unknown => None,
    }
}

/// Ask each server what it holds, side by side, with the short timeout. Each entry is the
/// server's id, kind and connection (`None`: it can't be reached as set up). Only reads that
/// change nothing on the server.
pub(crate) fn read_holds(
    http: &Http,
    targets: Vec<(String, LocalServerKind, Option<Conn>)>,
) -> BTreeMap<String, Holds> {
    std::thread::scope(|sc| {
        let handles: Vec<_> = targets
            .iter()
            .map(|(id, kind, conn)| (id.clone(), sc.spawn(move || holds_of(http, *kind, conn))))
            .collect();
        handles
            .into_iter()
            .map(|(id, h)| (id, h.join().unwrap_or(Holds::Unknown)))
            .collect()
    })
}

fn holds_of(http: &Http, kind: LocalServerKind, conn: &Option<Conn>) -> Holds {
    let Some(conn) = conn else {
        return Holds::Down;
    };
    if conn.base == net::OFF {
        return Holds::Unknown;
    }
    let answered = |r: Result<Holds, CallError>| match r {
        Ok(h) => h,
        Err(CallError::Unreachable(_)) => Holds::Down,
        // It answered, but not with a list: nothing known to be loaded.
        Err(_) => Holds::Models(Vec::new()),
    };
    match kind {
        LocalServerKind::Ollama => answered(
            srv::ollama_ps(http, conn)
                .map(|ps| Holds::Models(ps.into_iter().map(|r| r.name).collect())),
        ),
        LocalServerKind::Strata => answered(srv::strata_loaded(http, conn).map(Holds::Models)),
        LocalServerKind::Llamacpp => {
            answered(srv::llama_health(http, conn).map(|health| match health {
                srv::Health::Ready | srv::Health::Loading => Holds::Serving,
                srv::Health::Empty => Holds::Models(Vec::new()),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn server(id: &str, kind: LocalServerKind, enabled: bool) -> Server {
        Server {
            id: id.into(),
            name: id.into(),
            kind,
            base_url: "http://127.0.0.1:1".into(),
            enabled,
            model: None,
            auto_start: false,
            folder: None,
            preset: None,
            chat_cap: None,
            program: None,
            model_file: None,
            draft_file: None,
            args: None,
            need_gb: None,
        }
    }

    #[test]
    fn the_pick_takes_the_first_loaded_model_else_the_first_installed_one() {
        let servers = vec![
            server("ollama", LocalServerKind::Ollama, true),
            server("strata", LocalServerKind::Strata, true),
            server("llama", LocalServerKind::Llamacpp, true),
            server("off", LocalServerKind::Ollama, false),
        ];
        let seen: BTreeMap<String, Vec<String>> = BTreeMap::from([
            ("ollama".into(), vec!["small:latest".into(), "big".into()]),
            ("strata".into(), vec!["flash".into()]),
            ("llama".into(), vec!["example-30b".into()]),
            ("off".into(), vec!["small".into()]),
        ]);
        let m = |v: &[&str]| Holds::Models(v.iter().map(|s| (*s).to_owned()).collect());
        let all_down = || {
            BTreeMap::from([
                ("ollama".to_owned(), Holds::Down),
                ("strata".to_owned(), Holds::Down),
                ("llama".to_owned(), Holds::Down),
            ])
        };
        let with = |id: &str, h: Holds| {
            let mut out = all_down();
            out.insert(id.to_owned(), h);
            out
        };
        let up = || {
            BTreeMap::from([
                ("ollama".to_owned(), m(&[])),
                ("strata".to_owned(), m(&[])),
                ("llama".to_owned(), Holds::Down),
            ])
        };
        // (why, locked, entries as (model, effort), what the servers hold, servers Helm starts,
        // the pick as (model, effort))
        type Row<'a> = (
            &'a str,
            bool,
            Vec<(&'a str, Option<&'a str>)>,
            BTreeMap<String, Holds>,
            Vec<&'a str>,
            Option<(&'a str, Option<&'a str>)>,
        );
        let rows: Vec<Row> = vec![
            (
                "the second entry is loaded: it wins over the first",
                false,
                vec![("local/ollama/big", None), ("local/ollama/small", None)],
                with("ollama", m(&["small-helm-64k"])),
                vec![],
                Some(("local/ollama/small", None)),
            ),
            (
                "the first loaded entry wins",
                false,
                vec![("local/strata/flash", None), ("local/ollama/small", None)],
                BTreeMap::from([
                    ("ollama".to_owned(), m(&["small"])),
                    ("strata".to_owned(), m(&["flash"])),
                ]),
                vec![],
                Some(("local/strata/flash", None)),
            ),
            (
                "nothing loaded: the first installed entry",
                false,
                vec![("local/strata/flash", None), ("local/ollama/big", None)],
                up(),
                vec![],
                Some(("local/strata/flash", None)),
            ),
            (
                "an entry its server no longer lists is skipped",
                false,
                vec![("local/ollama/gone", None), ("local/ollama/big", None)],
                up(),
                vec![],
                Some(("local/ollama/big", None)),
            ),
            (
                "an entry on a switched-off server is skipped",
                false,
                vec![("local/off/small", None), ("local/ollama/big", None)],
                up(),
                vec![],
                Some(("local/ollama/big", None)),
            ),
            (
                "an entry on a server that is down and not started by Helm is skipped",
                false,
                vec![("local/strata/flash", None), ("local/ollama/big", None)],
                with("ollama", m(&[])),
                vec![],
                Some(("local/ollama/big", None)),
            ),
            (
                "a server Helm starts counts as installed while it is down",
                false,
                vec![
                    ("local/llama/example-30b", None),
                    ("local/ollama/big", None),
                ],
                with("ollama", m(&[])),
                vec!["llama"],
                Some(("local/llama/example-30b", None)),
            ),
            (
                "a Strata Helm starts counts only by its list: not listed, it is skipped",
                false,
                vec![("local/strata/other", None), ("local/ollama/big", None)],
                with("ollama", m(&[])),
                vec!["strata"],
                Some(("local/ollama/big", None)),
            ),
            (
                "a llama.cpp server that answers with nothing loaded: the loaded one after it",
                false,
                vec![
                    ("local/llama/example-30b", None),
                    ("local/strata/flash", None),
                ],
                BTreeMap::from([
                    ("llama".to_owned(), m(&[])),
                    ("strata".to_owned(), m(&["flash"])),
                ]),
                vec![],
                Some(("local/strata/flash", None)),
            ),
            (
                "a llama.cpp server with its model loaded",
                false,
                vec![
                    ("local/ollama/big", None),
                    ("local/llama/example-30b", None),
                ],
                BTreeMap::from([
                    ("ollama".to_owned(), m(&[])),
                    ("llama".to_owned(), Holds::Serving),
                ]),
                vec![],
                Some(("local/llama/example-30b", None)),
            ),
            (
                "Strata's `*` is the model when it lists only one",
                false,
                vec![("local/ollama/big", None), ("local/strata/flash", None)],
                BTreeMap::from([
                    ("ollama".to_owned(), m(&[])),
                    ("strata".to_owned(), m(&["*"])),
                ]),
                vec![],
                Some(("local/strata/flash", None)),
            ),
            (
                "Claude's limits hold the first entry: the local one after it",
                false,
                vec![("opus", None), ("local/ollama/big", None)],
                up(),
                vec![],
                Some(("local/ollama/big", None)),
            ),
            (
                "unloaded, and the limits hold one Claude model: the next one",
                true,
                vec![("opus", None), ("sonnet", None)],
                up(),
                vec![],
                Some(("sonnet", None)),
            ),
            (
                "nothing can start: the Claude entry, whose chat waits",
                false,
                vec![("local/ollama/gone", None), ("opus", Some("high"))],
                up(),
                vec![],
                Some(("opus", Some("high"))),
            ),
            (
                "a Claude entry the limits let start is usable as it stands",
                false,
                vec![("sonnet", None)],
                up(),
                vec![],
                Some(("sonnet", None)),
            ),
            (
                "a Claude entry carries its entry's effort",
                false,
                vec![("sonnet", Some("max"))],
                up(),
                vec![],
                Some(("sonnet", Some("max"))),
            ),
            (
                "a loaded local model wins over a Claude entry listed before it",
                false,
                vec![("sonnet", None), ("local/ollama/big", None)],
                with("ollama", m(&["big"])),
                vec![],
                Some(("local/ollama/big", None)),
            ),
            (
                "an entry's effort rides on the picked model",
                false,
                vec![("local/ollama/big", Some("high"))],
                with("ollama", m(&["big"])),
                vec![],
                Some(("local/ollama/big", Some("high"))),
            ),
            (
                "unloaded: no pick and no server asked",
                true,
                vec![("local/ollama/small", None)],
                with("ollama", m(&["small"])),
                vec![],
                None,
            ),
            (
                "unloaded: the first Claude entry, wherever it stands",
                true,
                vec![("local/ollama/small", None), ("sonnet", Some("high"))],
                with("ollama", m(&["small"])),
                vec![],
                Some(("sonnet", Some("high"))),
            ),
            ("an empty list: no pick", false, vec![], up(), vec![], None),
            (
                "nothing usable: no pick",
                false,
                vec![
                    ("local/off/small", None),
                    ("local/ollama/gone", None),
                    ("local/nowhere/x", None),
                ],
                all_down(),
                vec![],
                None,
            ),
        ];
        for (why, locked, list, holds, starts, want) in rows {
            let list: Vec<SourceEntry> = list
                .iter()
                .map(|(m, e)| SourceEntry {
                    model: (*m).to_owned(),
                    effort: e.map(str::to_owned),
                })
                .collect();
            let asked: RefCell<Vec<Vec<String>>> = RefCell::default();
            let got = resolve(
                locked,
                &list,
                &servers,
                &seen,
                &|s| starts.contains(&s.id.as_str()),
                // In this table Claude's limits hold one model.
                &|model| model != "opus",
                &|t| {
                    asked
                        .borrow_mut()
                        .push(t.iter().map(|s| s.id.clone()).collect());
                    holds.clone()
                },
            );
            assert_eq!(
                got,
                want.map(|(m, e)| (m.to_owned(), e.map(str::to_owned))),
                "{why}"
            );
            let asked = asked.into_inner();
            assert!(asked.len() <= 1, "{why}: asked once at most");
            if locked || list.is_empty() {
                assert!(asked.is_empty(), "{why}: nobody is asked");
            }
            // A list of only Claude models asks no server: there is nothing to load.
            if list.iter().all(|e| !e.model.starts_with("local/")) {
                assert!(asked.is_empty(), "{why}: a Claude-only list asks nobody");
            }
            for ids in &asked {
                assert!(
                    ids.iter().all(|id| id != "off"),
                    "{why}: a switched-off server is never asked"
                );
            }
        }
        // Strata's `*` says nothing when it lists more than one model.
        let two: BTreeMap<String, Vec<String>> =
            BTreeMap::from([("strata".into(), vec!["flash".into(), "other".into()])]);
        let got = resolve(
            false,
            &[
                SourceEntry {
                    model: "local/strata/other".into(),
                    effort: None,
                },
                SourceEntry {
                    model: "local/strata/flash".into(),
                    effort: None,
                },
            ],
            &servers,
            &two,
            &|_| false,
            &|_| true,
            &|_| BTreeMap::from([("strata".to_owned(), m(&["*"]))]),
        );
        assert_eq!(
            got,
            Some(("local/strata/other".to_owned(), None)),
            "the first installed"
        );
        assert!(missing(LocalServerKind::Ollama, &["a:latest".into()], "x"));
        assert!(!missing(LocalServerKind::Ollama, &["a:latest".into()], "a"));
        assert!(!missing(LocalServerKind::Strata, &[], "anything"));
        // A Strata Helm starts, with no list seen at all, offers nothing.
        let unseen: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let got = resolve(
            false,
            &[SourceEntry {
                model: "local/strata/flash".into(),
                effort: None,
            }],
            &servers,
            &unseen,
            &|_| true,
            &|_| true,
            &|_| BTreeMap::from([("strata".to_owned(), Holds::Down)]),
        );
        assert_eq!(
            got, None,
            "an unknown Strata list is never taken as installed"
        );
    }
}
