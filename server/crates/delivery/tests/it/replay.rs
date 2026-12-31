use replaytest::ports::replay;

use crate::support::{FIXTURE, Services, age_settled_receipt};

/// Every recorded call is made again from the same records, provider answers, ticket waits and time: publications,
/// read-backs of lost ones, settlements, integrations, CI repairs, refreshes and the ends of batches. It asks the
/// provider the same questions (a publication with the same title, description and changes), answers the same result or
/// failure, writes the same records and audit entries and calls the same hooks.
#[tokio::test(flavor = "multi_thread")]
async fn every_recorded_call_does_the_same_again() {
    let refused = FIXTURE.cases.iter().filter(|case| !FIXTURE.is_canonical(case)).count();
    assert_eq!(refused, 9, "calls that started from a record outside the contract");

    let differences = replay(
        &FIXTURE,
        |case| FIXTURE.is_canonical(case),
        async |case, world| {
            age_settled_receipt(case, world).await;
            Services::of(world, case).call(case).await
        },
    )
    .await;
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}
