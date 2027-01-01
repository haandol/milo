//! The line of the operational log an execution's end writes.

use std::sync::{Arc, Mutex};

use base::Error;
use cstore::{RuntimeExecution, RuntimeExecutionKind, RuntimeExecutionState, WorkRequest};
use jsjson::{Value, arr, obj, to_value};
use platform::{Context, Dependencies};
use projects::DecisionApprovals;
use requests::relevant_decision_basis;
use runs::{ExecutionStep, Runs};

use crate::work::{CHANGE, Work};

/// The runs of the work in an installation that keeps its log in `lines`.
fn logging(work: &Work, lines: &Arc<Mutex<Vec<String>>>) -> Arc<Runs> {
    let (time, lines) = (work.world.time.clone(), lines.clone());
    let context = Arc::new(
        Context::new(Dependencies {
            source: Some(work.source.clone()),
            runner: Some(work.runner.clone()),
            decision_basis: Some(Arc::new(relevant_decision_basis)),
            clock: Arc::new(move || time.now()),
            operations_log: Some(Arc::new(move |entry| lines.lock().unwrap().push(entry.line()))),
            ..Dependencies::new(work.world.store.clone())
        })
        .expect("a context"),
    );
    let runs = Runs::new(context.clone(), Arc::new(DecisionApprovals::new(context)));
    runs.follow(Arc::downgrade(&work.publisher) as _);
    runs
}

/// Stores an execution of the run in the session.
async fn execute(work: &Work, project_id: &str, run_id: &str, session_id: &str, created_at: f64) {
    let execution = RuntimeExecution {
        id: format!("execution-of-{session_id}"),
        project_id: project_id.to_owned(),
        run_id: Some(run_id.to_owned()),
        session_id: session_id.to_owned(),
        created_at,
        ..RuntimeExecution::new(RuntimeExecutionKind::Perform, RuntimeExecutionState::Finished)
    };
    let execution = to_value(&execution).expect("a record").as_object().expect("a record").clone();
    work.put::<RuntimeExecution>(execution, 0.0).await;
}

/// What the provider's refusal tells of the credential it was given.
const REFUSAL: &str = "sk-live-123 is no valid key";

/// The keys find the run again, and no request text, model output, secret or raw error is on the line.
#[tokio::test(flavor = "multi_thread")]
async fn an_ended_run_is_logged_by_its_request_ticket_and_latest_session_alone() {
    for fails in [false, true] {
        let Some(work) = Work::start(&CHANGE, |_| ()).await else { return };
        let run = work.run().await;
        let request_id = run.request_id.as_deref().expect("its request");
        let request = work.record::<WorkRequest>(request_id).await;
        let ticket = obj! {
            "createdAt" => Value::Null, "identifier" => "ABC-123", "labels" => arr![], "observedAt" => 0,
            "priority" => Value::Null, "state" => Value::Null,
        };
        let revision = request.value.revision;
        work.put::<WorkRequest>(request.object().clone().with("ticket", ticket), revision).await;
        for (run_id, session_id, created_at) in
            [(&*run.id, "session-1", 1.0), (&run.id, "session-2", 2.0), ("another-run", "session-3", 3.0)]
        {
            execute(&work, &run.project_id, run_id, session_id, created_at).await;
        }
        if fails {
            work.source.refuse("snapshot", Error::msg(REFUSAL));
        }

        let lines = Arc::default();
        let runs = logging(&work, &lines);
        work.runner.open();
        runs.spawn(&run.id, ExecutionStep::default());
        runs.idle(&work.world.ctx).await.expect("the end of the work");

        let mut lines = lines.lock().unwrap().clone();
        lines.retain(|line| line.contains("run.ended"));
        let [line] = &lines[..] else { panic!("not one line: {lines:?}") };
        let entry = jsjson::parse(line.trim_end()).expect("JSON");
        for (key, value) in [
            ("projectId", &*run.project_id),
            ("requestId", request_id),
            ("runId", &run.id),
            ("sessionId", "session-2"),
            ("ticket", "ABC-123"),
            ("code", if fails { "internal_error" } else { "completed" }),
        ] {
            assert_eq!(entry.member(key), &Value::from(value), "{key}");
        }
        let results = work.runner.results();
        let output =
            results[0].member("candidate").member("summary").as_js().expect("the plan's summary").to_string();
        for private in [&*request.value.title, &request.value.body, &output, REFUSAL] {
            assert!(!line.contains(private), "{private} is on {line}");
        }
    }
}
