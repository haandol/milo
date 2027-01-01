//! The recorded calls of the evolutions, made again.

use std::sync::Arc;

use async_trait::async_trait;
use base::{Result, err};
use cstore::PatternPeriodExcluded;
use ctx::Ctx;
use domain::{Code, code_of};
use jsjson::{Raw, Value, arr};
use loop_evolutions::{Evolutions, PatternGroup};
use platform::{Dependencies, StateStore};
use replaytest::{Answer, Case, World, replay};
use store::{Boxed, Kind, Transactions, atomic};

use crate::recording::{RECORDING, evolutions_of};
use crate::review_rules::with_decision_basis;
use crate::support::save;

#[tokio::test(flavor = "multi_thread")]
async fn every_call_answers_and_writes_as_recorded() {
    let is_own = |case: &Case| case.service == "evolutions";
    let differences = replay(&RECORDING.calls, is_own, with_decision_basis, call).await;
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}

/// Makes one recorded call, with the runs service answering and writing as it did.
async fn call(case: &Case, world: &World) -> Result<Answer> {
    let (evolutions, runs) = evolutions_of(case, world);
    let answer = answer(&evolutions, case, &world.ctx).await;
    runs.assert_all_made();
    answer.map(Answer::Given)
}

/// What the evolutions answer to the call.
pub async fn answer(evolutions: &Evolutions, case: &Case, ctx: &Ctx) -> Result<Value> {
    let args = &case.args;
    let (actor_id, project_id, id) = (&case.actor_id(), &args.text("projectId"), &args.text("id"));
    let raw = args.member("raw");
    let revision = || args.number("revision").expect("a revision");
    Ok(match case.call.as_str() {
        "activate" => evolutions.activate(ctx, actor_id, project_id, id, raw).await?.raw().into(),
        "confirm" => evolutions.confirm(ctx, actor_id, project_id, id, raw).await?.raw().into(),
        "generate" => evolutions.generate(ctx, actor_id, project_id, id, raw).await?.raw().into(),
        "patternFindings" => evolutions.pattern_findings(ctx, actor_id, project_id).await?.object().into(),
        "patterns" => {
            evolutions.patterns(ctx, actor_id, project_id).await?.iter().map(PatternGroup::object).collect()
        }
        "prepare" => evolutions.prepare(ctx, actor_id, project_id, id, raw).await?.raw().into(),
        "prepareBatch" => evolutions.prepare_batch(ctx, actor_id, project_id, id, raw).await?.raw().into(),
        "reject" => evolutions.reject(ctx, actor_id, project_id, id, revision()).await?.raw().into(),
        "requestReview" => evolutions.request_review(ctx, actor_id, project_id, id, revision()).await?.raw().into(),
        "rework" => evolutions.rework(ctx, actor_id, project_id, id, raw).await?.raw().into(),
        "startPattern" => evolutions.start_pattern(ctx, actor_id, project_id, raw).await?.raw().into(),
        call => panic!("an unknown call {call}"),
    })
}

/// A store that loses the last write of an activation, that of the adopted bundle.
struct LosesTheAdoption(Arc<dyn StateStore>);

#[async_trait]
impl StateStore for LosesTheAdoption {
    fn inner(&self) -> &dyn StateStore {
        &*self.0
    }

    async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        let is_adopted = |value: &Raw| value.object().is_some_and(|bundle| bundle.text("status") == "adopted");
        if kind == Kind::Evolutions && is_adopted(&value) {
            return Err(err!("the adoption was lost"));
        }
        self.0.put(ctx, kind, value, expected).await
    }
}

impl Transactions for LosesTheAdoption {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        self.0.atomic_dyn(ctx, operation)
    }
}

/// The project, the candidate profile and the bundle stay as they were, and nothing is audited.
#[tokio::test]
async fn an_activation_that_fails_at_its_last_write_changes_nothing() {
    let calls = &RECORDING.calls;
    let case = calls.find("does not reset consumed rounds", "activate", 0);
    assert_eq!(case.failure, None, "the recorded activation");
    let losing = |dependencies: Dependencies| {
        with_decision_basis(Dependencies {
            store: Arc::new(LosesTheAdoption(dependencies.store.clone())),
            ..dependencies
        })
    };
    let Some(world) = World::start(calls, case, losing).await else { return };
    let failure = call(case, &world).await.err().expect("a lost adoption");
    assert_eq!(failure.to_string(), "the adoption was lost");
    assert_eq!(world.records(&calls.kinds).await, calls.records(case.before));
    assert_eq!(world.audits().await, Vec::<String>::new());
}

