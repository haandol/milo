//! What a pass starts of the work that waits, and under which limits.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use cstore::{FactoryDefinitionRecord, Project, Run, RunStatus, WorkRequest};
use ctx::Ctx;
use jsjson::{Object, Value, arr, obj};
use profile::{factory_definition_record_id, factory_loop_record_id};
use runs::ClaimPicks;
use tickets::ClaimPick;
use tokio::join;
use tokio::sync::Barrier;
use tokio::time::timeout;

use crate::contention::StartedConductors;
use crate::recording::Call;
use crate::work::{CHANGE, Work, conducted_by};

/// A change that waits for the next pass, and another change of its project, changed by `edit`, that works with a conductor of
/// its own.
async fn queued_change(edit: impl FnOnce(&mut Object)) -> Option<Work> {
    queued_change_of(&CHANGE, edit).await
}

async fn queued_change_of(call: &Call, edit: impl FnOnce(&mut Object)) -> Option<Work> {
    let work = Work::start(call, |run| {
        run.set("status", "queued");
        run.set("stage", "queued");
        run.set("conductor", Value::Null);
        run.set("activeSince", Value::Null);
        run.delete("execution");
    })
    .await?;
    work.runner.open();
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

/// Registers the repository of the work's project again as the project `id`.
async fn register_again(work: &Work, id: &str, edit: impl FnOnce(&mut Object)) {
    let mut project = work.record::<Project>(&work.run().await.project_id).await.object().clone();
    project.set("id", id).set("projectId", id).set("revision", 0);
    edit(project.object_mut("connection").expect("the project's repository"));
    work.put::<Project>(project, 0.0).await;
}

/// A repository registered again, here under another name of it, gives its changes no second writer.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_waits_while_another_project_of_its_repository_writes_the_same_logical_change() {
    let in_another_project = |run: &mut Object| {
        run.set("projectId", "another-project");
    };
    for (is_same_repository, status) in [(true, RunStatus::Queued), (false, RunStatus::Completed)] {
        let Some(work) = queued_change(in_another_project).await else { return };
        let connect = |connection: &mut Object| {
            connection.set("repository", "example/renamed");
            if !is_same_repository {
                connection.set("repositoryId", "another-repository");
            }
        };
        register_again(&work, "another-project", connect).await;
        assert_eq!(work.pass().await.status, status, "the same repository: {is_same_repository}");
    }
}

/// Claims all it is asked about, the first once the other pass has chosen its own first too.
struct AtOnce(Option<Arc<Barrier>>);

#[async_trait]
impl ClaimPicks for AtOnce {
    async fn pick(&mut self, _: &Ctx, _: &Run) -> Result<ClaimPick> {
        if let Some(chosen) = self.0.take() {
            chosen.wait().await;
        }
        Ok(ClaimPick::Claim)
    }
}

/// Each change is of another project, so only the installation's limit keeps one from starting.
#[tokio::test(flavor = "multi_thread")]
async fn two_passes_at_once_start_no_more_than_fits_and_each_run_under_one_conductor() {
    // One change works already, and three wait.
    for (limit, expected) in [(2, 1), (3, 2), (10, 3)] {
        let mut call = CHANGE.clone();
        call.case.concurrency = limit;
        let working = |run: &mut Object| {
            of_another_change(run);
            run.set("projectId", "other-project");
        };
        let Some(work) = queued_change_of(&call, working).await else { return };
        register_again(&work, "other-project", |_| ()).await;
        for id in ["second-change", "third-change"] {
            let mut queued = work.stored().await.object().clone();
            let limits = queued.object("profile").expect("the run's profile").member("limits").clone();
            queued.set("id", id).set("projectId", id).set("logicalKey", id).set("revision", 0);
            register_again(&work, id, |_| ()).await;
            queued.set("budget", obj! { "id" => id, "limits" => limits });
            work.put::<Run>(queued, 0.0).await;
        }
        let (other, conductors, ctx) = (work.another_service(), StartedConductors::default(), &work.world.ctx);
        let chosen = Arc::new(Barrier::new(2));
        let mut picks = [AtOnce(Some(chosen.clone())), AtOnce(Some(chosen))];
        let [first, second] = &mut picks;
        let passes = async {
            join!(work.runs.dispatch(ctx, &conductors, Some(first)), other.dispatch(ctx, &conductors, Some(second)))
        };
        let passes = timeout(Duration::from_secs(30), passes).await.expect("both passes choose a change");
        passes.0.unwrap();
        passes.1.unwrap();

        let all = records::listed::<Run>(ctx, &*work.world.store, None).await.unwrap();
        let claimed = all.iter().map(|run| &run.value);
        let claimed = claimed.filter(|run| run.status == RunStatus::Running && run.id != "other-change");
        let mut claimed: Vec<String> =
            claimed.map(|run| run.conductor.get().expect("its conductor").id.clone()).collect();
        let mut started = conductors.started();
        claimed.sort();
        started.sort();
        assert_eq!(claimed.len(), expected, "a limit of {limit}");
        assert_eq!(started, claimed, "a limit of {limit}");
    }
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
