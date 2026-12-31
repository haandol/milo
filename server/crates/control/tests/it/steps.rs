//! One step of a conductor, over runs that answer what a test says.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::{Result, err};
use control::{
    ControlTelemetry, HANDOVER_STEPS, MalformedEvent, StepAnswer, StepLimits, StepRuns, answered, conductor_step,
};
use control_testkit::{FakeConductors, Lines, TestClock};
use ctx::Ctx;
use lambda::Failure;
use ports::{ConductorPort, StepOutcome};

const PROVIDER_FAILURE: &str = "User: arn:aws:sts::123456789012:assumed-role/milo-worker/step is not authorized to \
                                perform: bedrock-agentcore:InvokeAgentRuntime";

/// Runs whose step ends as given, or fails as a provider did, and whose handover happens or not. They note what they are
/// asked for.
struct Steps {
    outcome: Option<StepOutcome>,
    hands_over: bool,
    asked: Mutex<Vec<String>>,
}

impl Steps {
    fn ask(&self, what: String) {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).push(what);
    }
}

#[async_trait]
impl StepRuns for Steps {
    async fn advance(&self, _: &Ctx, run_id: &str, conductor: &str, slice_ms: i64) -> Result<StepOutcome> {
        self.ask(format!("advance {run_id} {conductor} {slice_ms}"));
        self.outcome.ok_or_else(|| err!("{PROVIDER_FAILURE}"))
    }

    async fn handover(&self, _: &Ctx, run_id: &str, conductor: &str, _: &dyn ConductorPort) -> Result<bool> {
        self.ask(format!("handover {run_id} {conductor}"));
        Ok(self.hands_over)
    }
}

/// Counts how often it is sent.
#[derive(Default)]
struct Sends(Mutex<usize>);

#[async_trait]
impl ControlTelemetry for Sends {
    async fn snapshot(&self, _: &Ctx) -> Result<()> {
        unreachable!("a step publishes no gauges")
    }

    async fn alarm_snapshot(&self, _: &Ctx) -> Result<()> {
        unreachable!("a step publishes no gauges")
    }

    async fn send(&self, _: Duration) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
    }
}

/// Takes the step and answers it, what the runs were asked for, and how often the telemetry was sent.
async fn step(
    event: &str,
    outcome: Option<StepOutcome>,
    hands_over: bool,
) -> (Result<StepAnswer>, Vec<String>, usize) {
    let (runs, telemetry) = (Steps { outcome, hands_over, asked: Mutex::default() }, Sends::default());
    let conductors = FakeConductors::new(TestClock::starting_at(0));
    let limits = StepLimits { slice_ms: 50, telemetry_wait: Duration::ZERO };
    let answer = conductor_step(&Ctx::background(), &runs, &telemetry, &conductors, event.as_bytes(), limits).await;
    (answer, runs.asked.into_inner().unwrap(), telemetry.0.into_inner().unwrap())
}

#[tokio::test]
async fn hands_its_run_over_only_at_its_limit_while_the_work_goes_on() {
    use StepOutcome::{Continue, End, Wait};
    let (advance, handover) = ("advance run-1 c-1 50", "handover run-1 c-1");
    for (steps_taken, outcome, hands_over, asked, answered) in [
        (0, Continue, true, &[advance][..], Continue),
        (HANDOVER_STEPS - 2, Continue, true, &[advance], Continue),
        (HANDOVER_STEPS - 1, Continue, true, &[advance, handover], End),
        (HANDOVER_STEPS - 1, Continue, false, &[advance, handover], Continue),
        (HANDOVER_STEPS, Wait { until: 1_795_677_360_000 }, true, &[advance, handover], End),
        (HANDOVER_STEPS, End, true, &[advance], End),
    ] {
        let event = format!(r#"{{"runId":"run-1","conductor":"c-1","loop":{steps_taken}}}"#);
        let (answer, calls, sends) = step(&event, Some(outcome), hands_over).await;
        let next = StepAnswer {
            run_id: "run-1".to_owned(),
            conductor: "c-1".to_owned(),
            steps_taken: steps_taken + 1,
            outcome: answered,
        };
        assert_eq!(answer.unwrap(), next, "{steps_taken} {outcome:?}");
        assert_eq!((calls, sends), (asked.iter().map(|call| (*call).to_owned()).collect(), 1), "{event}");
    }
}

#[tokio::test]
async fn refuses_a_malformed_event_before_anything_runs() {
    let (answer, calls, sends) = step(r#"{"runId":""}"#, Some(StepOutcome::Continue), true).await;
    assert!(answer.unwrap_err().is(&MalformedEvent));
    assert_eq!((calls.len(), sends), (0, 0));
}

#[tokio::test]
async fn a_step_that_fails_sends_its_telemetry_and_reports_the_category_of_its_failure_only() {
    let lines = Lines::new();
    let event = r#"{"runId":"run-1","conductor":"conductor-1"}"#;
    let (answer, calls, sends) = step(event, None, true).await;
    assert_eq!((calls.len(), sends), (1, 1));
    let answer = answered("advance", &lines.log(), async { answer.map(|answer| answer.to_json()) }).await;
    assert_eq!(answer.unwrap_err(), Failure::new("ControlStepFailure", "internal_error"));
    let logged = lines.take();
    let [line] = &*logged else { panic!("one line: {logged:?}") };
    assert_eq!(line.text("code"), "internal_error");
    assert!(!line.to_json().to_string().contains("arn:aws"), "{line:?}");
}

#[test]
fn the_answer_is_what_the_state_machine_reads() {
    let answer = |steps_taken, outcome| {
        let (run_id, conductor) = ("run-1".to_owned(), "conductor-1".to_owned());
        StepAnswer { run_id, conductor, steps_taken, outcome }.to_json()
    };
    assert_eq!(
        answer(2, StepOutcome::Wait { until: 1_795_677_360_123 }),
        r#"{"runId":"run-1","conductor":"conductor-1","loop":2,"next":"wait","until":"2026-11-26T07:16:00.123Z"}"#
    );
    assert_eq!(
        answer(1, StepOutcome::Continue),
        r#"{"runId":"run-1","conductor":"conductor-1","loop":1,"next":"continue","until":null}"#
    );
    assert_eq!(
        answer(3, StepOutcome::End),
        r#"{"runId":"run-1","conductor":"conductor-1","loop":3,"next":"end","until":null}"#
    );
}
