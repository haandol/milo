//! Every recorded call of the loop, made again from the same records, time and answers.

use std::collections::BTreeMap;

use base::Result;
use replaytest::on_threads;
use store::Kind;

use crate::recording::{Call, KINDS, RECORDING};
use crate::world::World;

/// The features whose work the loop starts beside itself.
const BESIDE: [&str; 3] = ["factoryDefinitions", "telemetry", "tickets"];

/// It makes the same calls on the features in the same order, those made side by side in any, with the same arguments, asks
/// the provider the same, checks its lease as often, fails the same way, and leaves the same records byte for byte and the
/// same audit entries. What it decides a pull request's processing by (whose authority reconciles it, and whether its tier
/// is voided, unheld, unruled or current) is asked of review automation as well, which must answer the same wherever it
/// asks no provider.
#[tokio::test(flavor = "multi_thread")]
async fn every_recorded_call_does_as_recorded() {
    let calls = RECORDING.calls.iter().enumerate();
    let differences = on_threads(calls.collect(), async |table, (at, call): (usize, &Call)| {
        let call = within_poll_floor(call);
        let world = World::on(table, &call, RECORDING.before(&call), |_, _| {}).await;
        let ended = world.call(&call).await;
        let differences = differences_of(&world, &call, ended).await;
        differences.into_iter().map(|text| format!("#{at} {} / {}: {text}", call.test, call.call)).collect()
    })
    .await;
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

/// The call without the polls of a connection within a minute of its last one. The shortest interval rose to that after
/// the calls were recorded, so those polls are not made now.
fn within_poll_floor(call: &Call) -> Call {
    let records = RECORDING.before(call);
    let is_early = |id: &str, at: i64| {
        let connection = records.of(Kind::EventConnections).any(|(held, _)| held == id);
        let polled_at = connection.then(|| records.object(Kind::EventConnections, id).number("lastPolledAt"));
        polled_at.flatten().is_some_and(|polled_at| at as f64 - polled_at < factory::POLL_MS.min as f64)
    };
    let mut call = call.clone();
    call.services.retain(|service| {
        let id = service.args.as_array().and_then(|args| args.first()?.as_js()?.to_str());
        service.name() != "intake.pollScheduled" || !is_early(id.unwrap_or_default(), service.now)
    });
    call
}

async fn differences_of(world: &World, call: &Call, ended: Result<()>) -> Vec<String> {
    let mut differences = world.differences();
    let mut differ = |what: &str, got: String, wanted: String| {
        if got != wanted {
            differences.push(format!("{what}:\n got {got}\nwant {wanted}"));
        }
    };
    let recorded = call.services.iter();
    let recorded = recorded.map(|call| format!("{} {}", call.name(), replaytest::ports::sorted_json(&call.args)));
    differ("calls", ordered(world.calls()).join("\n"), ordered(recorded.collect()).join("\n"));
    let outcome = ended.as_ref().err().map(replaytest::failure);
    differ("outcome", format!("{outcome:?}"), format!("{:?}", call.failure));

    let ((records, audits), (recorded, recorded_audits)) = (world.left().await, call.after());
    differ("audit entries", format!("{:#?}", by_project(&audits)), format!("{:#?}", by_project(&recorded_audits)));
    differences.extend(records.differences(&recorded, &KINDS));
    differences
}

/// The calls with each run of those made side by side in the order of their texts: the polls, and the work beside the loop.
fn ordered(mut calls: Vec<String>) -> Vec<String> {
    let together = |call: &String| match call.split('.').next() {
        Some("intake") => Some("polls"),
        Some(feature) if BESIDE.contains(&feature) => Some("beside"),
        _ => None,
    };
    for together in calls.chunk_by_mut(|a, b| together(a).is_some() && together(a) == together(b)) {
        together.sort_unstable();
    }
    calls
}

/// The entries of each project in their order.
fn by_project(audits: &[String]) -> BTreeMap<&str, Vec<&str>> {
    let mut projects: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (project, entry) in audits.iter().filter_map(|audit| audit.split_once(' ')) {
        projects.entry(project).or_default().push(entry);
    }
    projects
}
