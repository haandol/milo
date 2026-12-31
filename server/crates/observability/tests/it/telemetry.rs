//! What the factory telemetry sends about runs, merges and rounds, and how long an invocation waits for it.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

use async_trait::async_trait;
use cruntime::ModelCall;
use cstore::{
    CiCheckStatus, Pull, PullCiFlaky, PullMergeState, RemotePull, RemotePullState, Run, RunKind, RunStatus,
};
use ctx::Ctx;
use futures::future::{BoxFuture, pending};
use observability::{FactoryTelemetry, RunStop, TELEMETRY_WAIT};
use observability_domain::validation_trace_id;
use ports::ModelCallRound;
use replaytest::Time;
use rules::telemetry::{Metric, run_root_span_id, run_trace_id};
use telemetry::{Attributes, Batch, Kind, Port, Span, Value};
use tokio::time::{Instant, sleep};

use crate::support::{Kept, context};

/// A span as its trace's tree has it.
struct Node {
    trace_id: String,
    parent: Option<String>,
    name: String,
}

/// Every span the port was given, by its id: one that was sent twice is one span of its trace.
fn nodes(port: &Kept) -> BTreeMap<String, Node> {
    let mut nodes = BTreeMap::new();
    for batch in port.batches() {
        let spans =
            batch.spans.into_iter().map(|span| (span.span_id, span.trace_id, span.parent_span_id, span.name));
        let agents = batch.agent_spans.into_iter();
        let agents = agents.map(|span| (span.span_id, span.trace_id, span.parent_span_id, span.name));
        for (id, trace_id, parent, name) in spans.chain(agents) {
            nodes.insert(id, Node { trace_id, parent, name });
        }
    }
    nodes
}

fn roots(nodes: &BTreeMap<String, Node>) -> Vec<&str> {
    nodes.iter().filter(|(_, node)| node.parent.is_none()).map(|(id, _)| id.as_str()).collect()
}

/// Checks that every span is of the trace and hangs, through its parents, under the root.
fn assert_all_reach(nodes: &BTreeMap<String, Node>, trace_id: &str, root: &str) {
    for (id, node) in nodes {
        assert_eq!(node.trace_id, trace_id, "{}", node.name);
        let (mut at, mut seen) = (id.as_str(), HashSet::new());
        while at != root {
            assert!(seen.insert(at), "{} is below itself", node.name);
            let parent = nodes.get(at).and_then(|node| node.parent.as_deref());
            at = parent.unwrap_or_else(|| panic!("{} does not reach the root: its chain stops at {at}", node.name));
        }
    }
}

fn spans(port: &Kept) -> Vec<Span> {
    port.batches().into_iter().flat_map(|batch| batch.spans).collect()
}

/// How many spans the points say were exported.
fn exported(port: &Kept) -> f64 {
    let points = port.batches().into_iter().flat_map(|batch| batch.points);
    points.filter(|point| point.name == Metric::Spans.as_str()).map(|point| point.value).sum()
}

fn run(id: &str, kind: RunKind, status: RunStatus, created_at: f64) -> Run {
    Run { id: id.to_owned(), project_id: "project-1".to_owned(), created_at, ..Run::new(kind, status) }
}

/// A round of two model calls.
fn round(work_id: &str, at: i64) -> ModelCallRound {
    let call = |started_at| ModelCall {
        model: "model-1".to_owned(),
        started_at,
        duration_ms: 100,
        input_tokens: Some(10),
        output_tokens: Some(10),
        ..ModelCall::default()
    };
    ModelCallRound {
        work_id: work_id.to_owned(),
        model: None,
        calls: vec![call(at), call(at + 200)],
        interrupted: false,
    }
}

