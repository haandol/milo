//! What the steps and passes that advance a run send of it, and how long they wait for that.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use awsconf::Credentials;
use bytes::Bytes;
use control::{PassOptions, Status, StepLimits, dispatch_pass};
use control_testkit::{
    Dispatch, RecordingTelemetry, World, assert_holds, at, number_at, on_paused_clock, recorded, text_at,
};
use http::{Request, Response};
use httpc::Body;
use platform::Dependencies;
use ports::StepOutcome;
use telemetry::{CloudWatch, Component, Point, Resource, Source};

use crate::change::{Change, one_tick, step_event, step_within};

/// How long a slow export takes.
const SLOW_EXPORT: Duration = Duration::from_secs(4);

/// The world a recorded test's dispatcher pass of that number began in, with the installation's telemetry.
async fn world_with(test: &str, pass: usize, telemetry: Arc<dyn telemetry::Port>) -> Option<World> {
    let call = recorded().case(test).call("dispatchPass", pass);
    World::at(call, |all| Dependencies { telemetry, ..all }).await
}

/// The change in such a world.
async fn change_with(test: &str, pass: usize, telemetry: Arc<dyn telemetry::Port>) -> Option<Change> {
    let world = world_with(test, pass, telemetry).await?;
    Some(Change::over(world, recorded().case(test)).await)
}

/// The outcomes of the project's first rounds that were counted, each with nothing else.
fn first_rounds(telemetry: &RecordingTelemetry, project: &str) -> Vec<String> {
    let outcome = |point: Point| {
        let mut attributes = point.attributes;
        assert_eq!(attributes.remove("milo.project.id").as_deref(), Some(project));
        let outcome = attributes.remove("milo.outcome").expect("the outcome of a first round");
        assert!(attributes.is_empty(), "a first round also says {attributes:?}");
        outcome
    };
    telemetry.points("milo.runs.first_round").into_iter().map(outcome).collect()
}

/// What a slow export does: it takes longer than anything waits for it.
fn export_slowly(telemetry: &RecordingTelemetry) {
    telemetry.flushed.wait(|()| async {
        tokio::time::sleep(SLOW_EXPORT).await;
        Ok(())
    });
}

#[test]
fn the_step_that_observes_the_end_of_a_run_sends_it_before_it_returns() {
    on_paused_clock(async || {
        let sent: Arc<Mutex<Vec<String>>> = Arc::default();
        let requests = sent.clone();
        let endpoint = move |request: Request<Bytes>| {
            requests.lock().unwrap().push(request.uri().path().to_owned());
            async { Ok(Response::new(Body::from("{}"))) }
        };
        let options = telemetry::Options { client: Arc::new(endpoint), ..telemetry::Options::default() };
        let credentials = Credentials::new("AKIDEXAMPLE", "example-secret", None, None, "test");
        let source = Source { namespace: "milo".to_owned(), environment: "production".to_owned() };
        let resource = Resource { source, component: Component::ConductorStep };
        let cloudwatch = Arc::new(CloudWatch::new("ap-northeast-1", credentials, resource, options));
        let test = "sends the end of a run from the conductor step that observed it";
        let Some(change) = change_with(test, 0, cloudwatch).await else { return };
        let conductor = change.claimed().await;
        sent.lock().unwrap().clear();
        let answer = change.step(&step_event(&change.run, &conductor, 0)).await;
        assert_eq!(answer.unwrap().outcome, StepOutcome::End);
        let sent = sent.lock().unwrap().clone();
        for path in ["/v1/metrics", "/v1/traces"] {
            assert!(sent.iter().any(|sent| sent == path), "nothing went to {path}, only to {sent:?}");
        }
        assert_holds(&change.record().await, &[("status", "completed".into())]);
    });
}

#[test]
fn a_step_answers_the_same_within_its_wait_when_the_export_hangs_or_fails() {
    on_paused_clock(async || {
        for (pass, fails) in [(0, false), (1, true)] {
            let telemetry = Arc::new(RecordingTelemetry::new());
            let test = "answers the same and waits a bounded time when the export fails or hangs";
            let Some(change) = change_with(test, pass, telemetry.clone()).await else { return };
            let conductor = change.claimed().await;
            if fails {
                telemetry.flushed.set(|()| panic!("throttled: arn:aws:iam::123456789012:role/milo"));
            } else {
                export_slowly(&telemetry);
            }
            let (began, flushed) = (change.clock.now(), telemetry.flushes());
            let limits = StepLimits { telemetry_wait: Duration::from_millis(200), ..StepLimits::default() };
            let answer = step_within(&change, &step_event(&change.run, &conductor, 0), limits).await;
            assert_eq!(answer.expect("the step's own answer").outcome, StepOutcome::End);
            let took = change.clock.now() - began;
            assert!(took <= 200, "the step took {took} ms");
            assert_eq!(telemetry.flushes(), flushed + 1);
            assert_holds(&change.record().await, &[("status", "completed".into())]);
        }
    });
}

