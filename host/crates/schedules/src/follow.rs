//! A run after it was sent: whether the chat finished it, is being tried again, or failed.
//!
//! Handing a message to a chat is not the end of a run. Each tick, [`runs`] looks up what became
//! of every recent run that is still open: its message, the turn that read it, and what Helm did
//! about it if that turn failed ([`helm_chats::recovery`]).

use crate::store::SErr;
use crate::types::RunStatus;
use helm_chats::outcome::TurnOutcome;
use rusqlite::{params, Transaction};

/// What is known about a run's message and its turn.
#[derive(Debug, Default)]
struct Seen {
    /// The message's state; `None` when it is gone with its chat.
    message: Option<String>,
    /// How the turn that read it ended; `None` while there is none, or it goes on.
    turn: Option<TurnOutcome>,
    /// A restart cut that turn off, and this is how the one that carries it on ended. A turn
    /// that ended in an error with no failure kept was cut off the same way: the app was closing
    /// under it.
    carried: Option<Carried>,
    /// The newest failure of the chat since the run began: its state and error.
    failure: Option<(String, String)>,
}

#[derive(Debug, PartialEq)]
enum Carried {
    /// It is still owed, or goes on.
    Open,
    Ended(TurnOutcome),
}

/// Why a run whose turn ended in an error failed.
const CUT_SHORT: &str = "It failed before it finished.";

/// Where a run stands, and why it failed.
fn judge(seen: &Seen) -> (RunStatus, Option<String>) {
    let failed = |why: &str| (RunStatus::Failed, Some(why.to_owned()));
    let failure = seen.failure.as_ref().map(|(s, e)| (s.as_str(), e.as_str()));
    let first_line = |e: &str| {
        e.lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(240)
            .collect::<String>()
    };
    match (seen.message.as_deref(), seen.turn, failure) {
        (None, _, _) => (
            RunStatus::Uncertain,
            Some("Its message was deleted.".to_owned()),
        ),
        (_, Some(TurnOutcome::Complete), _) => (RunStatus::Done, None),
        (_, _, Some(("retrying", why))) => (RunStatus::Retrying, Some(first_line(why))),
        (_, Some(_), Some(("recovered", _))) => (RunStatus::Done, None),
        (Some("uncertain" | "rejected" | "withdrawn"), ..) => failed("The message was not sent."),
        (_, _, Some(("left" | "known", why))) => failed(&first_line(why)),
        (_, Some(_), _) if seen.carried == Some(Carried::Open) => (RunStatus::Started, None),
        (_, Some(_), _) if seen.carried == Some(Carried::Ended(TurnOutcome::Complete)) => {
            (RunStatus::Done, None)
        }
        (_, Some(TurnOutcome::Failed | TurnOutcome::Error), _) => failed(CUT_SHORT),
        (_, Some(_), _) => failed("It was stopped before it finished."),
        (_, None, _) => (RunStatus::Started, None),
    }
}

