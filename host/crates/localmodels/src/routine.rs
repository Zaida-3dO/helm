//! The local model routine work opens on: new chats that schedules, Telegram, the phone's voice
//! line and room speakers start, when their own saved model is blank.
//!
//! The user lists up to four local models in order (`LocalSettings::routine`). The pick is the
//! first of them already loaded on the graphics card, else the first one that is installed, else
//! none (the caller then uses the new-chat model, as it did before the list existed). Preferring
//! what is loaded keeps a routine message from evicting the model the user is working with; the
//! order says which model to load when none of them is.
//!
//! **Asking which model is loaded never loads one.** Only the servers the list names are asked,
//! side by side with the short timeout, and only through reads that change nothing: Ollama's
//! `/api/ps`, Strata's `/health` (never the probe that can launch Strata) and a llama.cpp server's
//! `/health`. Nothing is asked while local models are unloaded: routine work then opens on the
//! new-chat model, so a Claude default keeps Telegram answering during a game.

use crate::net::{self, Conn, Http};
use crate::servers::{self as srv, CallError};
use crate::settings::Server;
use helm_chats::types::LocalServerKind;
use std::collections::BTreeMap;

/// What a quick read found a server holding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Holds {
    /// It did not answer.
    Down,
    /// It answered, holding these models (`*`: something, without saying what).
    Models(Vec<String>),
    /// A llama.cpp server that answers, ready or still loading: it holds the one model it serves.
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

