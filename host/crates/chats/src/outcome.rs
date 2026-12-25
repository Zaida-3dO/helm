//! How a turn ended, decided in one place.
//!
//! Everything that ends a run goes through an [`Ended`]: the outcome kept on the run, the status
//! the chat shows and the error it shows with it. [`Ended::settled`] and [`Ended::worker_gone`]
//! judge the two ways a running turn comes to an end; the other makers name the ends of a start
//! that never became a turn. Code that wants to know how a stored run went reads
//! [`TurnOutcome::parse`], never the stored word.
//!
//! A turn the chat ended itself, by archiving itself as its last step, is complete: the worker
//! interrupts Claude Code to end it, knows that it did, and reports it as such.

use crate::types::ChatStatus;

/// How a run ended, as its row keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnOutcome {
    /// The agent finished its turn.
    Complete,
    /// Ended on purpose before it was done: a Stop, an archive, a message sent now.
    Stopped,
    /// Cut off: the worker or Claude Code went away, or a Stop had to close it.
    Interrupted,
    /// Claude Code ended the turn with an error of its own (a refused request, a used-up limit).
    Error,
    /// The turn never began: the worker or the message to it failed first.
    Failed,
    /// No turn was started: the chat's local model could not be made ready.
    Refused,
    /// A start that was waiting its turn was taken back.
    Cancelled,
}

impl TurnOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Stopped => "stopped",
            Self::Interrupted => "interrupted",
            Self::Error => "error",
            Self::Failed => "failed",
            Self::Refused => "refused",
            Self::Cancelled => "cancelled",
        }
    }

    /// The outcome of a stored run or of a worker's report; `None` for a run still going (or a
    /// word this build does not know).
    pub fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "complete" => Self::Complete,
            "stopped" => Self::Stopped,
            "interrupted" => Self::Interrupted,
            "error" => Self::Error,
            "failed" => Self::Failed,
            "refused" => Self::Refused,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }

    /// The turn was cut short: what it was asked is not answered, and its opening message may go
    /// out again.
    pub fn is_cut(self) -> bool {
        matches!(self, Self::Stopped | Self::Interrupted)
    }
}

/// One turn's end: what its run keeps and what the chat shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub outcome: TurnOutcome,
    pub status: ChatStatus,
    pub error: Option<String>,
    /// Something went wrong, as opposed to a turn that finished or was ended on purpose: what
    /// Helm does about it is [`crate::recovery`]'s.
    pub failed: bool,
}

impl Ended {
    /// The worker says the turn is over (`outcome`). `stopping`: a Stop was under way, so
    /// anything but a clean stop is an interrupted one, and nothing to carry on from. An archived
    /// chat's stop always counts as clean.
    pub(crate) fn settled(
        outcome: TurnOutcome,
        error: Option<String>,
        stopping: bool,
        archived: bool,
    ) -> Self {
        let clean = outcome == TurnOutcome::Stopped;
        let (status, error) = match (stopping, outcome) {
            (true, _) if clean || archived => (ChatStatus::Stopped, None),
            (true, _) => (ChatStatus::Interrupted, error),
            (false, TurnOutcome::Complete) => (ChatStatus::Idle, None),
            (false, TurnOutcome::Stopped) => (ChatStatus::Stopped, None),
            (false, _) => (
                ChatStatus::Interrupted,
                Some(error.unwrap_or_else(|| "The task ended without completing.".to_owned())),
            ),
        };
        Self {
            outcome,
            status,
            error,
            failed: status == ChatStatus::Interrupted && !stopping && !archived,
        }
    }

    /// The worker went away under a turn. `on_purpose`: an archive or a stop closed it, which is
    /// not a crash.
    pub(crate) fn worker_gone(error: String, on_purpose: bool) -> Self {
        if on_purpose {
            Self::settled(TurnOutcome::Stopped, None, false, false)
        } else {
            Self {
                outcome: TurnOutcome::Interrupted,
                status: ChatStatus::Interrupted,
                error: Some(error),
                failed: true,
            }
        }
    }

    /// The same end, of a chat that was being stopped (when `asked`): it shows what happened, and
    /// nothing is carried on.
    pub(crate) fn if_asked(mut self, asked: bool) -> Self {
        self.failed &= !asked;
        self
    }

    /// The turn never began, and the chat shows why.
    pub(crate) fn failed(error: impl Into<String>) -> Self {
        Self {
            outcome: TurnOutcome::Failed,
            status: ChatStatus::Interrupted,
            error: Some(error.into()),
            failed: true,
        }
    }

    /// No turn was started and nothing went wrong in one: the chat is idle again.
    pub(crate) fn not_started(outcome: TurnOutcome) -> Self {
        Self {
            outcome,
            status: ChatStatus::Idle,
            error: None,
            failed: false,
        }
    }

    /// The run ended with `outcome`, and the same message opens another at once.
    pub(crate) fn starts_again(outcome: TurnOutcome) -> Self {
        Self {
            outcome,
            status: ChatStatus::Starting,
            error: None,
            failed: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChatStatus as S;
    use TurnOutcome as O;

    #[test]
    fn every_end_has_one_reading() {
        let outage = "API Error: Connection error.";
        let some = |s: &str| Some(s.to_owned());
        // (outcome, error, stopping, archived) -> (status, error shown); a failure is an
        // interrupted end nobody asked for
        let rows = [
            ((O::Complete, None, false, false), (S::Idle, None)),
            ((O::Stopped, None, false, false), (S::Stopped, None)),
            (
                (O::Error, Some("boom"), false, false),
                (S::Interrupted, some("boom")),
            ),
            (
                (O::Error, None, false, false),
                (S::Interrupted, some("The task ended without completing.")),
            ),
            (
                (O::Interrupted, Some(outage), false, false),
                (S::Interrupted, some(outage)),
            ),
            ((O::Stopped, Some("x"), true, false), (S::Stopped, None)),
            ((O::Complete, None, true, false), (S::Interrupted, None)),
            (
                (O::Error, Some("boom"), true, false),
                (S::Interrupted, some("boom")),
            ),
            (
                (O::Interrupted, Some(outage), true, false),
                (S::Interrupted, some(outage)),
            ),
            (
                (O::Interrupted, Some("boom"), true, true),
                (S::Stopped, None),
            ),
        ];
        for ((outcome, error, stopping, archived), (status, shown)) in rows {
            let e = Ended::settled(outcome, error.map(str::to_owned), stopping, archived);
            assert_eq!(
                (e.outcome, e.status, e.error),
                (outcome, status, shown),
                "{outcome:?} {error:?} stopping {stopping} archived {archived}"
            );
            assert_eq!(
                e.failed,
                status == S::Interrupted && !stopping,
                "{outcome:?} {error:?}"
            );
        }
        for o in [
            O::Complete,
            O::Stopped,
            O::Interrupted,
            O::Error,
            O::Failed,
            O::Refused,
            O::Cancelled,
        ] {
            assert_eq!(TurnOutcome::parse(o.as_str()), Some(o));
        }
        assert_eq!(TurnOutcome::parse("running"), None);
    }
}
