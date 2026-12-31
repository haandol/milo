//! What voids the tier judgment of a CodeCommit pull request in apply mode while its head stays: the head is held to two
//! approvals by the next scheduled pass, and until it is judged again.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use automation::PolicyRef;
use control_testkit::{assert_holds, number_at, on_paused_clock, read, text_at};
use cstore::{CiCheckStatus, RemotePull, RemotePullState, Role};
use jsjson::{Object, Value, arr, obj};
use platform::random_uuid;
use profile::factory_definition_record_id;
use store::Kind;

use crate::provider::{base_sha, sha};
use crate::scenario::{REVIEWERS, Scenario, reasons, revision_of, rule};

const VOIDED_LOW: &str =
    "a CodeCommit pull request in apply mode judged low whose judgment a rubric change voided > ";
const VOIDED_WHILE_WRITING: &str =
    "a CodeCommit pull request in apply mode whose judgment a rubric change voids while Milo writes its rule > ";
const VOIDED_BY_INPUTS: &str = "a CodeCommit pull request in apply mode whose judgment of an unchanged head another \
                                input change voids > ";

const PAUSED_BY_VALIDATION: &str = "a validation case of its diff confirmed medium pauses the active revision";
const PAUSED: &str = "an administrator pauses the active revision";
const ARCHIVED: &str = "an administrator archives the active revision";
const REPLACED: &str = "an administrator activates a new revision";

impl Scenario {
    /// The id of the validation example of the provider's pull request.
    async fn validation_example(&self, remote_id: &str) -> String {
        let is_case = |example: &Object| {
            text_at(example, "remote.remoteId") == remote_id && example.text("purpose") == "validation"
        };
        self.one(Kind::Examples, is_case).await.text("id")
    }

    /// Validates a sibling of the active revision with the same rubric on the examples, and answers it.
    async fn validate_sibling(&self, examples: &[String]) -> Object {
        let (automation, active) = (&self.services.automation, self.active_policy().await);
        let input = obj! {
            "name" => "Same rules", "trainingIds" => active.member("trainingIds"), "parentId" => active.text("id"),
            "rubric" => active.member("rubric"),
        };
        let drafted = automation.draft(&self.ctx, &self.admin, &self.project_id, &input.into()).await;
        let drafted = drafted.expect("a draft").value;
        let policy = PolicyRef { id: drafted.id, project_id: self.project_id.clone(), revision: drafted.revision };
        let validated = automation.validate(&self.ctx, &self.admin, &policy, examples, None).await;
        validated.expect("a validation").object().clone()
    }

    /// Makes the rubric change of this name, which voids every judgment of the project's open pull requests, and answers
    /// the tier the head is judged again at.
    async fn change_rubric(&self, change: &str) -> &'static str {
        let (automation, active) = (&self.services.automation, self.active_policy().await);
        let active_id = active.text("id");
        match change {
            PAUSED_BY_VALIDATION => {
                let twin = twin_of(&self.shown(), "14");
                self.provider.add_pull(twin);
                let input = obj! {
                    "remoteId" => "14", "tier" => "medium", "purpose" => "validation",
                    "explanation" => "A person reviews this wording change once",
                };
                let marked = automation.mark(&self.ctx, &self.admin, &self.project_id, &input.into()).await;
                let twin = marked.expect("an example").value.id;
                let (low, high) = (self.validation_example("13").await, self.validation_example("12").await);
                let barred = self.validate_sibling(&[low, twin, high]).await;
                assert_eq!(barred.bool("underTier"), Some(true), "{barred:?}");
                assert_eq!(self.record(Kind::Policies, &active_id).await.text("status"), "paused");
                "high"
            }
            PAUSED => {
                self.pause_policy().await;
                "high"
            }
            ARCHIVED => {
                let revision = revision_of(&active);
                let archived =
                    automation.archive(&self.ctx, &self.admin, &self.project_id, &active_id, revision).await;
                archived.expect("the active revision's end");
                "high"
            }
            REPLACED => {
                let mut examples = Vec::new();
                for remote_id in ["13", "11", "12"] {
                    examples.push(self.validation_example(remote_id).await);
                }
                let next = self.validate_sibling(&examples).await;
                let (id, revision) = (next.text("id"), revision_of(&next));
                let activated = automation.activate(&self.ctx, &self.admin, &self.project_id, &id, revision).await;
                activated.expect("the new revision");
                "low"
            }
            other => panic!("no rubric change {other}"),
        }
    }

    /// Fails unless the provider still runs the required check, so that Milo's own merge waits whatever the tier.
    #[track_caller]
    fn assert_checks_run(&self) {
        assert!(self.shown().checks.iter().all(|check| check.status == CiCheckStatus::Pending));
    }

    async fn has_judgment(&self) -> bool {
        !self.pull().await.member("tierJudgment").is_nullish()
    }

    /// Adds carol to the project as a viewer.
    pub async fn add_viewer(&self) {
        self.add_user("carol").await;
        self.set_role("carol", Some(Role::Viewer)).await;
    }
}

