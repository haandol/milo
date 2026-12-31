use std::sync::Arc;

use ctx::Ctx;
use domain::{Code, code_of};
use jsjson::obj;
use ports::{InfrastructureFailure, Lifecycle, Runner};
use storetest::Table;

use super::{FixtureRunner, IMAGE_REVISION};
use crate::candidates::Candidates;

fn runner(table: &Table) -> FixtureRunner {
    let candidates = Candidates::read(&apitest::repository()).unwrap();
    FixtureRunner::new(apitest::store(table), Arc::new(candidates))
}

#[tokio::test]
async fn its_readiness_is_recorded_as_a_runtimes_is() {
    let Some(table) = Table::create().await else { return };
    let (ctx, runner) = (Ctx::background(), runner(&table));
    assert!(runner.recorded_readiness(&ctx).await.unwrap().is_none());
    let readiness = runner.readiness(&ctx).await.unwrap();
    let recorded = runner.recorded_readiness(&ctx).await.unwrap().unwrap();
    assert_eq!((recorded.readiness, &*recorded.image_revision), (readiness, IMAGE_REVISION));
    // It does not change, so a later report writes nothing.
    runner.readiness(&ctx).await.unwrap();
    assert_eq!(runner.recorded_readiness(&ctx).await.unwrap().unwrap().observed_at, recorded.observed_at);
}

#[tokio::test]
async fn an_input_outside_the_runtime_contract_is_refused() {
    let Some(table) = Table::create().await else { return };
    let (ctx, runner, lifecycle) = (Ctx::background(), runner(&table), Lifecycle::default());
    let task = || obj! { "scope" => obj! {}, "remainingMs" => 1000 };
    for refused in [
        runner.perform(&ctx, obj! { "run" => obj! { "kind" => "change" } }, &lifecycle).await.map(drop),
        runner.assess(&ctx, task(), &lifecycle).await.map(drop),
        runner.check(&ctx, task(), &lifecycle).await.map(drop),
    ] {
        assert_eq!(code_of(&refused.unwrap_err()), Code::InvalidInput);
    }
    assert!(runner.recorded_readiness(&ctx).await.unwrap().is_none(), "nothing was started");
}

/// Each execution ends with its call, so one of an earlier step was lost with its process and starts again.
#[tokio::test]
async fn an_execution_of_an_earlier_step_is_not_followed() {
    let Some(table) = Table::create().await else { return };
    let (ctx, runner) = (Ctx::background(), runner(&table));
    let lifecycle = Lifecycle { attach: Some("earlier".to_owned()), ..Lifecycle::default() };
    let refused = runner.perform(&ctx, obj! {}, &lifecycle).await.map(drop).unwrap_err();
    assert_eq!(refused.find::<InfrastructureFailure>().unwrap().code(), Code::NotReady);
}
