//! The alarm gauges of a scheduled dispatcher pass.

use std::sync::{Arc, Mutex};

use jsjson::{Object, Value, obj};
use observability::FactoryTelemetry;
use platform::{Context, Dependencies};
use rules::telemetry::AlarmMetrics;
use store::Kind;
use storetest::Document;

use crate::support::World;

/// The gauges a pass over the world records, without the line's metadata.
async fn gauges(world: &World, canary_project: Option<&str>) -> Object {
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = lines.clone();
    let dependencies = Dependencies {
        alarm_metrics: AlarmMetrics::to("milo", move |line| sink.lock().unwrap().push(line.to_owned())),
        daily_token_limit: 1_000.0,
        canary_project: canary_project.map(str::to_owned),
        ..world.dependencies()
    };
    let telemetry = FactoryTelemetry::new(Arc::new(Context::new(dependencies).expect("a context")));
    telemetry.alarm_snapshot(&world.ctx).await.expect("the alarm gauges");
    let [line] = &lines.lock().unwrap()[..] else { panic!("not one line") };
    let mut document = jsjson::parse(line).expect("a JSON line").as_object().expect("an object").clone();
    document.delete("_aws");
    document
}

#[tokio::test]
async fn each_pass_records_the_days_tokens_beside_their_cap_and_the_canary_while_it_is_on() {
    let Some(world) = World::start().await else { return };
    // The three runs used 6, 2 and 2 tokens today, and all ended.
    let without_canary = obj! {
        "Installation" => "milo",
        "WorkInFlight" => 0,
        "EndsAwaitingConfirmation" => 0,
        "InfrastructureFailureStreak" => 0,
        "WorkProgressed" => 0,
        "DailyTokens" => 10,
        "DailyTokenLimit" => 1_000,
    };
    assert_eq!(gauges(&world, None).await.to_json(), without_canary.to_json());

    let with_canary = |failing: i32| without_canary.clone().with("CanaryFailing", failing).to_json();
    let project_id = Some(world.project_id.as_str());
    let canary = obj! {
        "day" => observability_domain::canary_day(world.time.now()),
        "deadline" => world.time.now() + 60_000,
        "outcome" => "passed",
        "judgedAt" => world.time.now(),
        "cleanedAt" => Value::Null,
    };
    let set = async |outcome: &str| {
        let canary = canary.clone().with("outcome", outcome);
        world.edit(Kind::Requests, &world.request_id, |request| request.with("canary", canary)).await;
    };
    set("passed").await;
    assert_eq!(gauges(&world, project_id).await.to_json(), with_canary(0));
    set("failed").await;
    assert_eq!(gauges(&world, project_id).await.to_json(), with_canary(1));

    // The canary of requests that cannot be read is unknown, and the other gauges are recorded.
    let broken = Document::new(Kind::Requests.as_str(), "request-2", &world.project_id, 1, r#"{"id":7}"#);
    world.table.write(&[broken]).await;
    assert_eq!(gauges(&world, project_id).await.to_json(), without_canary.to_json());
}