/// Another pull request of the same diff, as the recorded provider makes one.
fn twin_of(pull: &RemotePull, remote_id: &str) -> RemotePull {
    let head = sha(&format!("head-{remote_id}"));
    let mut twin = RemotePull {
        remote_id: remote_id.to_owned(),
        url: format!("https://example.test/repository/pull/{remote_id}"),
        branch: format!("example-{remote_id}"),
        base_sha: base_sha(),
        title: "Fix spelling".to_owned(),
        files: pull.files.clone(),
        base_branch: "main".to_owned(),
        complete: true,
        approvals_satisfied: Some(true),
        protection_satisfied: Some(true),
        conflict: Some(false),
        ..RemotePull::new(RemotePullState::Open)
    };
    let check = obj! {
        "name" => "test", "headSha" => &head, "baseSha" => base_sha(), "status" => "passed", "trusted" => true,
        "enforced" => true,
    };
    twin.checks = read(arr![check]);
    twin.head_sha = head;
    twin
}

#[test]
fn a_head_judged_low_is_held_once_a_rubric_change_voids_its_judgment() {
    on_paused_clock(async || {
        for change in [PAUSED_BY_VALIDATION, PAUSED, ARCHIVED, REPLACED] {
            println!("{change}");
            let test = format!(
                "{VOIDED_LOW}is held to two approvals by the next scheduled pass and keeps them until judged again when \
                 {change}"
            );
            let Some(scenario) = Scenario::at(&test).await else { return };
            let judged = scenario.pull().await;
            let head = text_at(&judged, "remote.headSha");
            let low = [
                ("tierJudgment.status", "judged".into()),
                ("tierJudgment.tier", "low".into()),
                ("tierJudgment.requiredApprovals", 0.into()),
                ("ruleFreeHeadSha", (&head).into()),
            ];
            assert_holds(&judged, &low);
            scenario.assert_checks_run();
            scenario.passes(1).await;
            assert_eq!(scenario.rule(), None);

            let tier = scenario.change_rubric(change).await;
            assert!(!scenario.has_judgment().await, "the judgment stands");
            let changed = scenario.moment();
            scenario.passes(1).await;
            scenario.assert_held_since(&changed);

            // The hold stays until the project's tick has the same head judged again; the rule then follows the new tier.
            scenario.assert_ruled_until_judged(rule(2, &REVIEWERS)).await;
            let rejudged = [("tierJudgment.tier", tier.into()), ("tierJudgment.headSha", (&head).into())];
            assert_holds(&scenario.pull().await, &rejudged);
            assert_eq!(scenario.rule(), if tier == "high" { rule(2, &REVIEWERS) } else { None });
            scenario.assert_no_merge();
        }
    });
}

#[test]
fn a_rule_of_one_approval_is_raised_to_two_once_the_revision_is_paused() {
    on_paused_clock(async || {
        let test = format!("{VOIDED_LOW}holds a head whose judged rule needed one approval to two");
        let Some(scenario) = Scenario::at(&test).await else { return };
        scenario.passes(1).await;
        assert_eq!(scenario.required(), 1);
        scenario.pause_policy().await;
        let paused = scenario.moment();
        scenario.passes(1).await;
        scenario.assert_held_since(&paused);
        scenario.assert_no_merge();
    });
}