#[tokio::test]
async fn a_runs_trace_has_one_root_that_every_span_reaches() {
    let ctx = &Ctx::background();
    let (port, time) = (Arc::new(Kept::default()), Time::new(1_000));
    // Two processes, each following one segment of the run.
    let [first, second] = [(); 2].map(|()| FactoryTelemetry::new(context(port.clone(), &time)));
    let mut run = Run { revision: 4.0, ..run("run-1", RunKind::Change, RunStatus::AwaitingExternal, 500.0) };
    let (trace_id, root) = (run_trace_id(&run.id), run_root_span_id(&run.id));
    assert_eq!(root, "e1413d30639fdc6b", "a run's root depends on neither the process nor the release");

    // The run waits for an external result after its first round.
    first.round_recorded(ctx, &run, &round("work-1", 1_100)).await;
    time.set(1_500);
    first.run_stopped(&run, RunStop { started: Some(900.0), earlier_rounds: 0, ended: true, first_end: false });
    assert_eq!(roots(&nodes(&port)), [] as [&str; 0], "before the run ended");

    (run.status, run.revision) = (RunStatus::Completed, 5.0);
    second.round_recorded(ctx, &run, &round("work-2", 2_100)).await;
    time.set(3_000);
    second.run_stopped(&run, RunStop { started: Some(2_000.0), earlier_rounds: 1, ended: true, first_end: true });
    assert_eq!(roots(&nodes(&port)), [&root]);
    assert_all_reach(&nodes(&port), &trace_id, &root);
    // Two segments and the root; two rounds of two calls each.
    let agent_spans: usize = port.batches().iter().map(|batch| batch.agent_spans.len()).sum();
    assert_eq!((spans(&port).len(), agent_spans, exported(&port)), (3, 6, 3.0));
    let attributes = [("milo.project.id", "project-1"), ("milo.run.kind", "change"), ("milo.outcome", "completed")];
    let ended = Span {
        trace_id: trace_id.clone(),
        span_id: root.clone(),
        parent_span_id: None,
        name: "milo.run".to_owned(),
        start: 500.0,
        end: 3_000.0,
        attributes: attributes.map(|(key, value)| (key, value.to_owned())).into(),
        failed: false,
    };
    assert_eq!(spans(&port).last(), Some(&ended));

    // Resumed, it ends again: the same root, to its new end.
    (run.status, run.revision) = (RunStatus::Failed, 8.0);
    first.round_recorded(ctx, &run, &round("work-3", 4_100)).await;
    time.set(5_000);
    first.run_stopped(&run, RunStop { started: Some(4_000.0), earlier_rounds: 2, ended: true, first_end: true });
    assert_eq!(roots(&nodes(&port)), [&root]);
    assert_all_reach(&nodes(&port), &trace_id, &root);
    let mut again = Span { end: 5_000.0, failed: true, ..ended };
    again.attributes.insert("milo.outcome", "failed".to_owned());
    assert_eq!(spans(&port).last(), Some(&again));
}

#[test]
fn an_end_no_execution_stopped_at_sends_the_root_once() {
    let port = Arc::new(Kept::default());
    let telemetry = FactoryTelemetry::new(context(port.clone(), &Time::new(2_000)));
    let run = run("run-2", RunKind::Analysis, RunStatus::Cancelled, 700.0);
    telemetry.run_stopped(&run, RunStop::settled(&run));
    // A later write records the same end again.
    telemetry.run_stopped(&run, RunStop { first_end: false, ..RunStop::settled(&run) });
    let spans = spans(&port);
    assert_eq!((spans.len(), exported(&port)), (1, 1.0));
    let root = &spans[0];
    assert_eq!((&*root.span_id, &root.parent_span_id), (&*run_root_span_id("run-2"), &None));
    assert_eq!((root.start, root.end, root.failed), (700.0, 2_000.0, true));
    assert_eq!(root.attributes["milo.outcome"], "cancelled");
}

#[tokio::test]
async fn a_validations_rounds_have_no_run_root() {
    let port = Arc::new(Kept::default());
    let telemetry = FactoryTelemetry::new(context(port.clone(), &Time::new(1_000)));
    let cases = ["case-a".to_owned()];
    let round = round("work-1", 100);
    telemetry.validation_round(&Ctx::background(), "project-1", "policy-1", 3.0, &cases, &round).await;
    let nodes = nodes(&port);
    let [root] = roots(&nodes)[..] else { panic!("the validation has not one root") };
    assert_eq!(nodes[root].name, "invoke_agent milo-rubric_validation");
    assert_all_reach(&nodes, &validation_trace_id("policy-1", 3.0, &cases), root);
}

