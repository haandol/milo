//! The metrics, spans, agent traces and alarm metrics of canonical state transitions.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base::Result;
use cstore::{Operation, Project, Pull, Run, RunKind, RunStatus, WorkRequest};
use ctx::Ctx;
use domain::{recorded_checks_passed, run_ended};
use futures::FutureExt;
use jsjson::obj;
use observability_domain::{ModelCallRound, TraceSubject, agent_trace, alarm_gauges, canary_failing, traced_kind};
use platform::{Context, DAILY_TOKEN_WINDOW_MS, StateStore, hash};
use records::{Entry, listed};
use rules::budget::window_tokens;
use rules::telemetry::{AlarmMetric, Metric, run_root_span_id, run_trace_id};
use telemetry::{AgentSpan, Attributes, Batch, Kind, Point, Span, SpanKind};

use crate::counts::FactoryCounts;

/// How long after a project's gauges were queued they are queued again: about a minute, as each scheduled dispatcher pass
/// does. A pass that starts up to five seconds less than a minute after the one before, as invocation latency varies,
/// still queues them.
const SNAPSHOT_INTERVAL_MS: i64 = 55_000;

/// How long an invocation waits for its queued telemetry to be sent before it returns. An export that takes longer goes on
/// without being waited for, and what it has not sent when the invocation ends is lost.
pub const TELEMETRY_WAIT: Duration = Duration::from_secs(2);

const PROJECT: &str = "milo.project.id";
const RUN_KIND: &str = "milo.run.kind";
const OUTCOME: &str = "milo.outcome";
const TIER: &str = "milo.tier";

/// The metrics and spans of canonical state transitions. Attributes are fixed identifiers and words of closed sets only;
/// emission is queued without waiting and never affects the work it describes.
pub struct FactoryTelemetry {
    pub(crate) context: Arc<Context>,
    /// When each project's gauges were last queued.
    snapshots: Mutex<HashMap<String, i64>>,
}

/// What the write, step or claim that saw a run stop knows of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RunStop {
    /// When the execution segment that stopped with it began; None when the run ended without executing again.
    pub started: Option<f64>,
    /// How many rounds the run had recorded before.
    pub earlier_rounds: usize,
    /// False for a step whose run was requeued meanwhile, or that detached from a later round: it reports only the run's
    /// first round, and the step or claim that observes the end reports the rest.
    pub ended: bool,
    /// This record is the write that ended the run. A later write that records the same end again passes false, so each
    /// end counts once and a resumed run that ends again counts again.
    pub first_end: bool,
}

impl RunStop {
    /// The end of a run by a write no execution stopped at, such as the one recording the publication it waited for.
    pub fn settled(run: &Run) -> RunStop {
        RunStop { started: None, earlier_rounds: run.attempts.len(), ended: true, first_end: true }
    }
}

impl FactoryTelemetry {
    pub fn new(context: Arc<Context>) -> FactoryTelemetry {
        FactoryTelemetry { context, snapshots: Mutex::default() }
    }

    /// Queues a batch. A port that panics loses only the data: the transition it describes is already recorded.
    fn emit(&self, batch: Batch) {
        let _ = catch_unwind(AssertUnwindSafe(|| self.context.telemetry.emit(batch)));
    }

    /// Sends one span for each execution segment of a run, all in the run's trace under its root span, and one count for
    /// each end it reached.
    ///
    /// The write that ends the run also sends the root span, named by the run's id alone, from the run's creation to that
    /// end. A resumed run that ends again sends the same root again, to its new end, so a run's trace has one root
    /// whichever process ended it. The spans sent are counted.
    ///
    /// A code modification counts its first round exactly once, in the step that recorded it, by whether that round passed
    /// every registered check; a later step, or a resumed run, does not count it again.
    pub fn run_stopped(&self, run: &Run, stop: RunStop) {
        let at = self.context.now() as f64;
        let segment = stop.started.filter(|_| stop.ended).map(|started| segment_span(run, started, at));
        let root = (stop.ended && stop.first_end && run_ended(run.status)).then(|| root_span(run, at));
        let mut points = Vec::new();
        let spans = usize::from(segment.is_some()) + usize::from(root.is_some());
        if spans > 0 {
            points.push(count(Metric::Spans, spans, of_project(&run.project_id), at));
        }
        if root.is_some() {
            points.push(count(Metric::Finished, 1, of_run(run), at));
            self.progressed(at);
        }
        if stop.earlier_rounds == 0
            && let Some(outcome) = first_round_outcome(run)
        {
            let attributes = with(of_project(&run.project_id), OUTCOME, outcome);
            points.push(count(Metric::FirstRound, 1, attributes, at));
        }
        if let Some(segment) = segment {
            self.emit(Batch { spans: vec![segment], ..Batch::default() });
        }
        self.emit(Batch { points, spans: root.into_iter().collect(), ..Batch::default() });
    }