/// Fails unless the project's one request was cancelled, which stops the review of its pull request.
async fn assert_cancelled(scenario: &Scenario) {
    assert_eq!(scenario.one(Kind::Requests, |_| true).await.text("state"), "cancelled");
}

#[test]
fn a_stopped_pull_request_keeps_its_rule_when_a_rubric_change_voids_its_judgment() {
    on_paused_clock(async || {
        let test = format!("{VOIDED_LOW}keeps the judged rule of a stopped pull request’s same head");
        let Some(scenario) = Scenario::at(&test).await else { return };
        assert_cancelled(&scenario).await;
        scenario.passes(1).await;
        assert_eq!(text_at(&scenario.pull().await, "tierJudgment.status"), "stopped");
        scenario.pause_policy().await;
        let paused = scenario.moment();
        scenario.passes(2).await;
        // A stopped review writes no new rule for the head it stopped on.
        assert_eq!(scenario.asked_since(&paused, "requestReview"), 0);
        assert_eq!(scenario.rule(), None);
        assert_eq!(text_at(&scenario.pull().await, "tierJudgment.status"), "stopped");
    });
}

/// The heads whose rule Milo writes for a judgment, with the approvals that rule requires.
const WRITTEN: [(&str, i64); 2] =
    [("judged low, whose rule Milo removes", 0), ("raised to medium, whose one-approval rule Milo writes", 1)];

#[test]
fn a_head_whose_judgment_is_voided_while_milo_writes_its_rule_is_held() {
    on_paused_clock(async || {
        for (head, required) in WRITTEN {
            for change in [PAUSED, PAUSED_BY_VALIDATION] {
                println!("{head}: {change}");
                Box::pin(voided_while_writing(head, required, change)).await;
            }
        }
    });
}

async fn voided_while_writing(head: &str, required: i64, change: &'static str) {
    let test = format!(
        "{VOIDED_WHILE_WRITING}is held to two approvals by the next scheduled pass when a head {head} is voided by the \
         time that write is recorded: {change}"
    );
    let Some(scenario) = Scenario::at(&test).await else { return };
    let scenario = Arc::new(scenario);
    scenario.assert_checks_run();
    // The first scheduled pass ticks the project, holds the new head to two and queues its review.
    scenario.passes(1).await;
    assert_eq!(scenario.required(), 2);

    // The change comes once, right after the provider has the rule Milo writes for the judgment.
    let is_voided = Arc::new(AtomicBool::new(false));
    let (changing, voided) = (scenario.clone(), is_voided.clone());
    scenario.source.on("requestReview").wait(move |asked| {
        let (scenario, voided) = (changing.clone(), voided.clone());
        async move {
            let answer = scenario.provider.answer(&asked)?;
            if scenario.required() == required && !voided.swap(true, Ordering::Relaxed) {
                Box::pin(scenario.change_rubric(change)).await;
            }
            Ok(answer)
        }
    });
    // The review ends and judges the head low; a raise to medium then asks for one approval.
    scenario.work().await;
    if required == 1 {
        assert_eq!(text_at(&scenario.pull().await, "tierJudgment.tier"), "low");
        scenario.raise("medium").await;
    }
    scenario.provider.serve(&scenario.source, "requestReview");
    assert!(is_voided.load(Ordering::Relaxed), "Milo wrote no such rule");

    // The provider has the voided judgment's rule; Milo records it and keeps the head's rule voided.
    let voided = scenario.pull().await;
    let kept = [("tierJudgment", Value::Null), ("voidedRuleHeadSha", text_at(&voided, "remote.headSha").into())];
    assert_holds(&voided, &kept);
    assert_eq!(scenario.required(), required);
    let changed = scenario.moment();
    scenario.passes(1).await;
    scenario.assert_held_since(&changed);

    scenario.assert_ruled_until_judged(rule(2, &REVIEWERS)).await;
    assert_eq!(text_at(&scenario.pull().await, "tierJudgment.tier"), "high");
    assert_eq!(scenario.rule(), rule(2, &REVIEWERS));
    scenario.assert_no_merge();
}