/// Bring every open run up to date. Returns how many changed.
pub fn runs(tx: &Transaction<'_>) -> Result<usize, SErr> {
    type Row = (String, i64, String, Option<String>, Seen);
    let open: Vec<Row> = {
        let mut st = tx.prepare(
            "SELECT r.schedule_id, r.scheduled_at, r.status, r.error, s.state, u.status, f.state, f.error,
                    CASE WHEN u.status NOT IN ('interrupted', 'error') THEN NULL
                         -- After an error only Helm's own message carries a run on: a later
                         -- run or a person's message says nothing about this one.
                         WHEN EXISTS(SELECT 1 FROM restart_continuations o WHERE o.chat_id = r.chat_id)
                           OR EXISTS(SELECT 1 FROM submissions w
                                     LEFT JOIN submission_meta q ON q.submission_id = w.id
                                     WHERE w.chat_id = r.chat_id
                                       AND w.state IN ('saved', 'queued', 'dispatching', 'accepted')
                                       AND (u.status = 'interrupted' OR q.origin = 'app'))
                         THEN 'open'
                         ELSE (SELECT CASE WHEN n.ended_at IS NULL THEN 'open' ELSE n.status END
                               FROM runs n WHERE n.chat_id = r.chat_id AND n.id <> u.id
                                 AND n.started_at >= u.ended_at AND n.status <> 'interrupted'
                                 AND (u.status = 'interrupted' OR EXISTS(SELECT 1
                                      FROM submission_meta q
                                      WHERE q.run_id = n.id AND q.origin = 'app'))
                               ORDER BY n.started_at LIMIT 1) END
             FROM schedule_runs r
             LEFT JOIN submissions s ON s.id = r.submission_id
             LEFT JOIN submission_meta m ON m.submission_id = r.submission_id
             LEFT JOIN runs u ON u.id = m.run_id AND u.ended_at IS NOT NULL
             LEFT JOIN chat_failures f ON f.id =
                 (SELECT max(id) FROM chat_failures WHERE chat_id = r.chat_id AND last_at >= r.started_at)
             WHERE r.status IN ('started', 'retrying')
                -- Closed while the app was closing, and the chat may have finished it since.
                OR (r.status = 'failed' AND r.error = ?1 AND u.status = 'error' AND f.id IS NULL)",
        )?;
        let rows = st.query_map([CUT_SHORT], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                Seen {
                    message: r.get(4)?,
                    turn: r
                        .get::<_, Option<String>>(5)?
                        .and_then(|w| TurnOutcome::parse(&w)),
                    failure: r.get::<_, Option<String>>(6)?.zip(r.get(7)?),
                    carried: r.get::<_, Option<String>>(8)?.and_then(|w| {
                        if w == "open" {
                            return Some(Carried::Open);
                        }
                        TurnOutcome::parse(&w).map(Carried::Ended)
                    }),
                },
            ))
        })?;
        rows.collect::<Result<_, _>>()?
    };
    let mut changed = 0;
    for (schedule, slot, was, why_was, seen) in open {
        let (status, why) = judge(&seen);
        if (status.as_str(), &why) == (was.as_str(), &why_was) {
            continue;
        }
        changed += tx.execute(
            "UPDATE schedule_runs SET status = ?3, error = ?4
             WHERE schedule_id = ?1 AND scheduled_at = ?2",
            params![schedule, slot, status.as_str(), why],
        )?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use RunStatus as S;
    use TurnOutcome as O;

    #[test]
    fn a_run_is_followed_to_its_end() {
        let ended = |o| Some(Carried::Ended(o));
        // A turn that ended in an error as the app closed reads by what carried it on too.
        let closed = Seen {
            message: Some("complete".into()),
            turn: Some(O::Error),
            carried: ended(O::Complete),
            failure: None,
        };
        assert_eq!(judge(&closed).0, S::Done);
        // A turn a restart cut off, by what became of the one that carries it on.
        for (carried, want) in [
            (Some(Carried::Open), S::Started),
            (ended(O::Complete), S::Done),
            (ended(O::Stopped), S::Failed),
            (None, S::Failed),
        ] {
            let seen = Seen {
                message: Some("complete".into()),
                turn: Some(O::Interrupted),
                carried,
                failure: None,
            };
            assert_eq!(judge(&seen).0, want, "{seen:?}");
        }
        // (its message, its turn, the chat's failure) -> the run
        let rows = [
            (Some("saved"), None, None, S::Started),
            (Some("delivered"), None, None, S::Started),
            (Some("complete"), Some(O::Complete), None, S::Done),
            (
                Some("saved"),
                Some(O::Failed),
                Some("retrying"),
                S::Retrying,
            ),
            (
                Some("delivered"),
                Some(O::Error),
                Some("retrying"),
                S::Retrying,
            ),
            // Carried on in a later turn, and that one finished.
            (
                Some("delivered"),
                Some(O::Error),
                Some("recovered"),
                S::Done,
            ),
            (Some("delivered"), Some(O::Error), Some("left"), S::Failed),
            (Some("saved"), None, Some("known"), S::Failed),
            (Some("complete"), Some(O::Stopped), None, S::Failed),
            (Some("rejected"), None, None, S::Failed),
            (None, None, None, S::Uncertain),
        ];
        for (message, turn, failure, want) in rows {
            let seen = Seen {
                message: message.map(str::to_owned),
                turn,
                carried: None,
                failure: failure.map(|s| (s.to_owned(), "boom\ndetail".to_owned())),
            };
            let (status, why) = judge(&seen);
            assert_eq!(status, want, "{seen:?}");
            assert_eq!(
                why.is_none(),
                matches!(want, S::Started | S::Done),
                "{seen:?}"
            );
            assert!(why.is_none_or(|w| !w.contains("detail")));
        }
    }
}
