//! An under-tier that a validation finds while something else happens to its rubric revision.

use std::sync::Arc;

use base::Result;
use cstore::{OperationKind, Policy, PolicyStatus, TierValidationRow, User};
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Value, arr, obj};
use platform::hash;
use projects::receipt_id;
use records::Entry;
use replaytest::ports::{Case, Question, World};
use review_domain::activation_problems;
use store::{Kind, PAGE_SIZE};

use super::calls::{StepRecorder, policy, texts};
use super::provider::Provider;
use super::support::{FIXTURE, Services, Shared, find, read, unanswered};
use crate::automation::code_of;
use crate::{PolicyRef, ValidationStep};

const REJUDGE: &str = "등급 기준 개정이 바뀌어 다시 리뷰해야 합니다.";
const BARRED: &str = "과소 등급이 기록된 개정은 활성화하지 않습니다. 새 개정으로 다시 검증하세요.";

/// The recorded validation of a drafted revision with a low, a high and a medium case, of which the last has the diff of
/// the first and so is judged under its tier.
struct Validation {
    case: Case,
    world: World,
    services: Services,
    shared: Shared,
    provider: Arc<Provider>,
}

/// The one of a project without an active revision.
const ALONE: &str = "stays in every later validation, of a new revision or of another draft";
/// The one of a project whose active revision has the same content and judges the live pull request low.
const BESIDE_THE_ACTIVE: &str =
    "pauses the active revision when a revision with its content records the under-tier";

fn under_tier_case(test: &str) -> &'static Case {
    find(test, "validate", |case| {
        let is_under = case.result.member("underTier") == &Value::Bool(true);
        is_under && case.args.array("exampleIds").is_some_and(|ids| ids.len() == 3)
    })
}

/// Whether the runner is asked for the review of the last case.
fn reviews_the_last(question: &Question<'_>) -> bool {
    let reviewed = question.input.member("pull").member("remoteId");
    question.operation == "assess" && reviewed.as_js() == Some("14".as_ref())
}

impl Validation {
    async fn start(case: &Case) -> Option<Validation> {
        let world = World::start(&FIXTURE, case).await?;
        let shared = Shared::of(&world);
        let pulls = shared.objects(Kind::Pulls, &case.args.text("projectId")).await;
        // The live pull request is the one that is judged, where one is.
        let live = pulls.iter().find(|pull| pull.truthy("tierJudgment")).or(pulls.first());
        let live = live.map(|pull| pull.text("id")).unwrap_or_default();
        Some(Validation {
            services: Services::of(&world, case),
            provider: Provider::of(&world, &unanswered(case), &live),
            shared,
            world,
            case: case.clone(),
        })
    }

    fn project_id(&self) -> String {
        self.case.args.text("projectId")
    }

    fn example_ids(&self) -> Vec<String> {
        texts(self.case.args.member("exampleIds"))
    }

    async fn actor(&self) -> User {
        self.world.user(&self.case.args.text("actor")).await
    }

    async fn validate(
        &self,
        actor: &User,
        policy: &PolicyRef,
        step: Option<&ValidationStep>,
    ) -> Result<Entry<Policy>> {
        self.services.automation.validate(&self.world.ctx, actor, policy, &self.example_ids(), step).await
    }

    /// Validates as recorded and answers the revision as stored. It keeps the under-tier of the last case, is not
    /// validated again and shows that it is barred.
    async fn bar(&self, step: Option<&ValidationStep>) -> Object {
        let actor = &self.actor().await;
        let asked = policy(&self.case);
        let answered = self.validate(actor, &asked, step).await.unwrap();
        let stored = self.shared.object(Kind::Policies, &asked.id).await;
        assert_eq!(answered.object().to_json(), stored.to_json());
        assert_eq!(stored.bool("underTier"), Some(true));
        assert_eq!(texts(stored.member("underCases")), self.example_ids()[2..]);

        let current = PolicyRef { revision: stored.number("revision").unwrap(), ..asked };
        let again = self.validate(actor, &current, None).await;
        assert_eq!(again.err().and_then(|error| code_of(&error)), Some(Code::Conflict));
        let record = self.services.automation.under_tier_record(&self.world.ctx, &self.project_id()).await.unwrap();
        let problems = activation_problems(&stored, &record);
        assert!(problems.iter().any(|problem| problem == BARRED), "{problems:?}");
        stored
    }

    /// While the last case is reviewed, another validation's activation puts the revision in force in the place of the
    /// earlier one, and the live pull request is judged low on it.
    fn activate_meanwhile(&self) {
        let shared = self.shared.clone();
        let (id, project_id) = (self.case.args.text("id"), self.project_id());
        let actor_id = self.case.args.text("actor");
        self.provider.race(reviews_the_last, async move || {
            let now = shared.now();
            for active in shared.objects(Kind::Policies, &project_id).await {
                if active.text("status") == "active" {
                    let pause = |policy: &mut Object| {
                        policy.set("status", "paused").set("updatedAt", now);
                    };
                    shared.change(Kind::Policies, &active.text("id"), pause).await;
                }
            }
            let activate = |policy: &mut Object| {
                policy.set("status", "active").set("activatedBy", &actor_id).set("updatedAt", now);
            };
            shared.change(Kind::Policies, &id, activate).await;
            let revision = shared.object(Kind::Policies, &id).await.member("revision").clone();
            for pull in shared.objects(Kind::Pulls, &project_id).await {
                if pull.truthy("tierJudgment") {
                    let judge = |pull: &mut Object| {
                        let judgment = pull.object_mut("tierJudgment").expect("the judgment");
                        judgment.set("rubric", obj! { "id" => &id, "revision" => &revision });
                        pull.set("updatedAt", now);
                    };
                    shared.change(Kind::Pulls, &pull.text("id"), judge).await;
                }
            }
        });
    }