#[test]
fn a_rule_written_for_the_judgment_that_stands_is_kept() {
    on_paused_clock(async || {
        for (head, required) in WRITTEN {
            println!("{head}");
            let test =
                format!("{VOIDED_WHILE_WRITING}keeps the rule of a head {head} ({required}) in later passes");
            let Some(scenario) = Scenario::at(&test).await else { return };
            scenario.assert_checks_run();
            scenario.passes(1).await;
            scenario.work().await;
            if required == 1 {
                scenario.raise("medium").await;
            }
            let judged = [
                ("tierJudgment.status", "judged".into()),
                ("tierJudgment.requiredApprovals", required.into()),
                ("voidedRuleHeadSha", Value::Null),
            ];
            assert_holds(&scenario.pull().await, &judged);
            assert_eq!(scenario.required(), required);
            let written = scenario.moment();
            scenario.passes(3).await;
            assert_eq!(scenario.asked_since(&written, "requestReview"), 0);
            assert_eq!(scenario.required(), required);
        }
    });
}

#[test]
fn the_judgment_that_replaces_a_voided_one_clears_the_mark() {
    on_paused_clock(async || {
        let test = format!("{VOIDED_WHILE_WRITING}clears the voided mark");
        let Some(scenario) = Scenario::at(&test).await else { return };
        scenario.assert_checks_run();
        let delivered = scenario.shown().head_sha;
        scenario.passes(1).await;
        assert_eq!(scenario.change_rubric(REPLACED).await, "low");
        assert_eq!(scenario.pull().await.text("voidedRuleHeadSha"), delivered);
        scenario.passes(1).await;
        assert_eq!(scenario.required(), 2);
        scenario.until_judged().await;
        let judged = [("tierJudgment.tier", "low".into()), ("voidedRuleHeadSha", Value::Null)];
        assert_holds(&scenario.pull().await, &judged);
        assert_eq!(scenario.rule(), None);
        let written = scenario.moment();
        scenario.passes(3).await;
        assert_eq!(scenario.asked_since(&written, "requestReview"), 0);
        assert_eq!(scenario.rule(), None);
    });
}

const MEMBER_JOINS: &str = "a member joins the project";
const EMAILS_CHANGE: &str = "a reviewer changes their commit emails";
const BASELINE_ADOPTED: &str = "a new baseline is adopted";
const PROFILE_ACTIVATED: &str = "another profile is activated";
const JOINED_THEN_PAUSED: &str =
    "a member joins, its tier processing clears the judgment, and the active revision is paused";

/// The heads that such a change meets, with the approvals their rule requires.
const JUDGED: [(&str, i64); 2] =
    [("judged low without a rule", 0), ("raised to medium with a one-approval rule", 1)];

impl Scenario {
    /// Makes the change of this name to what the judgment rests on beside the diff and its target.
    async fn change_input(&self, change: &str) {
        match change {
            MEMBER_JOINS => self.add_viewer().await,
            EMAILS_CHANGE => {
                let emails = ["bob@example.test", "bob@work.example.test"];
                self.set_reviewer("bob", Some("bob"), &emails).await;
            }
            BASELINE_ADOPTED => self.adopt_baseline().await,
            PROFILE_ACTIVATED => self.activate_profile().await,
            JOINED_THEN_PAUSED => {
                self.add_viewer().await;
                let (automation, ctx) = (&self.services.automation, &self.ctx);
                let classified = automation.classify(ctx, &self.admin, &self.project_id, &self.pull_id).await;
                classified.expect("a tier processing");
                assert!(!self.has_judgment().await, "the judgment stands");
                self.pause_policy().await;
            }
            other => panic!("no input change {other}"),
        }
    }

