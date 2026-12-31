//! An execution that no step follows any more, whose output waits in its job object: the runner of a deployment sweeps it in
//! a scheduled pass, and its round is traced there.

use std::sync::Arc;

use artifacts::Prepared;
use async_trait::async_trait;
use base::Result;
use bytes::Bytes;
use control::{PassOptions, Status};
use control_testkit::{RecordingTelemetry, World, assert_holds, on_paused_clock, recorded};
use cruntime::{CODEX_VERSION, RuntimeControl};
use ctx::Ctx;
use domain::{Code, fail};
use futures::FutureExt;
use jsjson::{Object, Value, arr, obj};
use platform::Dependencies;
use ports::Runner;
use rules::telemetry::run_trace_id;
use runtime_client::{AgentCoreRunner, JobArtifacts, Reply, RunnerOptions, Target, Transport};
use store::Kind;
use telemetry::AgentSpan;

/// The job object of one execution's output.
struct Output {
    key: String,
    body: Bytes,
}

#[async_trait]
impl JobArtifacts for Output {
    async fn prepare(&self, _: &Ctx, _: &str, _: Bytes) -> Result<Prepared> {
        fail(Code::ToolUnavailable)
    }

    async fn result(&self, _: &Ctx, key: &str) -> Result<Option<Bytes>> {
        Ok((key == self.key).then(|| self.body.clone()))
    }
}

/// A runtime that knows no execution.
struct Forgetful(Target);

#[async_trait]
impl Transport for Forgetful {
    fn target(&self) -> &Target {
        &self.0
    }

    async fn invoke(&self, _: &Ctx, _: &str, _: &RuntimeControl) -> Result<Reply> {
        fail(Code::NotFound)
    }

    async fn stop(&self, _: &Ctx, _: &str, _: Option<&str>) -> Result<()> {
        Ok(())
    }
}

/// The two model calls of a round as the gateway reports them: the kinds and lengths of what the model and the tool said.
fn model_calls() -> Value {
    let said = |role: &str, part: Object| obj! { "role" => role, "parts" => arr![part] };
    let text = |length: i64| obj! { "type" => "text", "length" => length };
    let tool_call = obj! { "type" => "tool_call", "id" => "call-1", "name" => "shell", "length" => 35 };
    let tool_answer =
        obj! { "type" => "tool_call_response", "id" => "call-1", "length" => 10_028, "exitCode" => 0 };
    let first = obj! {
        "model" => "fixture-only",
        "startedAt" => 1_700_000_000_000_i64,
        "durationMs" => 1_200,
        "inputTokens" => 900,
        "outputTokens" => 40,
        "input" => arr![said("user", text(30))],
        "output" => arr![said("assistant", text(22)), said("assistant", tool_call)],
        "failed" => false,
    };
    let second = obj! {
        "model" => "fixture-only",
        "startedAt" => 1_700_000_001_300_i64,
        "durationMs" => 800,
        "inputTokens" => 1_000,
        "outputTokens" => 30,
        "input" => arr![said("tool", tool_answer)],
        "output" => arr![said("assistant", text(46))],
        "failed" => false,
    };
    arr![first, second]
}

/// The output of an execution that ended its round well.
fn output(execution: &Object) -> Output {
    let candidate = obj! {
        "kind" => "change",
        "changes" => arr![],
        "checks" => arr![],
        "summary" => "Fixture changes",
        "scopeChanged" => false,
    };
    let result = obj! {
        "candidate" => candidate,
        "model" => "fixture-model",
        "toolVersion" => CODEX_VERSION,
        "usage" => obj! { "inputTokens" => 1, "outputTokens" => 2 },
    };
    let output = obj! {
        "version" => 1,
        "workId" => execution.text("id"),
        "inputDigest" => execution.text("inputDigest"),
        "revision" => execution.text("imageRevision"),
        "activeMs" => 80,
        "terminated" => true,
        "result" => result,
        "error" => Value::Null,
        "modelCalls" => model_calls(),
    };
    Output { key: execution.text("outputKey"), body: output.to_json().into() }
}

/// Lets the world's runner sweep as a deployment's does, over the world's records and with one execution's output.
fn sweep_as_deployed(world: &World, execution: &Object) {
    let target = Target {
        arn: execution.text("runtimeArn"),
        qualifier: execution.text("qualifier"),
        revision: execution.text("imageRevision"),
    };
    let options = RunnerOptions { now: world.clock.read(), ..RunnerOptions::new(platform::random_uuid) };
    let runner = Arc::new(AgentCoreRunner::new(
        world.store.clone(),
        Arc::new(output(execution)),
        Arc::new(Forgetful(target)),
        Arc::new(|_, _| async { Ok(()) }.boxed()),
        options,
    ));
    world.runner.swept.wait(move |sweep| {
        let runner = runner.clone();
        async move {
            let followed = sweep.followed.into_iter().collect();
            runner.sweep(&Ctx::background(), &followed, sweep.older_than_ms, sweep.collected).await
        }
    });
}

/// Fails unless the run's trace has one round of its agent, which failed, with the two model calls in it.
#[track_caller]
fn assert_traced(telemetry: &RecordingTelemetry, run: &str) {
    let mut spans: Vec<AgentSpan> = telemetry.batches().into_iter().flat_map(|batch| batch.agent_spans).collect();
    spans.retain(|span| span.trace_id == run_trace_id(run));
    let (rounds, calls): (Vec<_>, Vec<_>) =
        spans.into_iter().partition(|span| span.attributes.text("gen_ai.operation.name") == "invoke_agent");
    let [round] = &*rounds else { panic!("one round: {rounds:?}") };
    assert!(round.failed);
    assert_eq!(round.attributes.text("gen_ai.agent.name"), "milo-change");
    let [first, second] = &*calls else { panic!("two model calls: {calls:?}") };
    for call in [first, second] {
        assert_eq!(call.attributes.text("gen_ai.operation.name"), "chat");
        assert_eq!(call.parent_span_id.as_ref(), Some(&round.span_id));
    }
    // What was said shows by its kind and length, and a tool's answer by its exit code.
    let said = first.attributes.text("gen_ai.output.messages");
    assert!(said.contains(r#"{"type":"text","length":22}"#) && said.contains(r#""name":"shell""#), "{said}");
    let answered = second.attributes.text("gen_ai.input.messages");
    assert!(answered.contains(r#""exit_code":0"#), "{answered}");
}

#[test]
fn the_round_that_a_pass_sweeps_is_traced_once_in_its_runs_trace_as_failed() {
    on_paused_clock(async || {
        let case =
            recorded().case("traces the round of work a dispatcher pass sweeps, in its run's trace, as failed");
        let telemetry = Arc::new(RecordingTelemetry::new());
        let exported = telemetry.clone();
        let configured = |all| Dependencies { telemetry: exported, ..all };
        let Some(world) = World::at(case.call("dispatchPass", 0), configured).await else { return };
        world.answer_source_of(case);
        let execution = world.one(Kind::RuntimeExecutions, |_| true).await;
        sweep_as_deployed(&world, &execution);
        let run = execution.text("runId");
        for _ in 0..2 {
            let one_tick = PassOptions { budget_ms: 0, handoff_by: Some(0), ..PassOptions::default() };
            assert_eq!(world.pass(one_tick).await.expect("a pass that ends"), Status::Dispatched);
            let execution = world.one(Kind::RuntimeExecutions, |_| true).await;
            assert_holds(&execution, &[("state", "finished".into()), ("terminated", true.into())]);
            assert_eq!(world.record(Kind::Runs, &run).await.text("status"), "completed");
            assert_traced(&telemetry, &run);
        }
    });
}
