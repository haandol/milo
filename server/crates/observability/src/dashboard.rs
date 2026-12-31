//! The read-only dashboard of one project.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use base::Result;
use cstore::{
    Evolution, Profile, ProfileFactoryMetrics, Project, Pull, Role, Run, RuntimeExecution, TensionMeasure,
    WorkRequest,
};
use ctx::Ctx;
use domain::{Code, ensure};
use factory::DEFAULT_METRICS;
use factory_loop_domain::{
    LoopRecords, TensionOptions, enforcement_measure, loop_settings, metric_window, tension_measure,
    token_limit_ended,
};
use jsjson::{Object, Value, obj};
use loop_records::{active_definition, ci_passed_first};
use platform::{Context, StateStore};
use records::{Entry, listed, required};

use crate::activity::activity_text;
use crate::canvas::{edges, stages};
use crate::canvas_items::{Canvas, latest_first};
use crate::counts::FactoryCounts;
use crate::execution_state::execution_state;
use crate::header_metrics::{header_metrics, is_label};

/// How many runs the dashboard lists.
const RUNS_SHOWN: usize = 20;

/// How many entries of the activity record it shows.
const ACTIVITY_SHOWN: usize = 40;

/// The read-only dashboard of one project, for its members: the workflow canvas with every request, run and pull request
/// at its current stage, the latest runs and the activity record, all from canonical state, and the five header values
/// from CloudWatch. Reading it changes no record.
pub struct Dashboard {
    context: Arc<Context>,
}

impl Dashboard {
    pub fn new(context: Arc<Context>) -> Dashboard {
        Dashboard { context }
    }

    /// The project's dashboard: its tension pairs, the canvas, the counts the gauges carry, the execution snapshot, the
    /// latest 20 runs and the latest 40 activity entries.
    pub async fn view(&self, ctx: &Ctx, actor_id: &str, project_id: &str) -> Result<Object> {
        let context = &*self.context;
        let project = context.project(ctx, actor_id, project_id, Role::Viewer).await?;
        let now = context.now() as f64;
        let store = &*context.store;
        let run_entries: Vec<Entry<Run>> = listed(ctx, store, Some(project_id)).await?;
        let request_entries: Vec<Entry<WorkRequest>> = listed(ctx, store, Some(project_id)).await?;
        let pulls: Vec<Entry<Pull>> = listed(ctx, store, Some(project_id)).await?;
        let executions: Vec<Entry<RuntimeExecution>> = listed(ctx, store, Some(project_id)).await?;
        let work = LoopRecords {
            runs: run_entries.iter().map(|run| &run.value).collect(),
            requests: request_entries.iter().map(|request| &request.value).collect(),
            pulls: pulls.iter().map(|pull| &pull.value).collect(),
        };
        let LoopRecords { runs, requests, pulls } = &work;
        let canvas = Canvas::new(
            context,
            now,
            runs.iter().copied(),
            requests.iter().copied(),
            pulls.iter().copied(),
            executions.iter().map(|execution| &execution.value),
        );
        let items = canvas.items(ctx).await?;
        let activity = activity(ctx, store, project_id).await?;
        // The same set the exported gauges count, benchmark replays included.
        let counts = FactoryCounts::of(runs.iter().copied(), requests.iter().copied(), pulls.iter().copied());
        Ok(obj! {
            "tension" => tension(ctx, store, &project, &work, now).await?,
            "project" => obj! { "id" => &project.id, "name" => &project.name },
            "generatedAt" => now,
            "stages" => stages(),
            "edges" => edges(),
            "items" => items,
            "counts" => counts.object(),
            "state" => execution_state(&run_entries, &request_entries, now),
            "runs" => latest_runs(&work),
            "activity" => activity,
        })
    }

    /// The project's execution snapshot.
    pub async fn state(&self, ctx: &Ctx, actor_id: &str, project_id: &str) -> Result<Object> {
        let context = &*self.context;
        context.project(ctx, actor_id, project_id, Role::Viewer).await?;
        let runs: Vec<Entry<Run>> = listed(ctx, &*context.store, Some(project_id)).await?;
        let requests: Vec<Entry<WorkRequest>> = listed(ctx, &*context.store, Some(project_id)).await?;
        let now = context.now() as f64;
        let mut state = obj! { "generatedAt" => now };
        state.extend(execution_state(&runs, &requests, now));
        Ok(state)
    }

    /// The five header values, each from CloudWatch and read at once; unknown with its reason when it cannot be read.
    pub async fn metrics(&self, ctx: &Ctx, actor_id: &str, project_id: &str) -> Result<Object> {
        self.context.project(ctx, actor_id, project_id, Role::Viewer).await?;
        ensure(is_label(project_id), Code::InvalidInput)?;
        let port = &*self.context.telemetry;
        let values = header_metrics(ctx, port, project_id).await;
        let console = |region| format!("https://{region}.console.aws.amazon.com/cloudwatch/home?region={region}");
        Ok(obj! {
            "source" => Value::or_null(port.enabled().then_some("cloudwatch")),
            "consoleUrl" => Value::or_null(port.region().map(console)),
            "values" => values,
        })
    }
}

