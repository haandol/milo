//! The activation of a workflow that names the baseline, the model and the decisions it rests on.

use cstore::{Baseline, Decision, DecisionStatus, Evolution, EvolutionTargetKind, Profile};
use domain::Code;
use jsjson::{Object, Value, arr, obj};
use platform::hash;
use records::{Entry, required};
use replaytest::{Case, World, failure};
use store::Kind;

use crate::evolutions::answer;
use crate::recording::{RECORDING, evolutions_of};
use crate::review_rules::with_decision_basis;
use crate::support::save;

/// The bundle of a profile and the decision its workflow rests on, both confirmed by their owners.
struct Bundle {
    world: World,
    /// The recorded activation of the bundle it is made of.
    recorded: &'static Case,
    /// Its own activation.
    case: Case,
    baseline: Baseline,
    profile_id: String,
    decision_id: String,
}

impl Bundle {
    /// The workflow names the first revisions of the baseline and the decision, as `edit` changes it. The profile is the
    /// first of the targets. None skips the test.
    async fn start(edit: impl FnOnce(&mut Object)) -> Option<Bundle> {
        let calls = &RECORDING.calls;
        let recorded = calls.find("requirement confirmation by its owner separately", "activate", 1);
        let mut case = recorded.clone();
        let world = World::start(calls, recorded, with_decision_basis).await?;
        let (ctx, store) = (&world.ctx, &*world.store);
        let bundle = required::<Evolution>(ctx, store, &case.args.text("id")).await.expect("a bundle");
        let target = |kind| bundle.value.targets.iter().find(|target| target.kind == kind).expect("a target");
        let (profile_id, decision) =
            (&target(EvolutionTargetKind::Profile).id, target(EvolutionTargetKind::Decision));
        let baseline_id = bundle.value.before.baseline_id.as_ref().expect("a baseline");
        let baseline = required::<Baseline>(ctx, store, baseline_id).await.expect("a baseline").value;

        let mut references = obj! {
            "baseline" => obj! {
                "id" => baseline_id,
                "revision" => 1,
                "sourceSha" => &bundle.value.before.source_sha,
            },
            "adrs" => arr![],
            "contextIds" => arr![],
            "ruleIds" => arr![],
            "decisions" => arr![obj! { "id" => &decision.id, "revision" => 1, "digest" => &decision.digest }],
        };
        edit(&mut references);
        let mut profile = stored_profile(&world, profile_id).await.object().clone();
        profile.object_mut("workflow").expect("a workflow").set("references", references);
        save(&world, Kind::Profiles, &profile).await;
        let profile = stored_profile(&world, profile_id).await;

        let mut record = bundle.object().clone();
        for (list, id) in [("targets", "id"), ("approvals", "targetId")] {
            let items = record.get_mut(list).and_then(Value::as_array_mut).expect("a list");
            items.sort_by_key(|item| *item.member(id) != Value::from(profile_id));
            let confirmed = items.first_mut().and_then(Value::as_object_mut).expect("the profile");
            confirmed.set("digest", hash(profile.object()));
        }
        let targets = record.get_mut("targets").and_then(Value::as_array_mut).expect("the targets");
        targets[0].as_object_mut().expect("the profile").set("revision", profile.value.revision);
        save(&world, Kind::Evolutions, &record).await;
        case.args.object_mut("raw").expect("an activation").set("revision", bundle.value.revision + 1.0);
        let (profile_id, decision_id) = (profile_id.clone(), decision.id.clone());
        Some(Bundle { world, recorded, case, baseline, profile_id, decision_id })
    }

    async fn activate(&self) -> base::Result<Value> {
        let (evolutions, _) = evolutions_of(self.recorded, &self.world);
        answer(&evolutions, &self.case, &self.world.ctx).await
    }
}

async fn stored_profile(world: &World, id: &str) -> Entry<Profile> {
    required::<Profile>(&world.ctx, &*world.store, id).await.expect("a profile")
}

/// The decision is approved before the profile that rests on it, though the bundle names the profile first.
#[tokio::test]
async fn an_activated_workflow_names_what_it_rests_on_as_it_is_adopted() {
    let Some(bundle) = Bundle::start(|_| {}).await else { return };
    bundle.activate().await.expect("an adopted bundle");
    let world = &bundle.world;
    let decision = required::<Decision>(&world.ctx, &*world.store, &bundle.decision_id).await.expect("a decision");
    assert_eq!(decision.value.status, DecisionStatus::Approved);
    let profile = stored_profile(world, &bundle.profile_id).await;
    let references = profile.object().member("workflow").member("references");
    let named = references.member("baseline").member("revision");
    assert_eq!(named.as_number(), Some(bundle.baseline.revision));
    let [named] = references.member("decisions").as_array().expect("the decisions") else { panic!("one decision") };
    assert_eq!(named.member("revision").as_number(), Some(decision.value.revision));
}

#[tokio::test]
async fn a_workflow_that_rests_on_another_baseline_or_model_is_not_activated() {
    let of_another_version = |references: &mut Object| {
        references.object_mut("baseline").expect("a baseline").set("sourceSha", "0".repeat(40));
    };
    let of_another_model = |references: &mut Object| {
        references.set("ontology", obj! { "id" => "another", "revision" => 1 });
    };
    for edit in [&of_another_version as &(dyn Fn(&mut Object) + Sync), &of_another_model] {
        let Some(bundle) = Bundle::start(edit).await else { return };
        let kinds = &RECORDING.calls.kinds;
        let before = bundle.world.records(kinds).await;
        let refusal = bundle.activate().await.expect_err("a refusal");
        assert_eq!(failure(&refusal), Code::Conflict.to_string());
        assert_eq!(bundle.world.records(kinds).await, before);
    }
}