    /// Counts a merge Milo observed, once, by its project and the tier it was judged at.
    pub fn merged(&self, pull: &Pull) {
        let at = self.context.now() as f64;
        self.progressed(at);
        let mut attributes = of_project(&pull.project_id);
        if let Some(judgment) = pull.tier_judgment.get() {
            attributes.insert(TIER, judgment.tier.as_str().to_owned());
        }
        self.emit(Batch { points: vec![count(Metric::Merged, 1, attributes, at)], ..Batch::default() });
    }

    /// Tells the alarm on work that waits without any progress that there was some.
    fn progressed(&self, at: f64) {
        self.context.alarm_metrics.record(&[(AlarmMetric::WorkProgressed, 1.0)], at);
    }

    /// Counts the flaky CI records a read added to a pull request, by its project only: a check's name is the
    /// repository's and never becomes an attribute.
    pub fn flaky_ci(&self, pull: &Pull, added: usize) {
        let point = count(Metric::FlakyCi, added, of_project(&pull.project_id), self.context.now() as f64);
        self.emit(Batch { points: vec![point], ..Batch::default() });
    }

    /// Sends the agent trace of a run's round whose outcome is recorded: its model calls, redacted with the project's
    /// secrets. An installation that exports nothing reads no secret and builds nothing.
    pub async fn round_recorded(&self, ctx: &Ctx, run: &Run, round: &ModelCallRound) {
        self.trace(ctx, TraceSubject::run(run), round).await;
    }

    /// Sends the agent trace of a review round that a rubric validation of the policy revision ran for its cases, in that
    /// validation's own trace, with the same redaction and bounds as a run's rounds.
    pub async fn validation_round(
        &self,
        ctx: &Ctx,
        project_id: &str,
        policy_id: &str,
        revision: f64,
        example_ids: &[String],
        round: &ModelCallRound,
    ) {
        self.trace(ctx, TraceSubject::validation(project_id, policy_id, revision, example_ids), round).await;
    }

    async fn trace(&self, ctx: &Ctx, subject: TraceSubject, round: &ModelCallRound) {
        if !self.context.telemetry.enabled() || round.calls.is_empty() {
            return;
        }
        let spans = AssertUnwindSafe(self.agent_spans(ctx, &subject, round)).catch_unwind().await;
        // What could not be redacted is not sent.
        if let Ok(Ok(agent_spans)) = spans {
            self.emit(Batch { agent_spans, ..Batch::default() });
        }
    }

    async fn agent_spans(
        &self,
        ctx: &Ctx,
        subject: &TraceSubject,
        round: &ModelCallRound,
    ) -> Result<Vec<AgentSpan>> {
        let redactor = self.context.store.redactor(ctx, &subject.project_id).await?;
        let spans = agent_trace(subject, round, &|text| redactor.redact(text));
        Ok(spans.into_iter().map(exported).collect())
    }

    /// Sends what is queued, waiting at most `wait`; a failure and the rest of a slow export never reach the caller. Every
    /// invocation calls this before it returns, since nothing sends for it afterwards.
    pub async fn send(&self, wait: Duration) {
        let port = self.context.telemetry.clone();
        if !port.enabled() {
            return;
        }
        // A task of its own, which goes on when its handle is dropped: an export cut short loses what it was sending.
        let sending = tokio::spawn(async move { port.flush().await });
        let _ = tokio::time::timeout(wait, sending).await;
    }