/// The findings make one review whoever starts it, so only the call that stored it is audited as its start.
#[tokio::test]
async fn a_pattern_review_started_twice_at_once_is_stored_and_audited_once() {
    let calls = &RECORDING.calls;
    let case = calls.cases.iter().find(|case| case.call == "startPattern" && case.failure.is_none());
    let case = case.expect("a started pattern review");
    let Some(world) = World::start(calls, case, with_decision_basis).await else { return };
    let (one, other) = (evolutions_of(case, &world).0, evolutions_of(case, &world).0);
    let (first, second) = tokio::join!(answer(&one, case, &world.ctx), answer(&other, case, &world.ctx));
    first.and(second).expect("both starts");
    let audits = world.audits().await;
    assert_eq!(audits.iter().filter(|entry| entry.contains(" review.pattern ")).count(), 1, "{audits:?}");
}

/// The call fails and stores no review.
#[tokio::test]
async fn a_finding_whose_review_holds_no_session_starts_no_pattern_review() {
    let calls = &RECORDING.calls;
    let case = calls.cases.iter().find(|case| case.call == "startPattern" && case.failure.is_none());
    let case = case.expect("a started pattern review");
    let Some(world) = World::start(calls, case, with_decision_basis).await else { return };
    let (ctx, store) = (&world.ctx, &*world.store);
    for review in world.records(&[Kind::Reviews]).await.objects(Kind::Reviews) {
        let evidence = review.object("evidence").expect("evidence").clone().with("sessions", Value::Array(vec![]));
        let revision = review.number("revision").expect("a revision") as i64;
        let emptied = review.with("evidence", evidence).to_json();
        let write = atomic(store, ctx, |ctx| {
            let emptied = emptied.clone();
            async move { store.put(&ctx, Kind::Reviews, emptied.into(), revision).await }
        });
        write.await.expect("a review without sessions");
    }
    let before = (world.records(&calls.kinds).await, world.audits().await);
    let failed = answer(&evolutions_of(case, &world).0, case, ctx).await.expect_err("no pattern review");
    assert_eq!(code_of(&failed), Code::InternalError);
    assert_eq!((world.records(&calls.kinds).await, world.audits().await), before);
}

/// Nothing is written or audited again.
#[tokio::test]
async fn an_adopted_bundle_answers_as_it_is_when_it_is_activated_again() {
    let calls = &RECORDING.calls;
    let case = calls.find("does not reset consumed rounds", "activate", 0);
    let Some(world) = World::start(calls, case, with_decision_basis).await else { return };
    let (evolutions, _) = evolutions_of(case, &world);
    let first = answer(&evolutions, case, &world.ctx).await.expect("an adopted bundle");
    let adopted = (world.records(&calls.kinds).await, world.audits().await);
    let again = answer(&evolutions, case, &world.ctx).await.expect("the adopted bundle");
    assert_eq!(again, first);
    assert_eq!((world.records(&calls.kinds).await, world.audits().await), adopted);
}

/// Both requests have them too, so they would recur often enough for an improvement of the execution method.
#[tokio::test]
async fn findings_about_business_meaning_wait_for_their_owner_outside_the_improvement() {
    let calls = &RECORDING.calls;
    let case = calls.cases.iter().find(|case| case.call == "startPattern" && case.failure.is_none());
    let case = case.expect("a started pattern review");
    let Some(world) = World::start(calls, case, with_decision_basis).await else { return };
    let (ctx, project_id) = (&world.ctx, &case.args.text("projectId"));
    for mut review in world.records(&[Kind::Reviews]).await.objects(Kind::Reviews) {
        let Some(assessment) = review.object_mut("assessment") else { continue };
        let findings = assessment.get_mut("findings").and_then(Value::as_array_mut).expect("the findings");
        let found = findings[0].as_object().expect("a finding").clone();
        for cause in ["knowledge_gap", "requirement_unclear"] {
            findings.push(found.clone().with("id", cause).with("cause", cause).into());
        }
        save(&world, Kind::Reviews, &review).await;
    }

    let (evolutions, _) = evolutions_of(case, &world);
    let found = evolutions.pattern_findings(ctx, &case.actor_id(), project_id).await.expect("the findings");
    let waits = |finding: &PatternPeriodExcluded| {
        (finding.finding_id.clone(), finding.cause.as_str().to_owned(), finding.reason.contains("소유자의 확인"))
    };
    let mut waiting: Vec<_> = found.excluded.iter().map(waits).collect();
    waiting.sort();
    let meaning = ["knowledge_gap", "knowledge_gap", "requirement_unclear", "requirement_unclear"];
    assert_eq!(waiting, meaning.map(|cause| (cause.to_owned(), cause.to_owned(), true)));

    answer(&evolutions, case, ctx).await.expect("the pattern review of the other findings");
    let reviews = world.records(&[Kind::Reviews]).await.objects(Kind::Reviews);
    let pattern = reviews.iter().find(|review| review.text("kind") == "pattern").expect("the pattern review");
    let grouped = pattern.member("evidence").member("pattern").member("causes");
    assert_eq!(grouped, &arr!["instruction_ignored"]);
}