/// The pick. `seen` is each server's last-seen list of models that can chat, by server id;
/// `startable` says whether Helm starts a server that is down when a turn needs it; `read` asks
/// the named servers what they hold now, and is called at most once, never while `locked`, and
/// only with enabled servers the list names.
pub(crate) fn resolve(
    locked: bool,
    list: &[String],
    servers: &[Server],
    seen: &BTreeMap<String, Vec<String>>,
    startable: &dyn Fn(&Server) -> bool,
    read: &dyn Fn(&[&Server]) -> BTreeMap<String, Holds>,
) -> Option<String> {
    if locked {
        return None;
    }
    let entries: Vec<(&String, &Server, &str)> = list
        .iter()
        .filter_map(|id| {
            let (server, model) = helm_chats::local::split(id)?;
            let s = servers.iter().find(|s| s.id == server && s.enabled)?;
            Some((id, s, model))
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    let mut targets: Vec<&Server> = Vec::new();
    for (_, s, _) in &entries {
        if !targets.iter().any(|t| t.id == s.id) {
            targets.push(s);
        }
    }
    let holds = read(&targets);
    let none: Vec<String> = Vec::new();
    let facts = |s: &Server| {
        (
            seen.get(&s.id).unwrap_or(&none),
            holds.get(&s.id).unwrap_or(&Holds::Unknown),
        )
    };
    let resident = entries.iter().find(|&&(_, s, model)| {
        let (seen, holds) = facts(s);
        match holds {
            Holds::Models(names) => names.iter().any(|n| {
                same(s.kind, n, model)
                    // A Strata that says only that something is loaded: it is this model when
                    // this is the one model it lists.
                    || (n == "*" && seen.len() == 1 && same(s.kind, &seen[0], model))
            }),
            Holds::Serving => !missing(s.kind, seen, model),
            Holds::Down | Holds::Unknown => false,
        }
    });
    if let Some((id, _, _)) = resident {
        return Some((*id).clone());
    }
    entries
        .iter()
        .find(|&&(_, s, model)| {
            let (seen, holds) = facts(s);
            let can_start = startable(s);
            let listed = seen.iter().any(|m| same(s.kind, m, model));
            // Installed: on its last list, or on a llama.cpp server Helm starts that has no list
            // yet (it serves only the model file its settings name). A Strata loads whatever is
            // named, fetching it when it is not there, so only its own list counts for it. A
            // server that is down and that Helm does not start would refuse the chat's turns.
            let startable_unlisted = can_start && s.kind != LocalServerKind::Strata;
            (listed || startable_unlisted)
                && !missing(s.kind, seen, model)
                && (can_start || *holds != Holds::Down)
        })
        .map(|(id, _, _)| (*id).clone())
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
            answered(srv::llama_health(http, conn).map(|_| Holds::Serving))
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
    fn routine_work_takes_the_first_loaded_model_else_the_first_installed_one() {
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
        // (why, locked, list, what the servers hold, servers Helm starts, the pick)
        type Row<'a> = (
            &'a str,
            bool,
            Vec<&'a str>,
            BTreeMap<String, Holds>,
            Vec<&'a str>,
            Option<&'a str>,
        );
        let rows: Vec<Row> = vec![
            (
                "the second entry is loaded: it wins over the first",
                false,
                vec!["local/ollama/big", "local/ollama/small"],
                with("ollama", m(&["small-helm-64k"])),
                vec![],
                Some("local/ollama/small"),
            ),
            (
                "the first loaded entry wins",
                false,
                vec!["local/strata/flash", "local/ollama/small"],
                BTreeMap::from([
                    ("ollama".to_owned(), m(&["small"])),
                    ("strata".to_owned(), m(&["flash"])),
                ]),
                vec![],
                Some("local/strata/flash"),
            ),
            (
                "nothing loaded: the first installed entry",
                false,
                vec!["local/strata/flash", "local/ollama/big"],
                up(),
                vec![],
                Some("local/strata/flash"),
            ),
            (
                "an entry its server no longer lists is skipped",
                false,
                vec!["local/ollama/gone", "local/ollama/big"],
                up(),
                vec![],
                Some("local/ollama/big"),
            ),
            (
                "an entry on a switched-off server is skipped",
                false,
                vec!["local/off/small", "local/ollama/big"],
                up(),
                vec![],
                Some("local/ollama/big"),
            ),
            (
                "an entry on a server that is down and not started by Helm is skipped",
                false,
                vec!["local/strata/flash", "local/ollama/big"],
                with("ollama", m(&[])),
                vec![],
                Some("local/ollama/big"),
            ),
            (
                "a server Helm starts counts as installed while it is down",
                false,
                vec!["local/llama/example-30b", "local/ollama/big"],
                with("ollama", m(&[])),
                vec!["llama"],
                Some("local/llama/example-30b"),
            ),
            (
                "a Strata Helm starts counts only by its list: not listed, it is skipped",
                false,
                vec!["local/strata/other", "local/ollama/big"],
                with("ollama", m(&[])),
                vec!["strata"],
                Some("local/ollama/big"),
            ),
            (
                "a llama.cpp server that answers holds the model it serves",
                false,
                vec!["local/ollama/big", "local/llama/example-30b"],
                BTreeMap::from([
                    ("ollama".to_owned(), m(&[])),
                    ("llama".to_owned(), Holds::Serving),
                ]),
                vec![],
                Some("local/llama/example-30b"),
            ),
            (
                "Strata's `*` is the model when it lists only one",
                false,
                vec!["local/ollama/big", "local/strata/flash"],
                BTreeMap::from([
                    ("ollama".to_owned(), m(&[])),
                    ("strata".to_owned(), m(&["*"])),
                ]),
                vec![],
                Some("local/strata/flash"),
            ),
            (
                "unloaded: no pick and no server asked",
                true,
                vec!["local/ollama/small"],
                with("ollama", m(&["small"])),
                vec![],
                None,
            ),
            ("an empty list: no pick", false, vec![], up(), vec![], None),
            (
                "nothing usable: no pick",
                false,
                vec!["local/off/small", "local/ollama/gone", "local/nowhere/x"],
                all_down(),
                vec![],
                None,
            ),
        ];
        for (why, locked, list, holds, starts, want) in rows {
            let list: Vec<String> = list.iter().map(|s| (*s).to_owned()).collect();
            let asked: RefCell<Vec<Vec<String>>> = RefCell::default();
            let got = resolve(
                locked,
                &list,
                &servers,
                &seen,
                &|s| starts.contains(&s.id.as_str()),
                &|t| {
                    asked
                        .borrow_mut()
                        .push(t.iter().map(|s| s.id.clone()).collect());
                    holds.clone()
                },
            );
            assert_eq!(got.as_deref(), want, "{why}");
            let asked = asked.into_inner();
            assert!(asked.len() <= 1, "{why}: asked once at most");
            if locked || list.is_empty() {
                assert!(asked.is_empty(), "{why}: nobody is asked");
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
                "local/strata/other".to_owned(),
                "local/strata/flash".to_owned(),
            ],
            &servers,
            &two,
            &|_| false,
            &|_| BTreeMap::from([("strata".to_owned(), m(&["*"]))]),
        );
        assert_eq!(
            got.as_deref(),
            Some("local/strata/other"),
            "the first installed"
        );
        assert!(missing(LocalServerKind::Ollama, &["a:latest".into()], "x"));
        assert!(!missing(LocalServerKind::Ollama, &["a:latest".into()], "a"));
        assert!(!missing(LocalServerKind::Strata, &[], "anything"));
        // A Strata Helm starts, with no list seen at all, offers nothing.
        let unseen: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let got = resolve(
            false,
            &["local/strata/flash".to_owned()],
            &servers,
            &unseen,
            &|_| true,
            &|_| BTreeMap::from([("strata".to_owned(), Holds::Down)]),
        );
        assert_eq!(
            got, None,
            "an unknown Strata list is never taken as installed"
        );
    }
}
