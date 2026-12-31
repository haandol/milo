//! The one free place of an installation where work that improves the factory waits before the analysis of a request: the
//! request's work comes first in the claim order.

use control_testkit::{assert_holds, number_at, on_paused_clock, text_at};
use cstore::RunKind;
use jsjson::{Object, Value};
use store::Kind;

use crate::scene::{REPOSITORY, Scene, numbered};
use crate::trackers::Answers;

/// The queued work that improves the factory.
#[derive(Clone, Copy)]
enum Improvement {
    /// A review of patterns that an administrator started.
    PatternReview,
    /// The request for an improvement that follows such a review.
    Request,
    /// The first replay of the comparison that the request's evaluation started.
    Replay,
}

impl Improvement {
    fn is(self, run: &Object) -> bool {
        match self {
            Improvement::PatternReview => text_at(run, "kind") == "review" && run.member("requestId").is_nullish(),
            Improvement::Request => run.truthy("improvement"),
            Improvement::Replay => run.truthy("benchmark"),
        }
    }
}

struct Waiting {
    scene: Scene,
    request: Object,
    analysis: Object,
    improvement: Object,
}

impl Waiting {
    /// The work of a recorded test whose request has ticket 701, which its tracker answers so, or no ticket.
    async fn of(test: &str, ticket: Option<Answers>, improvement: Improvement) -> Option<Waiting> {
        let scene = Scene::at(test, 1).await?;
        // Whether the pull requests of the reviewed requests are open decides which reviews are queued.
        scene.answer_source_of(scene.case);
        let request = match ticket {
            Some(answers) => {
                scene.tracker.set_ticket("701", numbered("In Progress", "701"));
                scene.trackers.answer(REPOSITORY, answers);
                scene.request_of("701").await
            }
            None => scene.request_titled("Later").await,
        };
        let analysis = scene.run_of(RunKind::Analysis, &request).await;
        let is_waiting = |run: &Object| text_at(run, "status") == "queued" && improvement.is(run);
        let improvement = scene.matching(Kind::Runs, is_waiting).await.swap_remove(0);
        Some(Waiting { scene, request, analysis, improvement })
    }

    /// Runs the scheduled pass that comes now and answers the runs that got a conductor, in order.
    async fn claimed(&self) -> Vec<String> {
        self.scene.passes(self.scene.clock.now(), 1, Vec::new()).await.assert_handed_over();
        self.scene.conductors.started_runs()
    }
}

#[test]
fn it_goes_to_the_work_of_a_ticket_however_long_its_tracker_takes() {
    on_paused_clock(async || {
        for (before, improvement, takes) in [
            ("a pattern review", Improvement::PatternReview, 0),
            ("a pattern review", Improvement::PatternReview, 3_000),
            ("a pattern review", Improvement::PatternReview, 6_000),
            ("an improvement request", Improvement::Request, 3_000),
            ("an improvement request", Improvement::Request, 6_000),
            ("a comparison replay", Improvement::Replay, 3_000),
            ("a comparison replay", Improvement::Replay, 6_000),
        ] {
            let test = format!(
                "goes to the request work of a ticket before {before} in a scheduled pass (the ticket's tracker answers in \
                 {takes} ms)"
            );
            let Some(waiting) = Waiting::of(&test, Some(Answers::After(takes)), improvement).await else { return };
            let claimed = waiting.claimed().await;
            assert_eq!(claimed.first(), Some(&waiting.analysis.text("id")), "{before}");
            waiting.scene.assert_started(&claimed[0]).await;
            let improvement = waiting.scene.record(Kind::Runs, &waiting.improvement.text("id")).await;
            assert_holds(&improvement, &[("status", "queued".into()), ("conductor", Value::Null)]);
        }
    });
}

#[test]
fn it_goes_to_the_work_of_a_request_without_a_ticket_before_a_pattern_review() {
    on_paused_clock(async || {
        let test =
            "goes to the request work of a request without a ticket before a pattern review in a scheduled pass";
        let Some(waiting) = Waiting::of(test, None, Improvement::PatternReview).await else { return };
        assert_eq!(waiting.claimed().await, [waiting.analysis.text("id")]);
    });
}

#[test]
fn it_goes_to_a_pattern_review_once_the_read_of_the_ticket_failed() {
    on_paused_clock(async || {
        let test = "goes to the pattern review while the read of the request ticket fails, which changes nothing of that \
                    request";
        let Some(waiting) = Waiting::of(test, Some(Answers::Never), Improvement::PatternReview).await else {
            return;
        };
        let review = waiting.improvement.text("id");
        assert_eq!(waiting.claimed().await, [&*review]);
        // The request's work kept the place until the read of its ticket failed.
        let reads = waiting.scene.trackers.reads();
        let read = reads.iter().find(|read| read.asks_for("701")).expect("a read of the ticket");
        assert!(!read.is_answered, "{read:?}");
        waiting.scene.assert_started(&review).await;
        let active_since = number_at(&waiting.scene.record(Kind::Runs, &review).await, "activeSince");
        assert!(active_since >= read.ended(), "active since {active_since}: {read:?}");
        waiting.scene.assert_still_queued(&waiting.analysis).await;
        waiting.scene.assert_unchanged(&waiting.request).await;
    });
}
