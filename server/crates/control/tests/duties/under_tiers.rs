//! A deferred validation of a rubric that judges a confirmed case below its tier: the revision is barred for good, also when
//! an administrator activated it meanwhile.

use std::ops::Deref;

use automation::PolicyRef;
use base::Result;
use control::{Admission, Jobs};
use control_testkit::{Gate, assert_holds, at, on_paused_clock, read, recorded, text_at};
use cstore::{ControlAction, Policy, ProjectReviewMode};
use domain::{Code, code_of};
use jsjson::{Object, Value, arr, obj};
use records::Entry;
use routes::Deferral;
use store::Kind;

use crate::scenario::{Scenario, revision_of};

const BARRED: &str = "과소 등급이 기록된 개정은 활성화하지 않습니다. 새 개정으로 다시 검증하세요.";
const JUDGED_AGAIN: &str = "등급 기준 개정이 바뀌어 다시 리뷰해야 합니다.";

/// A draft of the project's rubric and the confirmed cases of its validation: the pull requests 13 (low), 11 and 14 (medium),
/// 12 and 15 (high). A review finds the change of 14 low, which is a correction of the guide.
struct Draft {
    scenario: Scenario,
    policy_id: String,
}

impl Deref for Draft {
    type Target = Scenario;

    fn deref(&self) -> &Scenario {
        &self.scenario
    }
}

impl Draft {
    /// The draft as a recorded test's administrator asked for its validation.
    async fn at(test: &str) -> Option<Draft> {
        let case = recorded().case(test);
        let scenario = Scenario::from(case, case.call("jobs.enqueue", 0)).await?;
        for example in scenario.list(Kind::Examples).await {
            scenario.provider.add_pull(read(example.member("remote").clone()));
        }
        let policy_id = scenario.one(Kind::Policies, |policy| policy.text("status") == "draft").await.text("id");
        Some(Draft { scenario, policy_id })
    }

    async fn policy(&self) -> Object {
        self.record(Kind::Policies, &self.policy_id).await
    }

    /// The confirmed cases of the pull requests.
    async fn cases(&self, remote_ids: &[&str]) -> Vec<String> {
        let examples = self.list(Kind::Examples).await;
        let case = |remote_id: &&str| {
            let mut examples = examples.iter();
            examples.find(|example| text_at(example, "remote.remoteId") == *remote_id).expect("its case").text("id")
        };
        remote_ids.iter().map(case).collect()
    }

    /// Asks for a validation that a dispatcher runs, and answers its job.
    async fn defer_validation(&self, remote_ids: &[&str]) -> String {
        let asked = Deferral {
            revision: Some(revision_of(&self.policy().await)),
            example_ids: self.cases(remote_ids).await,
            ..Deferral::new(ControlAction::PolicyValidate, &self.policy_id)
        };
        self.enqueue(&self.admin.id, &self.project_id, asked).await.expect("the queued validation").id
    }

    /// Validates the draft at once.
    async fn validate(&self, remote_ids: &[&str]) -> Result<Entry<Policy>> {
        let revision = revision_of(&self.policy().await);
        let policy = PolicyRef { id: self.policy_id.clone(), project_id: self.project_id.clone(), revision };
        let cases = self.cases(remote_ids).await;
        self.services.automation.validate(&self.ctx, &self.admin, &policy, &cases, None).await
    }

    async fn activate(&self) -> Result<Entry<Policy>> {
        let revision = revision_of(&self.policy().await);
        let automation = &self.services.automation;
        automation.activate(&self.ctx, &self.admin, &self.project_id, &self.policy_id, revision).await
    }

    async fn assert_completed(&self, job: &str) {
        let completed = [("state", "completed".into()), ("error", Value::Null)];
        assert_holds(&self.record(Kind::ControlJobs, job).await, &completed);
    }

    /// Fails unless the under-tier of 14 bars the revision: it cannot be activated, which changes nothing, and a management
    /// screen says so.
    async fn assert_barred(&self) {
        let barred = self.policy().await;
        assert_holds(&barred, &[("underTier", true.into()), ("underCases", self.cases(&["14"]).await.into())]);
        assert_eq!(code_of(&self.activate().await.expect_err("the barred revision is active")), Code::NotReady);
        assert_eq!(self.policy().await, barred);
        let policy = records::required(&self.ctx, &*self.store, &self.policy_id).await.expect("the revision");
        let views = self.services.automation.views(&self.ctx, &self.project_id, &[policy]).await.expect("its view");
        let problems = records::string_list(views[0].member("activationProblems"));
        assert!(problems.iter().any(|problem| problem == BARRED), "{problems:?}");
    }

    /// Lets Milo judge the pull request's tier, and answers the judgment.
    async fn judged(&self) -> Object {
        for _ in 0..4 {
            let classified =
                self.services.automation.classify(&self.ctx, &self.admin, &self.project_id, &self.pull_id);
            let pull = Box::pin(classified).await.expect("the tier processing");
            if let Some(judgment) = pull.object().object("tierJudgment") {
                return judgment.clone();
            }
            self.work().await;
        }
        panic!("the pull request was not judged");
    }
}

