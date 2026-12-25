//! The one set of rules on Claude's plan limits: may this turn start on Claude now, and if not,
//! when.
//!
//! A plan has two windows, five hours and a week, and each fills up as Claude is used. Three
//! questions decide ([`Plan::may_start`]):
//!
//! 1. **Has Claude itself said no?** A refusal shuts its window for everybody until that window
//!    resets. Nothing is sent meanwhile, because it could only be refused again.
//! 2. **Whose turn is it?** ([`Who`])
//!    - *A message a person wrote* goes for as long as Claude answers at all: no figure holds it.
//!    - *Work a person started* may fill every five-hour window and stops at a share of the week
//!      (`claudeWeekPct`, 90 unless changed), so a little is left at the end. The person can allow
//!      one piece of work more.
//!    - *Work that starts by itself* keeps pace with the clock: it goes only while the share of a
//!      window that is used is below the share of the window that has gone by, so nobody finds the
//!      allowance spent by something they did not ask for. The first tenth of a window is free.
//! 3. **Is the window full?** From [`FULL_PCT`] what is left is for a person's own messages.
//!
//! Every "wait" carries the time it ends. Where nothing is known about a window, it holds nothing.
//!
//! The figures are the row the usage meter keeps. That row belongs to the usage crate; it is read
//! here by name and field so that crates far below it (chats, gatekeeper) can ask without a
//! dependency cycle. A figure counts until its window resets, however old it is: use only climbs
//! inside a window, so an old figure is never too high.

use crate::db::Database;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

/// A window counts as full from here: the figures come in whole percents and run a little behind.
pub const FULL_PCT: f64 = 98.0;
/// The share of the week that work a person started may use, unless they change it.
pub const DEFAULT_WEEK_PCT: u64 = 90;
/// The share a person's yes gives a piece of work first; the next yes gives it all of the week.
pub const MORE_WEEK_PCT: u64 = 95;
/// How much of a window work that starts by itself may use before the clock matters.
const FREE_PCT: f64 = 10.0;
/// How long a window whose reset time nobody knows stays shut after a refusal.
pub const UNKNOWN_RESET_MS: i64 = 30 * 60_000;

const HOUR_MS: i64 = 3_600_000;

/// One of the plan's two windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Window {
    FiveHour,
    Week,
}

impl Window {
    pub fn length_ms(self) -> i64 {
        match self {
            Self::FiveHour => 5 * HOUR_MS,
            Self::Week => 7 * 24 * HOUR_MS,
        }
    }

    /// The field of the stored row that holds this window's figure.
    fn key(self) -> &'static str {
        match self {
            Self::FiveHour => "fiveHour",
            Self::Week => "weekly",
        }
    }
}

/// Claude refused a turn: the window it named is shut until `until`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    pub window: Window,
    /// The model family the limit is for ("opus"); `None` when it is for every model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub until: i64,
    /// When Claude said so.
    pub at: i64,
}

impl Refusal {
    /// Whether it stops a chat on `model` (an unknown model is stopped by a plan-wide limit only).
    fn stops(&self, model: Option<&str>) -> bool {
        match &self.model {
            None => true,
            Some(family) => model.is_some_and(|m| m.to_lowercase().contains(family.as_str())),
        }
    }
}

/// Whose turn asks to start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    /// A message a person wrote themselves.
    Person,
    /// The next turn of work a person started, with the share of the week they allowed this
    /// piece of work when it is not the usual one.
    TheirWork { week_pct: Option<u64> },
    /// Work that started by itself, with the share of the week a person allowed it, if they did.
    Itself { week_pct: Option<u64> },
}

/// Why a turn waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Why {
    /// Claude refused a turn in this window, or its figure reads full for this work.
    Full,
    /// The work has used its share of the week.
    WeekShare,
    /// It started by itself and has used more than the time gone by allows.
    Pace,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::WeekShare => "weekShare",
            Self::Pace => "pace",
        }
    }
}