    /// Records the installation's alarm gauges (see [`alarm_gauges`]), its tokens over the daily window with their cap,
    /// the factory canary's gauge while the canary is on (see [`canary_failing`]), and no progress of its own.
    ///
    /// Each scheduled dispatcher pass does so once: the values of every minute show that the dispatcher runs, and their
    /// absence that it stopped. A process that records no alarm metrics reads nothing.
    pub async fn alarm_snapshot(&self, ctx: &Ctx) -> Result<()> {
        let Context { store, alarm_metrics, .. } = &*self.context;
        if !alarm_metrics.enabled() {
            return Ok(());
        }
        let runs: Vec<Entry<Run>> = listed(ctx, &**store, None).await?;
        let operations: Vec<Entry<Operation>> = listed(ctx, &**store, None).await?;
        let runs = || runs.iter().map(|run| &run.value);
        let tokens = window_tokens(runs(), self.context.now() as f64, DAILY_TOKEN_WINDOW_MS as f64);
        let mut gauges = alarm_gauges(runs(), operations.iter().map(|operation| &operation.value)).to_vec();
        gauges.extend([
            (AlarmMetric::WorkProgressed, 0.0),
            (AlarmMetric::DailyTokens, tokens),
            (AlarmMetric::DailyTokenLimit, self.context.daily_token_limit),
        ]);
        // An installation without the canary has no such metric, and one that cannot be read is left out, unknown.
        if let Some(project_id) = &self.context.canary_project
            && let Ok(requests) = listed::<WorkRequest>(ctx, &**store, Some(project_id)).await
        {
            let failing = canary_failing(requests.iter().map(|request| &request.value), self.context.now());
            gauges.push((AlarmMetric::CanaryFailing, f64::from(failing)));
        }
        alarm_metrics.record(&gauges, self.context.now() as f64);
        Ok(())
    }

    /// Queues each project's gauges, the factory counts of its canonical state, about once a minute at most (see
    /// [`SNAPSHOT_INTERVAL_MS`]); [`send`](Self::send) exports them. An installation that exports nothing reads nothing.
    pub async fn snapshot(&self, ctx: &Ctx) -> Result<()> {
        if !self.context.telemetry.enabled() {
            return Ok(());
        }
        let store = &*self.context.store;
        let now = self.context.now();
        let mut projects = listed::<Project>(ctx, store, None).await?;
        projects.retain(|project| is_due(&self.queued(), &project.value.id, now));
        if projects.is_empty() {
            return Ok(());
        }
        // Every project's records are read once, as the dispatcher tick this runs in has already read them (see
        // `Context::reading`), and each project counts its own. A failed read queues nothing, so nothing counts as queued.
        let work = AllWork::read(ctx, store).await?;
        for project in projects {
            let project_id = &project.value.id;
            if !self.take_turn(project_id, now) {
                continue;
            }
            let counts = work.counts(project_id);
            let gauge = |metric: Metric, value: usize| Point {
                name: metric.as_str().to_owned(),
                kind: Kind::Gauge,
                value: value as f64,
                attributes: of_project(project_id),
                at: now as f64,
            };
            let points = vec![
                gauge(Metric::InFlight, counts.in_flight),
                gauge(Metric::AwaitingHuman, counts.awaiting_human),
            ];
            self.emit(Batch { points, ..Batch::default() });
        }
        Ok(())
    }

    /// Whether the project's gauges are due, which then count as queued now.
    fn take_turn(&self, project_id: &str, now: i64) -> bool {
        let mut queued = self.queued();
        let is_due = is_due(&queued, project_id, now);
        if is_due {
            queued.insert(project_id.to_owned(), now);
        }
        is_due
    }

    fn queued(&self) -> MutexGuard<'_, HashMap<String, i64>> {
        self.snapshots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// When each project's gauges were last queued. A seam for replays, which start from a recorded state.
    #[doc(hidden)]
    pub fn snapshots(&self) -> &Mutex<HashMap<String, i64>> {
        &self.snapshots
    }
}

