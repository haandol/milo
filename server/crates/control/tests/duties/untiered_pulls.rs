//! Pull requests that get no tier: one that people made outside Milo, and those Milo delivered for no request.

use control_testkit::{SourceQuestion, on_paused_clock};
use cstore::{CiCheckStatus, RemotePull};
use jsjson::{Object, Value, arr, obj};
use store::Kind;

use crate::scenario::{REVIEWERS, Scenario, WRITES, reasons};

/// Recorded pull requests without any mark yet, one on GitHub and one on CodeCommit. As the change of a request, each is
/// judged and, once both reviewers approved it, merged within [`PASSES`].
const UNMARKED: [&str; 2] = [
    "shows on GitHub only that a pull request a person closed is not open, also once an administrator is back, with an \
     enabled administrator: true",
    "keeps the rule of a head judged low, whose rule Milo removes (0) in later passes once the write is recorded for \
     the judgment that stands",
];

/// Past the next tick of the project.
const PASSES: usize = 12;

/// The recorded pull request once both reviewers approved it and its check passed.
async fn approved(test: &'static str) -> Option<Scenario> {
    let scenario = Scenario::at(test).await?;
    REVIEWERS.iter().for_each(|reviewer| scenario.approve(reviewer));
    scenario.show_check(CiCheckStatus::Passed);
    Some(scenario)
}

#[test]
fn a_pull_request_of_a_request_is_merged() {
    on_paused_clock(async || {
        for test in UNMARKED {
            let Some(scenario) = approved(test).await else { return };
            scenario.reconcile(PASSES).await;
            assert_eq!(scenario.provider.merges(), 1, "{test}");
        }
    });
}

/// Reconciles each recorded pull request, approved and with its check passed, as the one a run of no request with these
/// members delivered. Fails unless it stays without a mark, a review and a merge.
async fn assert_left_to_people(delivered: Object) {
    let delivered = delivered.with("requestId", Value::Null);
    for test in UNMARKED {
        let Some(scenario) = approved(test).await else { return };
        let run_id = scenario.pull().await.text("runId");
        let deliver = |run: &mut Object| run.extend(delivered.iter());
        scenario.edit(Kind::Runs, &run_id, deliver).await;

        let began = scenario.moment();
        scenario.reconcile(PASSES).await;
        scenario.assert_nothing_written_since(&began);
        let pull = scenario.pull().await;
        let marks = ["tierJudgment", "tierLabel", "tierComment", "reviewRequest", "providerReview"];
        let marks: Vec<_> = marks.into_iter().filter(|mark| pull.truthy(mark)).collect();
        assert_eq!(marks, [""; 0], "{test}");
        assert_ne!(reasons(&pull), "", "{test}: it says nothing of why");
        assert_eq!(scenario.tasks_of(&scenario.shown().head_sha).await, [], "{test}");
    }
}

#[test]
fn a_baseline_initialization_pull_request_is_left_to_people() {
    on_paused_clock(|| assert_left_to_people(obj! { "kind" => "baseline" }));
}

/// It is the change of an improvement batch, which no request asked for.
#[test]
fn an_improvement_pull_request_is_left_to_people() {
    let batch = obj! { "reviewId" => "review", "points" => arr![], "caseIds" => arr![], "casesLeftOut" => arr![] };
    on_paused_clock(|| assert_left_to_people(obj! { "improvement" => batch }));
}

/// Milo reads it for the person who marks it as an example, and judges its own pull request meanwhile.
#[test]
fn a_pull_request_made_outside_milo_gets_no_record_and_no_mark() {
    on_paused_clock(async || {
        for test in UNMARKED {
            let Some(scenario) = Scenario::at(test).await else { return };
            let outside = RemotePull {
                remote_id: "99".to_owned(),
                url: "https://example.test/repository/pull/99".to_owned(),
                branch: "wording".to_owned(),
                ..scenario.shown()
            };
            scenario.provider.add_pull(outside.clone());
            let example = obj! {
                "remoteId" => "99", "tier" => "low", "purpose" => "training", "explanation" => "Only wording",
            };
            let automation = &scenario.services.automation;
            let marked =
                automation.mark(&scenario.ctx, &scenario.admin, &scenario.project_id, &example.into()).await;
            marked.expect("an example");

            scenario.reconcile(PASSES).await;
            assert!(scenario.is_judged().await, "{test}");
            assert_eq!(scenario.list(Kind::Pulls).await.len(), 1, "{test}");
            assert_eq!(scenario.provider.pull("99"), outside);
            let of_outside = |asked: &SourceQuestion| {
                let pull = asked.input.first().map(|pull| pull.member("remoteId").as_js().or(pull.as_js()));
                pull.flatten() == Some("99".as_ref())
            };
            let asked = scenario.source.asked().into_iter().filter(of_outside).map(|asked| asked.operation);
            let (written, read): (Vec<_>, Vec<_>) = asked.partition(|asked| WRITES.contains(&&**asked));
            assert!(written.is_empty() && !read.is_empty(), "{test}: {written:?}, {read:?}");
        }
    });
}
