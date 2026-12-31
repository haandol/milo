//! Who may start a review, and the records its proposals bind.

use base::Result;
use jsjson::Value;
use profile::ensure_independent_adoption;
use replaytest::failure;
use review::{ensure_review_admission, exact_target};
use storetest::Table;

use crate::recording::{Admission, RECORDING};
use crate::world::{World, replayed};

fn failure_of<T>(result: &Result<T>) -> Option<String> {
    result.as_ref().err().map(failure)
}

/// Only the request's owners review its work and only administrators the project's, cancelled requests and stopped
/// sessions are refused, and a review uses the allowance it shares.
#[tokio::test(flavor = "multi_thread")]
async fn a_review_is_admitted_or_refused_as_recorded() {
    let differences = replayed(&RECORDING.admissions, async |table, admission: &Admission| {
        let world = World::before(table, &admission.state).await;
        let admitted =
            ensure_review_admission(&world.ctx, &world.context, &admission.actor_id, &admission.review).await;
        let failure = failure_of(&admitted);
        let differs = failure != admission.failure;
        differs
            .then(|| format!("{}: got {failure:?}, want {:?}", admission.name, admission.failure))
            .into_iter()
            .collect()
    })
    .await;
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

#[tokio::test]
async fn a_proposal_binds_what_its_target_says_as_well_as_its_revision() {
    let Some(table) = Table::create().await else { return };
    let world = World::before(&table, &RECORDING.target_state).await;
    for target in &RECORDING.targets {
        let found = exact_target(&world.ctx, &world.context, &target.project_id, &target.reference).await;
        assert_eq!(failure_of(&found), target.failure, "{}", target.name);
        let record = found.map_or(Value::Null, Value::from);
        assert_eq!(record.to_json(), target.record.to_json(), "{}", target.name);
    }
}

/// Separate adoption entry points cannot activate one member of a pending coordinated change.
#[tokio::test]
async fn a_record_of_a_pending_evolution_is_not_adopted_alone() {
    let Some(table) = Table::create().await else { return };
    for adoption in &RECORDING.adoptions {
        let world = World::before(&table, &adoption.state).await;
        let adopted =
            ensure_independent_adoption(&world.ctx, &world.context, &RECORDING.project_id, &adoption.id).await;
        assert_eq!(failure_of(&adopted), adoption.failure, "{}", adoption.name);
    }
}