/// Whether the project's gauges, last queued as `queued` says, are due.
fn is_due(queued: &HashMap<String, i64>, project_id: &str, now: i64) -> bool {
    queued.get(project_id).is_none_or(|last| *last <= now - SNAPSHOT_INTERVAL_MS)
}

/// The work of every project.
struct AllWork {
    runs: Vec<Entry<Run>>,
    requests: Vec<Entry<WorkRequest>>,
    pulls: Vec<Entry<Pull>>,
}

impl AllWork {
    async fn read(ctx: &Ctx, store: &dyn StateStore) -> Result<AllWork> {
        Ok(AllWork {
            runs: listed(ctx, store, None).await?,
            requests: listed(ctx, store, None).await?,
            pulls: listed(ctx, store, None).await?,
        })
    }

    fn counts(&self, project_id: &str) -> FactoryCounts {
        FactoryCounts::of(
            self.runs.iter().map(|run| &run.value).filter(|run| run.project_id == project_id),
            self.requests.iter().map(|request| &request.value).filter(|request| request.project_id == project_id),
            self.pulls.iter().map(|pull| &pull.value).filter(|pull| pull.project_id == project_id),
        )
    }
}

fn count(metric: Metric, value: usize, attributes: Attributes, at: f64) -> Point {
    Point { name: metric.as_str().to_owned(), kind: Kind::Sum, value: value as f64, attributes, at }
}

fn of_project(project_id: &str) -> Attributes {
    with(Attributes::new(), PROJECT, project_id)
}

fn of_run(run: &Run) -> Attributes {
    with(with(of_project(&run.project_id), RUN_KIND, traced_kind(run)), OUTCOME, outcome(run.status))
}

fn with(mut attributes: Attributes, key: &'static str, value: &str) -> Attributes {
    attributes.insert(key, value.to_owned());
    attributes
}

/// What became of a run that stopped.
fn outcome(status: RunStatus) -> &'static str {
    match status {
        ended if run_ended(ended) => ended.as_str(),
        RunStatus::Unknown => "unknown",
        _ => "waiting",
    }
}

/// The span of the execution segment that stopped with the run at its revision.
fn segment_span(run: &Run, started: f64, at: f64) -> Span {
    let mut span_id = hash(obj! { "span" => &run.id, "revision" => run.revision });
    span_id.truncate(16);
    Span {
        trace_id: run_trace_id(&run.id),
        span_id,
        parent_span_id: Some(run_root_span_id(&run.id)),
        name: format!("milo.run.{}", traced_kind(run)),
        start: started,
        end: js::max(at, started),
        attributes: of_run(run),
        failed: !matches!(outcome(run.status), "completed" | "waiting"),
    }
}

/// The span the whole trace of a run that ended hangs from.
fn root_span(run: &Run, at: f64) -> Span {
    Span {
        trace_id: run_trace_id(&run.id),
        span_id: run_root_span_id(&run.id),
        parent_span_id: None,
        name: "milo.run".to_owned(),
        start: run.created_at,
        end: js::max(at, run.created_at),
        attributes: of_run(run),
        failed: run.status != RunStatus::Completed,
    }
}

/// Whether the first round of a code modification passed every registered check; None for a run whose first round is not
/// counted, and before that round.
fn first_round_outcome(run: &Run) -> Option<&'static str> {
    let first = run.attempts.first().filter(|_| run.kind == RunKind::Change && run.benchmark.is_none())?;
    Some(if recorded_checks_passed(&run.profile.checks, &first.checks) { "passed" } else { "failed" })
}

fn exported(span: observability_domain::AgentSpan) -> AgentSpan {
    AgentSpan {
        trace_id: span.trace_id,
        span_id: span.span_id,
        parent_span_id: span.parent_span_id,
        name: span.name,
        kind: match span.kind {
            observability_domain::SpanKind::Server => SpanKind::Server,
            observability_domain::SpanKind::Client => SpanKind::Client,
        },
        start: span.start,
        end: span.end,
        attributes: span.attributes,
        failed: span.failed,
    }
}