#[test]
fn flaky_ci_is_counted_by_its_project_only() {
    let port = Arc::new(Kept::default());
    let flaky = PullCiFlaky {
        name: "secret-suite".to_owned(),
        head_sha: "head-1".to_owned(),
        at: 1_000.0,
        ..PullCiFlaky::new(CiCheckStatus::Failed, CiCheckStatus::Passed)
    };
    let pull = Pull {
        project_id: "project-1".to_owned(),
        ci_flaky: Some(vec![flaky]),
        ..Pull::new(PullMergeState::Blocked, RemotePull::new(RemotePullState::Open))
    };
    FactoryTelemetry::new(context(port.clone(), &Time::new(1_000))).flaky_ci(&pull, 2);
    let [Batch { points, .. }] = &port.batches()[..] else { panic!("not one batch") };
    let [point] = &points[..] else { panic!("not one point") };
    assert_eq!((&*point.name, point.kind, point.value, point.at), ("milo.ci.flaky", Kind::Sum, 2.0, 1_000.0));
    assert_eq!(point.attributes, Attributes::from([("milo.project.id", "project-1".to_owned())]));
}

/// A port whose export is what the test says.
struct Exporting {
    enabled: bool,
    export: fn() -> BoxFuture<'static, ()>,
    flushes: AtomicUsize,
    is_sent: Arc<AtomicBool>,
}

impl Exporting {
    fn new(enabled: bool, export: fn() -> BoxFuture<'static, ()>) -> Arc<Exporting> {
        Arc::new(Exporting { enabled, export, flushes: AtomicUsize::default(), is_sent: Arc::default() })
    }
}

#[async_trait]
impl Port for Exporting {
    fn enabled(&self) -> bool {
        self.enabled
    }

    fn region(&self) -> Option<&str> {
        None
    }

    fn emit(&self, _: Batch) {}

    async fn flush(&self) {
        self.flushes.fetch_add(1, SeqCst);
        (self.export)().await;
        self.is_sent.store(true, SeqCst);
    }

    async fn query(&self, _: &Ctx, _: &str) -> Value {
        Value::Unknown("fixture".to_owned())
    }
}

/// How long a send that may wait `wait` takes.
async fn sent(port: &Arc<Exporting>, wait: Duration) -> Duration {
    let started = Instant::now();
    FactoryTelemetry::new(context(port.clone(), &Time::new(0))).send(wait).await;
    started.elapsed()
}

#[tokio::test(start_paused = true)]
async fn an_export_is_waited_for_until_it_ends_and_no_longer_than_the_wait() {
    let fast = Exporting::new(true, || Box::pin(sleep(Duration::from_millis(20))));
    assert_eq!(sent(&fast, TELEMETRY_WAIT).await, Duration::from_millis(20));
    assert!(fast.is_sent.load(SeqCst));

    let hanging = Exporting::new(true, || Box::pin(pending()));
    assert_eq!(sent(&hanging, Duration::from_millis(200)).await, Duration::from_millis(200));
    assert_eq!(hanging.flushes.load(SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn an_export_that_takes_longer_goes_on_without_being_waited_for() {
    let slow = Exporting::new(true, || Box::pin(sleep(Duration::from_secs(4))));
    assert_eq!(sent(&slow, TELEMETRY_WAIT).await, TELEMETRY_WAIT, "less than such an export takes");
    assert!(!slow.is_sent.load(SeqCst));
    sleep(Duration::from_secs(4)).await;
    assert!(slow.is_sent.load(SeqCst), "the export was cut short");
}

#[tokio::test(start_paused = true)]
async fn an_installation_that_exports_nothing_sends_nothing() {
    let disabled = Exporting::new(false, || Box::pin(pending()));
    assert_eq!(sent(&disabled, TELEMETRY_WAIT).await, Duration::ZERO);
    assert_eq!(disabled.flushes.load(SeqCst), 0);
}