/// Each loop's tension pair over its own window: the product loop's from its active profile, the factory loop's from its
/// active definition, which also pays for the factory loop's own work.
async fn tension(
    ctx: &Ctx,
    store: &dyn StateStore,
    project: &Project,
    work: &LoopRecords<'_>,
    now: f64,
) -> Result<Object> {
    let profile = required::<Profile>(ctx, store, &project.profile_id).await?.value;
    let definition = active_definition(ctx, store, project).await?.map(|definition| definition.value);
    let product = Loop::new(profile.factory.and_then(|factory| factory.metrics), now);
    let factory = Loop::new(loop_settings(definition.as_ref()).metrics, now);
    let evolutions = listed::<Evolution>(ctx, store, Some(&project.id)).await?;
    let evolutions = evolutions.iter().map(|evolution| &evolution.value);
    let enforcement = enforcement_measure(work, evolutions, &factory.window);
    Ok(obj! {
        "product" => product.measure(work, false),
        "factory" => factory.measure(work, true),
        "productDays" => product.metrics.window_days,
        "factoryDays" => factory.metrics.window_days,
        // Beside the product loop's pair: the share of its ended requests the token limit stopped.
        "productTokenLimitEnded" => Value::or_null(token_limit_ended(work, &product.window)),
        // Beside the factory loop's pair: how its activated improvements were enforced.
        "factoryEnforcement" => obj! {
            "points" => enforcement.points,
            "guidance" => enforcement.guidance,
            "guidanceShare" => Value::or_null(enforcement.guidance_share),
            "checkFailures" => enforcement.check_failures,
        },
    })
}

/// A loop's metrics with the window they are measured over.
struct Loop {
    metrics: ProfileFactoryMetrics,
    window: Range<f64>,
}

impl Loop {
    fn new(metrics: Option<ProfileFactoryMetrics>, now: f64) -> Loop {
        let metrics = metrics.unwrap_or(DEFAULT_METRICS);
        Loop { window: metric_window(Some(&metrics), now), metrics }
    }

    fn measure(&self, work: &LoopRecords<'_>, factory: bool) -> Object {
        let first_pass = |pull: &Pull, run: &Run| ci_passed_first(pull, &run.profile.required_ci);
        let options = TensionOptions { metrics: Some(&self.metrics), factory, first_pass: Some(&first_pass) };
        measure_object(&tension_measure(work, &self.window, options))
    }
}

fn measure_object(measure: &TensionMeasure) -> Object {
    obj! {
        "goal" => measure.goal.as_str(),
        "tension" => measure.tension.as_str(),
        "ended" => measure.ended,
        "completed" => measure.completed,
        "completionRate" => Value::or_null(measure.completion_rate),
        "ciFirstPass" => Value::or_null(measure.ci_first_pass),
        "tokensPerCompleted" => Value::or_null(measure.tokens_per_completed),
        "activeMsPerCompleted" => Value::or_null(measure.active_ms_per_completed),
        "roundsPerCompleted" => Value::or_null(measure.rounds_per_completed),
    }
}

/// The latest runs. Benchmark replays are no request's work and are listed by the improvement loop only.
fn latest_runs(work: &LoopRecords<'_>) -> Value {
    let titles: HashMap<&str, &str> =
        work.requests.iter().map(|request| (request.id.as_str(), request.title.as_str())).collect();
    let runs = latest_first(work.runs.iter().copied().filter(|run| run.benchmark.is_none()));
    let shown = runs.into_iter().take(RUNS_SHOWN).map(|run| {
        let title = run.request_id.as_deref().and_then(|id| titles.get(id).copied());
        obj! {
            "id" => &run.id,
            "kind" => run.kind.as_str(),
            "status" => run.status.as_str(),
            "stage" => &run.stage,
            "title" => Value::or_null(title),
            "rounds" => run.attempts.len(),
            "activeMs" => run.active_ms,
            "updatedAt" => run.updated_at,
        }
    });
    shown.collect()
}

async fn activity(ctx: &Ctx, store: &dyn StateStore, project_id: &str) -> Result<Value> {
    let history = store.recent_history(ctx, project_id, ACTIVITY_SHOWN).await?;
    let entries = history.iter().map(|entry| {
        obj! {
            "sequence" => entry.sequence,
            "at" => entry.at,
            "action" => &entry.action,
            "text" => activity_text(&entry.action).unwrap_or(&entry.action),
        }
    });
    Ok(entries.collect())
}