    /// Adopts a new baseline of the same source: one that found what the adopted baseline found, under a run and a record
    /// of its own.
    async fn adopt_baseline(&self) {
        let adopted = self.one(Kind::Baselines, |baseline| baseline.text("status") == "adopted").await;
        let run = self.record(Kind::Runs, &adopted.text("runId")).await;
        let (run_id, id) = (random_uuid().expect("an id"), random_uuid().expect("an id"));
        let now = self.clock.now();
        let anew = |record: Object, id: &str| {
            record.with("id", id).with("revision", 0).with("createdAt", now).with("updatedAt", now)
        };
        self.put(Kind::Runs, anew(run, &run_id).with("resultId", &id)).await;
        let candidate = anew(adopted, &id).with("status", "candidate").with("runId", run_id);
        let candidate = candidate.with("adoptedSha", Value::Null).with("adoptedBy", Value::Null);
        let revision = revision_of(&self.put(Kind::Baselines, candidate).await);
        let baselines = &self.services.baselines;
        let adopted = baselines.adopt(&self.ctx, &self.admin.id, &self.project_id, &id, revision).await;
        adopted.expect("the new baseline");
    }

    /// Activates another profile of the same content, whose project polls every 10 minutes.
    async fn activate_profile(&self) {
        let project = self.record(Kind::Projects, &self.project_id).await;
        let profile = self.record(Kind::Profiles, &project.text("profileId")).await;
        let kept = ["checks", "requiredCi", "limits", "stages", "harnessInstructions", "workflow"];
        let mut input: Object = kept.into_iter().map(|key| (key, profile.member(key).clone())).collect();
        input.set("name", "Next profile").set("extensions", arr![]).set("parentId", profile.text("id"));
        let (projects, revision) = (&self.services.projects, revision_of(&project));
        let revised = projects.revise(&self.ctx, &self.admin.id, &self.project_id, &input, revision).await;
        let next = revised.expect("the next profile").value.id;
        let activated =
            projects.activate_profile(&self.ctx, &self.admin.id, &self.project_id, &next, revision).await;
        activated.expect("the profile's activation");
        self.poll_every(600_000).await;
    }

    /// Applies a factory definition that polls at this interval.
    async fn poll_every(&self, interval: i64) {
        let profile_id = self.record(Kind::Projects, &self.project_id).await.text("profileId");
        let now = self.clock.now();
        let operations = obj! {
            "pollIntervalMs" => interval, "maxConcurrent" => Value::Null, "maxConcurrentByState" => Object::new(),
            "stallMs" => Value::Null, "turnTimeoutMs" => Value::Null, "readTimeoutMs" => Value::Null,
        };
        let applied = obj! {
            "updatedAt" => now, "goal" => "product", "path" => "MILO.md", "commit" => base_sha(),
            "digest" => "b".repeat(64), "status" => "applied", "problems" => arr![], "profileId" => &profile_id,
            "activeProfileId" => &profile_id, "observedAt" => now, "operations" => operations,
        };
        let id = factory_definition_record_id(&self.project_id);
        let apply = |record: &mut Object| record.extend(applied.iter().map(|(key, value)| (key, value.clone())));
        self.edit(Kind::FactoryDefinitions, &id, apply).await;
    }
}

/// A test of a change to what a head's judgment rests on.
fn assert_held_after(change: &'static str) {
    on_paused_clock(async move || {
        for (head, required) in JUDGED {
            println!("{head}");
            let test = format!(
                "{VOIDED_BY_INPUTS}is held to two approvals by the next scheduled pass and keeps them until judged again \
                 when {change}, for a head {head}"
            );
            let Some(scenario) = Scenario::at(&test).await else { return };
            scenario.assert_checks_run();
            scenario.passes(1).await;
            let judged = scenario.pull().await;
            let expected =
                [("tierJudgment.status", "judged".into()), ("tierJudgment.requiredApprovals", required.into())];
            assert_holds(&judged, &expected);
            assert_eq!(scenario.rule(), if required == 1 { rule(1, &REVIEWERS) } else { None });

            let changed = scenario.moment();
            Box::pin(scenario.change_input(change)).await;
            scenario.passes(1).await;
            scenario.assert_held_since(&changed);

            // The hold stays until the project's tick has the same head judged again; the rule then follows that judgment.
            scenario.assert_ruled_until_judged(rule(2, &REVIEWERS)).await;
            let rejudged = scenario.pull().await;
            assert_eq!(text_at(&rejudged, "tierJudgment.headSha"), text_at(&judged, "remote.headSha"));
            let required = number_at(&rejudged, "tierJudgment.requiredApprovals");
            assert_eq!(scenario.rule(), if required == 0 { None } else { rule(required, &REVIEWERS) });
            scenario.assert_no_merge();
        }
    });
}