/// A turn that has to wait: for what, how full that window reads, and until when.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wait {
    pub why: Why,
    pub window: Window,
    pub pct: Option<f64>,
    /// For [`Why::WeekShare`]: the share of the week the work has used.
    pub share: Option<u64>,
    pub until: i64,
}

impl Wait {
    /// The share a person's next yes gives work that waits at its share of the week.
    pub fn next_share(&self) -> Option<u64> {
        Some(next_share(self.share?, self.pct))
    }
}

/// The share to offer work that may use `share` percent of a week that reads `used`: one that lets
/// it go on.
pub fn next_share(share: u64, used: Option<f64>) -> u64 {
    if share < MORE_WEEK_PCT && used.is_none_or(|u| u < MORE_WEEK_PCT as f64) {
        MORE_WEEK_PCT
    } else {
        100
    }
}

/// One window's figure while it counts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Figure {
    /// The percent in use, 0 to 100.
    pub pct: f64,
    pub resets_at: i64,
}

/// The plan as it stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub five_hour: Option<Figure>,
    pub week: Option<Figure>,
    pub refusals: Vec<Refusal>,
    /// The share of the week a person's work may use (`claudeWeekPct`).
    pub week_pct: u64,
}

/// The figure for one window of the stored row, while it counts.
fn figure(row: &serde_json::Value, window: Window, now: i64) -> Option<Figure> {
    let w = row.get(window.key())?;
    let pct = w.get("pct")?.as_f64().filter(|p| p.is_finite())?;
    // A figure without a reset time cannot belong to a window longer than its own length.
    let resets_at = w
        .get("resetsAt")
        .and_then(|v| v.as_i64())
        .or_else(|| Some(w.get("at")?.as_i64()? + window.length_ms()))?;
    (resets_at > now).then_some(Figure { pct, resets_at })
}

/// The plan as the stored row and the settings have it. Nothing stored is an empty plan, which
/// holds nothing.
pub fn read(db: &Database, now: i64) -> Plan {
    db.snapshot(|tx| read_in(tx, now)).unwrap_or(Plan {
        week_pct: DEFAULT_WEEK_PCT,
        ..Plan::default()
    })
}

/// [`read`] inside a transaction.
pub fn read_in(tx: &rusqlite::Transaction<'_>, now: i64) -> rusqlite::Result<Plan> {
    let week_pct = crate::prefs::read(tx, crate::prefs::CLAUDE_WEEK_PCT.name())
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_WEEK_PCT);
    let row: Option<serde_json::Value> = tx
        .query_row("SELECT body FROM plan_usage WHERE id = 1", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        // A database without the meter's table (a test, a first start) has no figures.
        .unwrap_or(None)
        .and_then(|b| serde_json::from_str(&b).ok());
    let Some(row) = row else {
        return Ok(Plan {
            week_pct,
            ..Plan::default()
        });
    };
    let mut refusals: Vec<Refusal> = row
        .get("refusals")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    refusals.retain(|r| r.until > now);
    Ok(Plan {
        five_hour: figure(&row, Window::FiveHour, now),
        week: figure(&row, Window::Week, now),
        refusals,
        week_pct,
    })
}

impl Plan {
    pub fn figure(&self, window: Window) -> Option<Figure> {
        match window {
            Window::FiveHour => self.five_hour,
            Window::Week => self.week,
        }
    }