#[test]
fn the_first_round_of_a_change_whose_rounds_fall_in_different_steps_counts_once_as_failed() {
    on_paused_clock(async || {
        let telemetry = Arc::new(RecordingTelemetry::new());
        let test = "counts the first round of a two-round change once, as failed";
        let Some(change) = change_with(test, 0, telemetry.clone()).await else { return };
        // The first build fails its checks. The second waits, so the first step ends while it runs.
        change.answer_work_of(change.case);
        let runner = change.runner.clone();
        change.runner.performed.watch(move |work| {
            if work.phase() == "build" && runner.builds().len() == 1 {
                runner.hold();
            }
        });
        let conductor = change.claimed().await;
        let claimed = change.record().await;
        let project = text_at(&claimed, "projectId");
        let attempts = async || at(&change.record().await, "attempts").as_array().map_or(0, <[_]>::len);

        let answer = change.step(&step_event(&change.run, &conductor, 0)).await;
        assert_eq!(answer.unwrap().outcome, StepOutcome::Continue);
        assert_eq!(attempts().await, 1);
        // The step that recorded the round counts it, although it left the second one running.
        assert_eq!(first_rounds(&telemetry, &project), ["failed"]);

        change.runner.release();
        let answer = change.step(&step_event(&change.run, &conductor, 1)).await;
        assert_eq!(answer.unwrap().outcome, StepOutcome::End);
        assert_holds(&change.record().await, &[("status", "completed".into())]);
        assert_eq!(attempts().await, 2);
        assert_eq!(first_rounds(&telemetry, &project), ["failed"]);
        // The span of the execution begins with the claim, not with the last step, and the run's root covers it.
        let [span] = &*telemetry.spans("milo.run.change") else { panic!("one span of the change") };
        assert_eq!(span.start as i64, number_at(&claimed, "activeSince"));
        let is_of_the_change = |kind: Option<&String>| kind.is_some_and(|kind| kind == "change");
        let mut roots = telemetry.spans("milo.run");
        roots.retain(|root| is_of_the_change(root.attributes.get("milo.run.kind")));
        let [root] = &*roots else { panic!("one root: {roots:?}") };
        assert_eq!(span.parent_span_id.as_ref(), Some(&root.span_id));
        assert!(root.start <= span.start && root.end >= span.end, "{root:?} does not cover {span:?}");
        let mut ends = telemetry.points("milo.runs.finished");
        ends.retain(|end| is_of_the_change(end.attributes.get("milo.run.kind")));
        assert_eq!(ends.len(), 1);
    });
}

#[test]
fn a_first_round_that_ends_in_the_step_that_recorded_it_counts_once() {
    on_paused_clock(async || {
        let telemetry = Arc::new(RecordingTelemetry::new());
        let test = "counts a first round once when it ends in the step that recorded it";
        let Some(change) = change_with(test, 0, telemetry.clone()).await else { return };
        let conductor = change.claimed().await;
        change.step(&step_event(&change.run, &conductor, 0)).await.expect("a step that ends");
        let project = text_at(&change.record().await, "projectId");
        assert_eq!(first_rounds(&telemetry, &project), ["passed"]);
    });
}

#[test]
fn a_pass_sends_what_it_queued_and_waits_for_a_slow_export_no_longer_than_its_wait() {
    on_paused_clock(async || {
        let test = "sends what the pass queued and ends within its short telemetry wait when the export is slow";
        let passed = async |pass, is_slow, telemetry_wait| {
            let telemetry = Arc::new(RecordingTelemetry::new());
            let world = Dispatch::over(world_with(test, pass, telemetry.clone()).await?, recorded().case(test));
            if is_slow {
                export_slowly(&telemetry);
            }
            let began = world.clock.now();
            let options = PassOptions { budget_ms: 3_000, telemetry_wait, ..one_tick() };
            let status = dispatch_pass(&world.ctx, &world.application(), world.conductors.clone(), options).await;
            assert_eq!(status.unwrap(), Status::Dispatched);
            assert!(telemetry.flushes() > 0, "the pass sent nothing");
            Some(world.clock.now() - began)
        };
        let usual = PassOptions::default().telemetry_wait;
        let Some(fast) = passed(0, false, usual).await else { return };
        for wait in [Duration::from_millis(300), usual] {
            assert!(wait < SLOW_EXPORT);
            let Some(slow) = passed(1, true, wait).await else { return };
            assert!(slow <= fast + wait.as_millis() as i64, "a pass took {slow} ms, and {fast} without the wait");
        }
    });
}