    /// The write that recorded the under-tier paused the revision in force with it: none is active, every open judgment is
    /// cleared, and the pause is audited.
    async fn assert_nothing_in_force(&self, stored: &Object) {
        assert_eq!(stored.text("status"), "paused");
        let policies = self.shared.objects(Kind::Policies, &self.project_id()).await;
        assert!(policies.iter().all(|policy| policy.text("status") != "active"));
        for pull in self.shared.objects(Kind::Pulls, &self.project_id()).await {
            if pull.object("remote").is_some_and(|remote| remote.text("state") == "open") {
                assert!(!pull.truthy("tierJudgment"));
                assert_eq!(
                    (&*pull.text("mergeState"), texts(pull.member("mergeReasons"))),
                    ("blocked", vec![REJUDGE.to_owned()])
                );
            }
        }
        let history = self.world.store.history(&self.world.ctx, &self.project_id(), 0, PAGE_SIZE).await.unwrap();
        let is_pause = |entry: &store::AuditEntry| {
            entry.action == "policy.under_tier_paused" && entry.target_id == stored.text("id")
        };
        assert!(history.iter().any(is_pause), "{history:?}");
    }

    /// Has the live pull request queued on the provider by the merge Milo sent for it, judged low on the revision that is
    /// activated meanwhile.
    async fn queue_a_merge(&self) {
        let project_id = self.project_id();
        let pulls = self.shared.objects(Kind::Pulls, &project_id).await;
        let pull = pulls.iter().find(|pull| pull.truthy("tierJudgment")).expect("a judged pull request");
        let id = pull.text("id");
        let remote = pull.object("remote").expect("the remote").clone().with("mergeQueued", true);
        let key = format!("{id}:{}:{}", remote.text("headSha"), hash("queued"));
        let receipt = obj! {
            "key" => &key,
            "kind" => "merge",
            "actorId" => self.case.args.text("actor"),
            "targetId" => &id,
            "state" => "confirmed",
            "fingerprint" => hash("queued"),
            "result" => remote.to_json(),
            "transmissionStarted" => true,
            "settlement" => Value::Null,
            "intent" => Value::Null,
        };
        let receipt_id = receipt_id(&project_id, OperationKind::Merge, &key);
        self.shared.add(Kind::Operations, &receipt_id, &project_id, receipt).await;
        let queue = |pull: &mut Object| {
            pull.set("remote", &remote)
                .set("mergeState", "queued")
                .set("mergeReasons", arr![])
                .set("mergeOperationKey", &key);
        };
        self.shared.change(Kind::Pulls, &id, queue).await;
        self.activate_meanwhile();
    }

    async fn is_queued(&self) -> bool {
        self.provider.remote().await.truthy("mergeQueued")
    }

    async fn live_pull(&self) -> Object {
        let pulls = self.shared.objects(Kind::Pulls, &self.project_id()).await;
        pulls.into_iter().find(|pull| pull.truthy("mergeOperationKey")).expect("the pull request")
    }

    /// The state and whether anything was sent of each cancellation of a queued merge.
    async fn cancellations(&self) -> Vec<(String, bool)> {
        let operations = self.shared.objects(Kind::Operations, &self.project_id()).await.into_iter();
        let cancellations = operations.filter(|operation| operation.text("kind") == "cancel_merge");
        cancellations.map(|operation| (operation.text("state"), operation.truthy("transmissionStarted"))).collect()
    }
}

/// The other validation, without the last case, records its result on the revision while the slow one reviews that case.
/// The under-tier is still recorded, and the other result kept.
#[tokio::test]
async fn an_under_tier_is_recorded_when_another_validation_finished_meanwhile() {
    let Some(validation) = Validation::start(under_tier_case(ALONE)).await else { return };
    let ids = validation.example_ids();
    let row = |id: &str, tier: &str| {
        obj! { "exampleId" => id, "expected" => tier, "judged" => tier, "outcome" => "match", "reasons" => arr![] }
    };
    let quick = arr![row(&ids[0], "low"), row(&ids[1], "high")];
    let (shared, id, rows) = (validation.shared.clone(), validation.case.args.text("id"), quick.clone());
    validation.provider.race(reviews_the_last, async move || {
        let now = shared.now();
        let finish = |policy: &mut Object| {
            let digest = hash(policy.member("rubric"));
            policy
                .set("validation", &rows)
                .set("underTier", false)
                .set("underCases", arr![])
                .set("unknownCases", Value::Null)
                .set("validatedRulesDigest", digest)
                .set("updatedAt", now);
        };
        shared.change(Kind::Policies, &id, finish).await;
    });
    let stored = validation.bar(None).await;
    assert_eq!(stored.member("validation"), &quick);
}