#[test]
fn an_under_tier_is_recorded_although_the_validation_does_not_finish() {
    on_paused_clock(async || {
        let test = "is recorded by the deferred validation of a dispatcher";
        let Some(draft) = Draft::at(test).await else { return };
        // The last case got a new head after it was confirmed.
        draft.provider.edit("15", |pull| pull.head_sha = "f".repeat(40));
        let job = draft.defer_validation(&["13", "14", "12", "15"]).await;
        let jobs = Jobs::new(draft.services.clone());
        jobs.tick(&draft.ctx, Admission::All).await.unwrap();
        jobs.idle().await.unwrap();
        draft.assert_completed(&job).await;

        draft.assert_barred().await;
        let barred = draft.policy().await;
        // No other validation clears it, with the case or without.
        for cases in [["13", "11", "12"], ["13", "12", "14"]] {
            let refused = draft.validate(&cases).await.expect_err("a validation of the barred revision");
            assert_eq!(code_of(&refused), Code::Conflict);
            assert_eq!(draft.policy().await, barred);
        }
    });
}

#[test]
fn an_under_tier_pauses_the_revision_that_was_activated_meanwhile() {
    on_paused_clock(async || {
        let test =
            "pauses the revision activated meanwhile when a deferred validation of it records the under-tier";
        let Some(draft) = Draft::at(test).await else { return };
        // The review of 14 goes on until the test lets it end.
        let (begun, ends) = (Gate::closed(), Gate::closed());
        let (reviewer, gates) = (draft.reviewer.clone(), (begun.clone(), ends.clone()));
        draft.runner.assessed.wait(move |asked| {
            let (reviewer, (begun, ends)) = (reviewer.clone(), gates.clone());
            async move {
                if text_at(&asked.input, "pull.remoteId") == "14" {
                    begun.open();
                    ends.passed().await;
                }
                reviewer.review(asked).await
            }
        });
        let job = draft.defer_validation(&["13", "12", "14"]).await;
        let jobs = Jobs::new(draft.services.clone());
        jobs.tick(&draft.ctx, Admission::All).await.unwrap();
        begun.passed().await;

        // Meanwhile a validation without the case succeeds, and the active revision judges the pull request Milo delivered,
        // which makes the change of 14: low, without an approval.
        draft.validate(&["13", "11", "12"]).await.expect("a validation");
        let active = draft.activate().await.expect("the activation");
        let rubric = obj! { "id" => &draft.policy_id, "revision" => active.value.revision };
        let low = [("tier", "low".into()), ("requiredApprovals", 0.into()), ("rubric", rubric.into())];
        assert_holds(&draft.judged().await, &low);

        ends.open();
        jobs.idle().await.unwrap();
        draft.assert_completed(&job).await;
        // The write of the under-tier also paused the active revision and took its judgments back.
        assert_eq!(draft.policy().await.text("status"), "paused");
        assert_eq!(draft.matching(Kind::Policies, |policy| policy.text("status") == "active").await, []);
        let taken_back =
            [("tierJudgment", Value::Null), ("mergeState", "blocked".into()), ("mergeReasons", arr![JUDGED_AGAIN])];
        assert_holds(&draft.pull().await, &taken_back);
        let history = draft.store.recent_history(&draft.ctx, &draft.project_id, 50).await.expect("the history");
        let is_pause = |entry: &&store::AuditEntry| entry.action == "policy.under_tier_paused";
        let paused: Vec<_> = history.iter().filter(is_pause).map(|entry| &*entry.target_id).collect();
        assert_eq!(paused, [&*draft.policy_id]);

        // No revision is in force: the next judgment of the same change is not low, and nothing is merged.
        let project = draft.record(Kind::Projects, &draft.project_id).await;
        let automation = &draft.services.automation;
        let apply = ProjectReviewMode::Apply;
        let applied =
            automation.set_review_mode(&draft.ctx, &draft.admin, &draft.project_id, apply, revision_of(&project));
        applied.await.expect("the apply mode");
        let judgment = draft.judged().await;
        assert_holds(&judgment, &[("rubric", Value::Null), ("fastLane", Value::Null)]);
        assert_ne!(judgment.text("tier"), "low");
        assert!(at(&judgment, "requiredApprovals").as_number().is_some_and(|required| required > 0.0));
        let merged = automation.merge(&draft.ctx, &draft.admin, &draft.project_id, &draft.pull_id).await;
        assert_ne!(merged.expect("an answer").object().text("mergeState"), "merged");
        assert!(!draft.source.operations().contains(&"merge"), "a merge was sent");
        draft.assert_no_merge();
        draft.assert_barred().await;
    });
}