#[test]
fn a_head_is_held_until_judged_again_once_a_member_joins() {
    assert_held_after(MEMBER_JOINS);
}

#[test]
fn a_head_is_held_until_judged_again_once_a_reviewer_s_emails_change() {
    assert_held_after(EMAILS_CHANGE);
}

#[test]
fn a_head_is_held_until_judged_again_once_a_baseline_is_adopted() {
    assert_held_after(BASELINE_ADOPTED);
}

#[test]
fn a_head_is_held_until_judged_again_once_another_profile_is_active() {
    assert_held_after(PROFILE_ACTIVATED);
}

#[test]
fn a_head_whose_judgment_was_cleared_before_the_pause_is_held_until_judged_again() {
    assert_held_after(JOINED_THEN_PAUSED);
}

#[test]
fn a_stopped_pull_request_keeps_its_rule_when_a_member_joins() {
    on_paused_clock(async || {
        for (head, _) in JUDGED {
            let test = format!(
                "{VOIDED_BY_INPUTS}keeps the judged rule of a stopped pull request’s same head when a member joins, for a \
                 head {head}"
            );
            let Some(scenario) = Scenario::at(&test).await else { return };
            assert_cancelled(&scenario).await;
            scenario.passes(1).await;
            assert_eq!(text_at(&scenario.pull().await, "tierJudgment.status"), "stopped");
            let kept = scenario.rule();
            scenario.add_viewer().await;
            let joined = scenario.moment();
            // Past the project's tick, which processes the stopped pull request again.
            scenario.passes(11).await;
            assert_eq!(scenario.asked_since(&joined, "requestReview"), 0);
            assert_eq!(scenario.rule(), kept);
            assert_eq!(text_at(&scenario.pull().await, "tierJudgment.status"), "stopped");
            scenario.assert_no_merge();
        }
    });
}

#[test]
fn a_head_that_no_rule_can_hold_shows_that_nothing_enforces_its_approvals() {
    const UNENFORCED: &str = "활성 프로젝트 리뷰어도 Milo의 승인 규칙도 없어";
    on_paused_clock(async || {
        let test = format!("{VOIDED_BY_INPUTS}holds nothing on a head without a rule once no reviewer remains");
        let Some(scenario) = Scenario::at(&test).await else { return };
        scenario.assert_checks_run();
        scenario.passes(1).await;
        assert_eq!(scenario.rule(), None);
        for name in ["alice", "bob"] {
            scenario.set_reviewer(name, None, &[]).await;
        }
        let left = scenario.moment();
        // Past the project's tick, which voids the judgment and queues the head's review again.
        scenario.passes(11).await;
        assert!(!scenario.has_judgment().await, "the judgment stands");
        assert!(reasons(&scenario.pull().await).contains(UNENFORCED));
        assert_eq!(scenario.rule(), None);

        for _ in 0..4 {
            if scenario.is_judged().await {
                break;
            }
            scenario.work().await;
            scenario.passes(1).await;
        }
        // Judged low again, the head needs no approval, so nothing goes unenforced.
        let judged = scenario.pull().await;
        let low = [("tierJudgment.status", "judged".into()), ("tierJudgment.requiredApprovals", 0.into())];
        assert_holds(&judged, &low);
        assert!(!reasons(&judged).contains(UNENFORCED), "{}", reasons(&judged));
        assert_eq!(scenario.asked_since(&left, "requestReview"), 0);
        assert_eq!(scenario.rule(), None);
        scenario.assert_no_merge();
    });
}