#[tokio::test]
async fn an_under_tier_pauses_the_revision_activated_while_its_validation_judged() {
    let Some(validation) = Validation::start(under_tier_case(BESIDE_THE_ACTIVE)).await else { return };
    validation.activate_meanwhile();
    let stored = validation.bar(None).await;
    validation.assert_nothing_in_force(&stored).await;
}

/// The validation is a control job's step, which keeps the cases judged before the under-tier on the job.
#[tokio::test]
async fn an_under_tier_of_a_deferred_validation_pauses_the_revision_activated_meanwhile() {
    let Some(validation) = Validation::start(under_tier_case(BESIDE_THE_ACTIVE)).await else { return };
    let job_id = "4d39776a-0220-4e2c-a528-80470d7649cc";
    let args = &validation.case.args;
    let job = obj! {
        "action" => "policy_validate",
        "targetId" => args.member("id"),
        "expectedRevision" => args.member("revision"),
        "exampleIds" => args.member("exampleIds"),
        "actorId" => args.member("actor"),
        "state" => "running",
        "result" => Value::Null,
        "error" => Value::Null,
        "startedAt" => validation.shared.now(),
        "completedAt" => Value::Null,
    };
    validation.shared.add(Kind::ControlJobs, job_id, &validation.project_id(), job).await;
    validation.activate_meanwhile();
    let recorder = Arc::new(StepRecorder::of(&validation.world, &validation.case).await);
    let step = ValidationStep { progress: None, detach: Some(Ctx::background()), recorder };
    let stored = validation.bar(Some(&step)).await;
    validation.assert_nothing_in_force(&stored).await;
    let job = validation.shared.object(Kind::ControlJobs, job_id).await;
    let rows: Vec<TierValidationRow> = read(job.member("progress").member("rows"));
    let judged: Vec<String> = rows.into_iter().map(|row| row.example_id).collect();
    assert_eq!(judged, validation.example_ids()[..2]);
}

/// Under an administrator's authority, before the validation answers and any later pass, whoever validates.
#[tokio::test]
async fn an_under_tier_cancels_the_merge_milo_queued_on_the_revision_it_pauses() {
    let recorded = under_tier_case(BESIDE_THE_ACTIVE);
    let mut by_contributor = recorded.clone();
    by_contributor.args.set("actor", "casey");
    for review in &mut by_contributor.runner {
        let scope = review.input.as_object_mut().and_then(|input| input.object_mut("scope"));
        scope.expect("the review's scope").set("actorId", "casey");
    }
    for case in [recorded, &by_contributor] {
        let Some(validation) = Validation::start(case).await else { return };
        validation.shared.add_contributor(&validation.project_id(), "casey").await;
        validation.queue_a_merge().await;
        let answered = validation.validate(&validation.actor().await, &policy(case), None).await.unwrap().value;
        assert_eq!((answered.status, answered.under_tier), (PolicyStatus::Paused, Some(true)));
        assert_eq!(validation.cancellations().await, [("confirmed".to_owned(), true)]);
        assert_eq!(validation.provider.sent(), ["cancelMerge"]);
        let pull = validation.live_pull().await;
        assert!(!pull.truthy("tierJudgment"));
        assert_eq!(pull.text("mergeState"), "blocked");
        assert_eq!(pull.object("remote").and_then(|remote| remote.bool("mergeQueued")), Some(false));
    }
}

/// A refused cancellation sent nothing and leaves its receipt released, and the next pass cancels the merge.
#[tokio::test]
async fn an_under_tier_keeps_the_pause_when_the_cancellation_is_refused() {
    let Some(validation) = Validation::start(under_tier_case(BESIDE_THE_ACTIVE)).await else { return };
    validation.queue_a_merge().await;
    validation.provider.fail_next("cancelMerge", Code::ProviderDenied);
    let actor = validation.actor().await;
    let asked = policy(&validation.case);
    let answered = validation.validate(&actor, &asked, None).await.unwrap().value;
    assert_eq!(answered.status, PolicyStatus::Paused);
    let stored = validation.shared.object(Kind::Policies, &asked.id).await;
    assert_eq!((&*stored.text("status"), stored.bool("underTier")), ("paused", Some(true)));
    let cancellations = validation.cancellations().await;
    assert!(matches!(&cancellations[..], [(_, false)]), "{cancellations:?}");
    assert_eq!(validation.provider.sent(), [""; 0]);
    assert!(validation.is_queued().await && !validation.live_pull().await.truthy("tierJudgment"));

    let automation = &validation.services.automation;
    automation.stop_queued(&validation.world.ctx, &actor, &validation.project_id(), None).await.unwrap();
    assert!(validation.cancellations().await.iter().any(|(state, _)| state == "confirmed"));
    assert_eq!(validation.provider.sent(), ["cancelMerge"]);
    assert!(!validation.is_queued().await);
}
