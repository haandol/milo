//! The factory counts, which the dashboard shows and the exported gauges carry.

use cstore::{Pull, PullMergeState, RemotePullState, Run, RunStatus, WorkRequest, WorkRequestState};
use domain::IN_FLIGHT_STATUSES;
use jsjson::{Object, obj};
use rules::pull_display;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FactoryCounts {
    /// Runs queued, running or awaiting an external result.
    pub in_flight: usize,
    /// Runs awaiting their user, requests awaiting a decision or clarification, and open pull requests that wait for a
    /// person.
    pub awaiting_human: usize,
}

impl FactoryCounts {
    pub fn of<'a>(
        runs: impl IntoIterator<Item = &'a Run>,
        requests: impl IntoIterator<Item = &'a WorkRequest>,
        pulls: impl IntoIterator<Item = &'a Pull>,
    ) -> FactoryCounts {
        let mut counts = FactoryCounts::default();
        for run in runs {
            counts.in_flight += usize::from(IN_FLIGHT_STATUSES.contains(&run.status));
            counts.awaiting_human += usize::from(run.status == RunStatus::AwaitingUser);
        }
        let waits = |state| matches!(state, WorkRequestState::NeedsDecision | WorkRequestState::NeedsClarification);
        counts.awaiting_human += requests.into_iter().filter(|request| waits(request.state)).count();
        counts.awaiting_human += pulls.into_iter().filter(|pull| waits_for_person(pull)).count();
        counts
    }

    pub fn object(self) -> Object {
        obj! { "inFlight" => self.in_flight, "awaitingHuman" => self.awaiting_human }
    }
}

/// Whether the pull request's merge waits for people's reviews.
pub(crate) fn awaits_reviews(pull: &Pull) -> bool {
    matches!(pull.merge_state, PullMergeState::ReviewWaiting | PullMergeState::ReviewerShortage)
}

/// Whether an open pull request waits for a person: for reviews, or because Milo left the current head's failing required
/// CI or its integration to people. One that waits for Milo to read its own commit back does not.
fn waits_for_person(pull: &Pull) -> bool {
    let left_to_people = || {
        [pull_display::ci_repair(pull), pull_display::landing(pull)]
            .iter()
            .flatten()
            .any(|record| !record.reading_back())
    };
    pull.remote.state == RemotePullState::Open && (awaits_reviews(pull) || left_to_people())
}
