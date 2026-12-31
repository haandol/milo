//! What a pass starts of the work that waits, and under which limits.

use cstore::{FactoryDefinitionRecord, Run, RunStatus, WorkRequest};
use jsjson::{Object, Value, arr, obj};
use profile::{factory_definition_record_id, factory_loop_record_id};

use crate::work::{Work, conducted_by};

/// A change that waits for the next pass, and another change of its project, changed by `edit`, that works with a conductor of
/// its own.
async fn queued_change(edit: impl FnOnce(&mut Object)) -> Option<Work> {
    let work = Work::change(|run| {
        run.set("status", "queued");
        run.set("stage", "queued");
        run.set("conductor", Value::Null);
        run.set("activeSince", Value::Null);
        run.delete("execution");
    })
    .await?;
    let mut other = work.stored().await.object().clone();
    let limits = other.object("profile").expect("the run's profile").member("limits").clone();
    other.set("id", "other-change");
    other.set("revision", 0);
    other.set("status", "running");
    other.set("stage", "preparing");
    other.set("budget", obj! { "id" => "other-change", "limits" => limits });
    conducted_by("other-conductor")(&mut other);
    edit(&mut other);
    work.put::<Run>(other, 0.0).await;
    Some(work)
}

fn of_another_change(run: &mut Object) {
    run.set("logicalKey", "another-change");
}

/// Records the operational settings the project's definition of the record id last applied.
async fn applied(work: &Work, id: &str, goal: &str, settings: Object) {
    let mut operations = obj! {
        "maxConcurrent" => Value::Null, "maxConcurrentByState" => Object::new(), "pollIntervalMs" => Value::Null,
        "readTimeoutMs" => Value::Null, "stallMs" => Value::Null, "turnTimeoutMs" => Value::Null,
    };
    for (setting, value) in settings.iter() {
        operations.set(setting, value.clone());
    }
    let (ctx, store) = (&work.world.ctx, &*work.world.store);
    let earlier = records::stored::<FactoryDefinitionRecord>(ctx, store, id).await.expect("the earlier definition");
    let revision = earlier.map_or(0.0, |earlier| earlier.value.revision);
    let definition = obj! {
        "id" => id, "projectId" => work.run().await.project_id, "revision" => revision, "createdAt" => 1,
        "updatedAt" => 1, "goal" => goal, "path" => "MILO.md", "commit" => "commit", "digest" => "digest",
        "status" => "applied", "profileId" => Value::Null, "problems" => arr![], "observedAt" => 1,
        "operations" => operations,
    };
    work.put::<FactoryDefinitionRecord>(definition, revision).await;
}

/// One logical change has one writer at a time, while different changes of a repository work side by side.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_waits_only_while_another_run_writes_the_same_logical_change() {
    let Some(same) = queued_change(|_| ()).await else { return };
    assert_eq!(same.pass().await.status, RunStatus::Queued);
    assert_eq!(same.runner.started(), 0);

    let Some(other) = queued_change(of_another_change).await else { return };
    assert_eq!(other.pass().await.status, RunStatus::Completed);
    assert_eq!(other.runner.started(), 3);
}

/// A later change of the settings reaches only work that starts after it. The factory loop's work takes its own definition's
/// time limits.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_keeps_the_limits_in_effect_when_it_started() {
    let improvement = obj! {
        "caseIds" => arr![], "casesLeftOut" => arr![], "points" => arr![], "reviewId" => "review",
    };
    for (improvement, stall_ms) in [(None, 120_000.0), (Some(improvement), 90_000.0)] {
        let Some(work) = queued_change(of_another_change).await else { return };
        let project_id = work.run().await.project_id;
        work.edit(|run| {
            let profile = run.object("profile").expect("the run's profile").clone();
            run.set("profile", profile.with("factory", obj! { "agent" => obj! { "maxTurns" => 7 } }));
            if let Some(improvement) = improvement {
                run.set("improvement", improvement);
            }
        })
        .await;
        let settle = async |product: i64, factory_loop: i64| {
            let settings = |stall_ms: i64| obj! { "stallMs" => stall_ms, "readTimeoutMs" => 9_000 };
            applied(&work, &factory_definition_record_id(&project_id), "product", settings(product)).await;
            applied(&work, &factory_loop_record_id(&project_id), "factory", settings(factory_loop)).await;
        };
        let limits = async || {
            let limits = work.run().await.execution.expect("the limits it started under");
            [limits.stall_ms, limits.read_timeout_ms, limits.max_turns]
        };
        settle(120_000, 90_000).await;
        work.runs.tick(&work.world.ctx).await.unwrap();
        settle(240_000, 240_000).await;
        assert_eq!(limits().await, [stall_ms, 9_000.0, 7.0]);
        work.runs.idle(&work.world.ctx).await.unwrap();
        assert_eq!(limits().await, [stall_ms, 9_000.0, 7.0]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_waits_while_its_ticket_state_is_at_its_limit() {
    for (limit, is_waiting) in [(1, true), (2, false)] {
        let Some(work) = queued_change(of_another_change).await else { return };
        let run = work.run().await;
        let request = work.record::<WorkRequest>(run.request_id.as_deref().expect("the change's request")).await;
        let ticket = obj! {
            "createdAt" => Value::Null, "identifier" => "T-1", "labels" => arr![], "observedAt" => 1,
            "priority" => Value::Null, "state" => "In Progress",
        };
        let ticketed = request.object().clone().with("ticket", ticket);
        work.put::<WorkRequest>(ticketed, request.value.revision).await;
        let settings = obj! { "maxConcurrentByState" => obj! { "in progress" => limit } };
        applied(&work, &factory_definition_record_id(&run.project_id), "product", settings).await;
        work.runs.tick(&work.world.ctx).await.unwrap();
        assert_eq!(work.run().await.status == RunStatus::Queued, is_waiting, "a limit of {limit}");
        work.runs.idle(&work.world.ctx).await.unwrap();
    }
}
