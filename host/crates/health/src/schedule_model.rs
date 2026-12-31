//! What the Health rows take from the Schedules pane's words (the pane's own `model.ts`): whether
//! a repeat is in trouble, what a run came to, whether a program waits for approval, and the two
//! time phrases. The pane keeps its own copy; these are the Health rows' copy of the same words.

use helm_schedules::types::{
    Definition, Run, RunStatus, Schedule, ScheduleKind, ScheduleState, Timing,
};

/// A repeat this often or oftener is in trouble only when several runs in a row go wrong.
const OFTEN_SECONDS: u64 = 6 * 3600;
const OFTEN_RUNS: usize = 3;

fn unfinished(status: RunStatus) -> bool {
    matches!(
        status,
        RunStatus::Dispatching | RunStatus::Checking | RunStatus::Started | RunStatus::Retrying
    )
}

fn wrong(status: RunStatus) -> bool {
    matches!(
        status,
        RunStatus::Failed | RunStatus::Blocked | RunStatus::Uncertain
    )
}

/// The run to report a schedule as in trouble with, or `None`: its newest finished run went wrong,
/// so a later good one clears it. One that repeats every 6 hours or less needs its last 3 finished
/// runs to have gone wrong.
pub fn troubled_run<'a>(
    timing: &Timing,
    runs: impl IntoIterator<Item = &'a Run>,
) -> Option<&'a Run> {
    let need = match timing {
        Timing::Interval { seconds, .. } if *seconds <= OFTEN_SECONDS => OFTEN_RUNS,
        _ => 1,
    };
    let mut last: Vec<&Run> = runs.into_iter().filter(|r| !unfinished(r.status)).collect();
    last.sort_by_key(|r| std::cmp::Reverse(r.scheduled_at));
    last.truncate(need);
    if last.len() == need && last.iter().all(|r| wrong(r.status)) {
        Some(last[0])
    } else {
        None
    }
}

/// Whether the schedule stands still until its program is approved: on the card in the chat that
/// made it, or by saving the program in the editor.
pub fn needs_approval(s: &Schedule) -> bool {
    s.state == ScheduleState::Active
        && s.definition.kind == ScheduleKind::Script
        && s.definition.script.as_deref().is_none_or(str::is_empty)
}

/// Whether a schedule may send its message to a chat: a reminder never does, nor does a program
/// with no message.
pub fn sends(d: &Definition) -> bool {
    d.kind == ScheduleKind::Prompt
        || (d.kind == ScheduleKind::Script && !d.message.trim().is_empty())
}

/// What a run came to, in words.
pub fn run_text(r: &Run, d: &Definition) -> String {
    if r.status == RunStatus::Failed && !sends(d) {
        return "Did not work".to_owned();
    }
    match r.status {
        RunStatus::Dispatching => "Sending",
        RunStatus::Checking => "Running its program",
        RunStatus::NothingToDo => "Nothing to do",
        RunStatus::Started => "Working",
        RunStatus::Retrying => "Trying again",
        RunStatus::Done => "Finished",
        RunStatus::Failed => "Failed",
        RunStatus::Blocked => "Chat unavailable",
        RunStatus::Uncertain => "Unknown",
    }
    .to_owned()
}

/// "in 25 min", "in 2h 5m", "in 3d 4h", "now".
pub fn relative_future(at: i64, now: i64) -> String {
    let s = ((at - now) as f64 / 1000.0).round() as i64;
    if s <= 0 {
        return "now".to_owned();
    }
    if s < 90 {
        return "in under a minute".to_owned();
    }
    let m = (s as f64 / 60.0).round() as i64;
    if m < 60 {
        return format!("in {m} min");
    }
    let h = m / 60;
    if h < 24 {
        return format!("in {h}h {}m", m % 60);
    }
    format!("in {}d {}h", h / 24, h % 24)
}

/// The local date and time, e.g. "Fri, Jan 15, 08:00 AM" — the page's own words for it, in the
/// machine's clock.
pub fn date_time_text(ms: i64) -> String {
    clock_text(&chrono::Local, ms, "%a, %b %-d, %I:%M %p")
}