    /// What keeps a turn of `who` on `model` from starting now; `None` when it may go. Of several
    /// reasons, the one that lasts longest.
    pub fn may_start(&self, who: Who, model: Option<&str>, now: i64) -> Option<Wait> {
        let refused = self
            .refusals
            .iter()
            .filter(|r| r.until > now && r.stops(model))
            .map(|r| Wait {
                why: Why::Full,
                window: r.window,
                pct: self.figure(r.window).map(|f| f.pct),
                share: None,
                until: r.until,
            });
        // A person's own message is held by a refusal only: a figure is a reading, and what is
        // left of the allowance is theirs to use.
        let share = match who {
            Who::Person => None,
            Who::TheirWork { week_pct } | Who::Itself { week_pct } => {
                Some(week_pct.unwrap_or(self.week_pct))
            }
        };
        let by_figure = [Window::FiveHour, Window::Week]
            .into_iter()
            .filter_map(|window| {
                let (f, share) = (self.figure(window)?, share?);
                let wait = |why, until| {
                    Some(Wait {
                        why,
                        window,
                        pct: Some(f.pct),
                        share: (why == Why::WeekShare).then_some(share),
                        until,
                    })
                };
                if f.pct >= FULL_PCT {
                    return wait(Why::Full, f.resets_at);
                }
                if window == Window::Week && f.pct >= share as f64 {
                    return wait(Why::WeekShare, f.resets_at);
                }
                if matches!(who, Who::Itself { .. }) && f.pct >= FREE_PCT {
                    // The moment the time gone by catches up with what is used.
                    let started = f.resets_at - window.length_ms();
                    let level = started + (window.length_ms() as f64 * f.pct / 100.0) as i64;
                    if level > now {
                        return wait(Why::Pace, level.min(f.resets_at));
                    }
                }
                None
            });
        refused.chain(by_figure).max_by_key(|w| w.until)
    }

    /// Whether the allowance is used up for everything but a person's own message, and until
    /// when: what the small jobs around chats ask before they call Claude.
    pub fn shut(&self, now: i64) -> Option<Wait> {
        let all = Who::TheirWork {
            week_pct: Some(100),
        };
        self.may_start(all, None, now)
    }
}