/// An instant in the given clock, in the given form; nothing for one no clock can show.
pub(crate) fn clock_text<Z: chrono::TimeZone>(zone: &Z, ms: i64, form: &str) -> String
where
    Z::Offset: std::fmt::Display,
{
    zone.timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format(form).to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_schedules::types::{Destination, ScheduleState};

    const NOW: i64 = 1_800_000_000_000;

    fn run(status: RunStatus, scheduled_at: i64) -> Run {
        Run {
            schedule_id: "s1".into(),
            scheduled_at,
            started_at: scheduled_at,
            status,
            chat_id: "c1".into(),
            error: None,
        }
    }

    fn prompt_def(message: &str) -> Definition {
        Definition {
            title: "Check-in".into(),
            message: message.into(),
            description: None,
            timing: Timing::Interval {
                seconds: 1800,
                start_at: None,
            },
            kind: ScheduleKind::Prompt,
            destination: Destination::Chat,
            chat_id: "c1".into(),
            project_id: None,
            board_id: None,
            created_by_chat: None,
            unasked: false,
            models: vec![],
            muted: false,
            script: None,
            template: None,
            end_at: None,
            max_runs: None,
            end_script: None,
            end_words: None,
        }
    }

    #[test]
    fn a_repeat_is_in_trouble_only_when_its_last_runs_all_went_wrong() {
        // [seconds between runs, statuses newest first, the run reported or none]
        let judged: [(u64, Vec<RunStatus>, Option<RunStatus>); 8] = [
            (
                86_400,
                vec![RunStatus::Failed, RunStatus::Done],
                Some(RunStatus::Failed),
            ),
            (86_400, vec![RunStatus::Done, RunStatus::Failed], None),
            (
                86_400,
                vec![RunStatus::NothingToDo, RunStatus::Blocked],
                None,
            ),
            (
                86_400,
                vec![
                    RunStatus::Retrying,
                    RunStatus::Started,
                    RunStatus::Uncertain,
                    RunStatus::Done,
                ],
                Some(RunStatus::Uncertain),
            ),
            (
                21_600,
                vec![RunStatus::Failed, RunStatus::Failed, RunStatus::Done],
                None,
            ),
            (21_600, vec![RunStatus::Failed, RunStatus::Failed], None),
            (
                1800,
                vec![
                    RunStatus::Blocked,
                    RunStatus::Started,
                    RunStatus::Failed,
                    RunStatus::Failed,
                    RunStatus::Done,
                ],
                Some(RunStatus::Blocked),
            ),
            (
                21_601,
                vec![RunStatus::Failed, RunStatus::Done],
                Some(RunStatus::Failed),
            ),
        ];
        for (seconds, statuses, want) in judged {
            let timing = Timing::Interval {
                seconds,
                start_at: None,
            };
            let runs: Vec<Run> = statuses
                .iter()
                .enumerate()
                .map(|(i, s)| run(*s, NOW - (i as i64 + 1) * 60_000))
                .collect();
            let got = troubled_run(&timing, &runs).map(|r| r.status);
            assert_eq!(got, want, "{seconds} {statuses:?}");
        }
    }

    #[test]
    fn a_run_that_could_not_send_its_message_says_it_did_not_work() {
        let d = prompt_def("hi");
        assert_eq!(run_text(&run(RunStatus::Failed, NOW), &d), "Failed");
        // A program with no message has nothing to send: its failure is its own.
        let mut script = prompt_def("");
        script.kind = ScheduleKind::Script;
        assert_eq!(
            run_text(&run(RunStatus::Failed, NOW), &script),
            "Did not work"
        );
        script.message = "a note".into();
        assert_eq!(run_text(&run(RunStatus::Failed, NOW), &script), "Failed");
        assert_eq!(
            run_text(&run(RunStatus::Blocked, NOW), &d),
            "Chat unavailable"
        );
    }

    #[test]
    fn a_program_with_nothing_saved_waits_for_approval() {
        let s = |kind: ScheduleKind, script: Option<&str>, state: ScheduleState| Schedule {
            id: "s1".into(),
            definition: Definition {
                kind,
                script: script.map(str::to_owned),
                ..prompt_def("hi")
            },
            state,
            next_run_at: Some(NOW),
            revision: 1,
            created_at: NOW,
            chat_title: "Chat".into(),
            ended_reason: None,
            run_count: 0,
        };
        assert!(needs_approval(&s(
            ScheduleKind::Script,
            None,
            ScheduleState::Active
        )));
        assert!(!needs_approval(&s(
            ScheduleKind::Script,
            Some("check.ps1"),
            ScheduleState::Active
        )));
        assert!(!needs_approval(&s(
            ScheduleKind::Prompt,
            None,
            ScheduleState::Active
        )));
        assert!(!needs_approval(&s(
            ScheduleKind::Script,
            None,
            ScheduleState::Paused
        )));
    }

    #[test]
    fn the_time_phrases_match_the_pane_s() {
        assert_eq!(relative_future(NOW - 1000, NOW), "now");
        assert_eq!(relative_future(NOW + 30_000, NOW), "in under a minute");
        assert_eq!(relative_future(NOW + 25 * 60_000, NOW), "in 25 min");
        assert_eq!(
            relative_future(NOW + 2 * 3_600_000 + 5 * 60_000, NOW),
            "in 2h 5m"
        );
        assert_eq!(
            relative_future(NOW + 3 * 86_400_000 + 4 * 3_600_000, NOW),
            "in 3d 4h"
        );
        // The machine's clock, not UTC: an hour ahead reads an hour later.
        let ahead = chrono::FixedOffset::east_opt(3600).unwrap();
        let form = "%a, %b %-d, %I:%M %p";
        assert_eq!(clock_text(&chrono::Utc, NOW, form), "Fri, Jan 15, 08:00 AM");
        assert_eq!(clock_text(&ahead, NOW, form), "Fri, Jan 15, 09:00 AM");
        assert_eq!(date_time_text(NOW), clock_text(&chrono::Local, NOW, form));
    }
}