/// [`Plan::shut`] for a caller with only the database.
pub fn claude_shut(db: &Database, now: i64) -> Option<Wait> {
    read(db, now).shut(now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::MigrationRegistry;
    use serde_json::json;

    const NOW: i64 = 1_000_000_000_000;
    const MIN: i64 = 60_000;

    fn with_row(body: Option<serde_json::Value>) -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let reg = MigrationRegistry::new();
        let db = Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap();
        db.write(|tx| {
            if let Some(b) = body {
                tx.execute_batch(
                    "CREATE TABLE plan_usage (id INTEGER PRIMARY KEY, body TEXT NOT NULL, updated_at INTEGER NOT NULL);",
                )?;
                tx.execute(
                    "INSERT INTO plan_usage(id, body, updated_at) VALUES (1, ?1, 0)",
                    [b.to_string()],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
        (dir, db)
    }

    #[test]
    fn who_may_start_and_until_when() {
        let hour = HOUR_MS;
        let day = 24 * hour;
        let person = Who::Person;
        let work = Who::TheirWork { week_pct: None };
        let more = Who::TheirWork { week_pct: Some(95) };
        let itself = Who::Itself { week_pct: None };
        // (five-hour percent and time to its reset, week percent and time to its reset, who, answer)
        type F = Option<(f64, i64)>;
        type Want = Option<(Why, Window, i64)>;
        let table: Vec<(F, F, Who, Want)> = vec![
            // Nothing known holds nobody.
            (None, None, itself, None),
            // A person's work fills the five-hour window; work that starts by itself keeps to the
            // clock: at 60% used with half the window gone, it waits until 60% has gone.
            (Some((90.0, hour)), None, work, None),
            (Some((40.0, 150 * MIN)), None, itself, None),
            (
                Some((60.0, 150 * MIN)),
                None,
                itself,
                Some((Why::Pace, Window::FiveHour, 30 * MIN)),
            ),
            // The first tenth of a fresh window is free.
            (Some((9.0, 5 * hour - MIN)), None, itself, None),
            // The last of a window is for a person's own messages: only a refusal holds those.
            (
                Some((98.0, hour)),
                None,
                work,
                Some((Why::Full, Window::FiveHour, hour)),
            ),
            (Some((100.0, hour)), Some((99.0, day)), person, None),
            // The week: a person's own message uses what their work leaves; a yes moves the line.
            (None, Some((91.0, day)), person, None),
            (
                None,
                Some((90.0, day)),
                work,
                Some((Why::WeekShare, Window::Week, day)),
            ),
            (None, Some((91.0, day)), more, None),
            (
                None,
                Some((95.0, day)),
                more,
                Some((Why::WeekShare, Window::Week, day)),
            ),
            // Late in the week the clock allows more than the share does.
            (
                None,
                Some((92.0, hour)),
                itself,
                Some((Why::WeekShare, Window::Week, hour)),
            ),
            // Of two reasons, the one that lasts longest is told.
            (
                Some((99.0, hour)),
                Some((90.0, day)),
                work,
                Some((Why::WeekShare, Window::Week, day)),
            ),
        ];
        for (five, week, who, want) in table {
            let fig = |f: F| {
                f.map(|(pct, left)| Figure {
                    pct,
                    resets_at: NOW + left,
                })
            };
            let plan = Plan {
                five_hour: fig(five),
                week: fig(week),
                refusals: vec![],
                week_pct: DEFAULT_WEEK_PCT,
            };
            let got = plan
                .may_start(who, None, NOW)
                .map(|w| (w.why, w.window, w.until - NOW));
            assert_eq!(got, want, "{five:?} {week:?} {who:?}");
        }
    }

    #[test]
    fn a_yes_offers_a_share_that_lets_the_work_go_on() {
        for (share, used, offer) in [
            (90, Some(91.0), 95),
            (90, Some(96.0), 100),
            (95, Some(95.0), 100),
            (90, None, 95),
        ] {
            assert_eq!(next_share(share, used), offer, "{share} {used:?}");
        }
    }

    #[test]
    fn a_refusal_shuts_its_window_for_all_or_for_one_model() {
        let refusal = |model: Option<&str>, until| Refusal {
            window: Window::FiveHour,
            model: model.map(str::to_owned),
            until,
            at: NOW - MIN,
        };
        let plan = |r| Plan {
            five_hour: Some(Figure {
                pct: 20.0,
                resets_at: NOW + HOUR_MS,
            }),
            refusals: vec![r],
            week_pct: DEFAULT_WEEK_PCT,
            ..Plan::default()
        };
        let all = plan(refusal(None, NOW + HOUR_MS));
        let w = all.shut(NOW).expect("shut for everyone");
        // The figure still reads low, because it runs behind: the refusal wins.
        assert_eq!(
            (w.why, w.until, w.pct),
            (Why::Full, NOW + HOUR_MS, Some(20.0))
        );
        assert!(all.shut(NOW + HOUR_MS).is_none(), "open again at the reset");
        let one = plan(refusal(Some("opus"), NOW + HOUR_MS));
        assert!(one
            .may_start(Who::Person, Some("claude-Opus-9"), NOW)
            .is_some());
        assert!(one.may_start(Who::Person, Some("sonnet"), NOW).is_none());
        assert!(one.shut(NOW).is_none());
    }

    #[test]
    fn the_stored_row_counts_until_its_window_resets() {
        let win = |pct: f64, resets: i64| json!({"pct": pct, "resetsAt": resets, "at": NOW - 9 * HOUR_MS});
        let (_d, db) = with_row(Some(json!({
            "fiveHour": win(99.0, NOW - 1),
            "weekly": win(91.0, NOW + HOUR_MS),
            "refusals": [
                {"window": "fiveHour", "until": NOW - 1, "at": NOW - HOUR_MS},
                {"window": "week", "until": NOW + MIN, "at": NOW - HOUR_MS, "model": "opus"},
            ],
        })));
        let plan = read(&db, NOW);
        assert_eq!(plan.five_hour, None, "that window has begun again");
        assert_eq!(plan.week.map(|f| f.pct), Some(91.0), "old, and still true");
        assert_eq!(plan.refusals.len(), 1);
        assert_eq!(plan.week_pct, DEFAULT_WEEK_PCT);
        db.write(|tx| crate::prefs::set(tx, crate::prefs::CLAUDE_WEEK_PCT, &json!(95)))
            .unwrap();
        assert!(read(&db, NOW)
            .may_start(Who::Itself { week_pct: None }, None, NOW)
            .is_none());
        // No meter, no row, or a row that does not parse: nothing is known, nothing is held.
        for body in [None, Some(json!("junk"))] {
            let (_d, db) = with_row(body);
            assert_eq!(claude_shut(&db, NOW), None);
        }
    }
}
