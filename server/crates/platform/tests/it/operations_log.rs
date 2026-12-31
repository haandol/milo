use std::sync::{Arc, Mutex};

use base::{Error, err};
use cstore::RunKind;
use domain::Code;
use jsjson::{Object, Value};
use platform::{Context, CostLog, Dependencies, LogKeys, OperationsLogEntry, Panicked};
use rules::run_cost::Prices;
use rules::telemetry::run_trace_id;

use crate::support::{Memory, cases, context, context_of, recorded};

type Logged = Arc<Mutex<Vec<OperationsLogEntry>>>;

/// A context whose log is kept, and the log.
fn logging(now: i64) -> (Context, Logged) {
    let logged = Logged::default();
    let sink = logged.clone();
    let context = context(Dependencies {
        clock: Arc::new(move || now),
        operations_log: Some(Arc::new(move |entry| sink.lock().unwrap().push(entry))),
        ..Dependencies::new(Arc::new(Memory::default()))
    });
    (context, logged)
}

#[test]
fn an_entry_keeps_only_plain_keys_and_finite_numbers() {
    let recording = recorded("typescript-context.json");
    let (context, logged) = logging(recording.member("now").as_number().unwrap() as i64);
    assert!(context.logging());
    for case in cases(&recording, "logCases") {
        let keys = case.object("keys").unwrap();
        let text = |key: &str| keys.string(key).map(|text| text.lossy().into_owned());
        // JSON has no Infinity and no NaN: a null of the recording is the number that is not finite the case logged.
        let number =
            |key: &str, not_finite: f64| keys.get(key).map(|number| number.as_number().unwrap_or(not_finite));
        let (project, request, ticket) = (text("projectId"), text("requestId"), text("ticket"));
        let (run, session, connection, code) =
            (text("runId"), text("sessionId"), text("connectionId"), text("code"));
        let keys = LogKeys {
            project_id: project.as_deref(),
            request_id: request.as_deref(),
            ticket: ticket.as_deref(),
            run_id: run.as_deref(),
            session_id: session.as_deref(),
            connection_id: connection.as_deref(),
            code: code.as_deref(),
            failures: number("failures", f64::INFINITY),
            due_at: number("dueAt", f64::NAN),
            cost: None,
        };
        context.log(&case.text("event"), keys);
    }
    let logged = logged.lock().unwrap();
    let entries: Value = logged.iter().map(OperationsLogEntry::object).collect();
    assert_eq!(entries.to_json(), recording.member("logs").to_json());
    let line = logged[0].line();
    assert!(line.starts_with(r#"{"log":"milo_operations","event":"run.dispatched","at":"#), "{line}");
    assert!(line.ends_with("}\n"), "{line}");
}

/// Every cost member is there, null where it is unset, and the paths are plain ones of the repository, bounded.
#[test]
fn a_cost_entry_keeps_only_plain_values() {
    let (context, logged) = logging(7);
    let profile = "arn:aws:bedrock:ap-northeast-1:000000000000:inference-profile/global.openai.gpt";
    let not_plain = ["../etc/passwd", "docs/adr/공백 경로.md", "docs/adr//x.md"].map(str::to_owned);
    let bound = ('a'..='l').map(|name| format!("docs/adr/bound/{name}.md"));
    let paths = ["docs/adr/a/0001-a.md".to_owned()].into_iter().chain(not_plain).chain(bound);
    let cost = CostLog {
        kind: RunKind::Change,
        model: Some(profile.to_owned()),
        input_tokens: 10.0,
        cached_input_tokens: f64::NAN,
        output_tokens: 3.0,
        active_ms: f64::INFINITY,
        prices: Prices { input_per_million: Some(2.5), runtime_per_hour: Some(f64::NAN), ..Prices::default() },
        usd: Some(0.75),
        canary: true,
        adr_paths: paths.collect(),
    };
    let keys = LogKeys { project_id: Some("project-1"), ticket: Some("ABC-1"), ..LogKeys::default() };
    context.log("run.cost", LogKeys { run_id: Some("run-1"), cost: Some(cost.clone()), ..keys });
    let unknown = CostLog {
        model: Some("model with spaces".to_owned()),
        input_tokens: -1.0,
        prices: Prices::default(),
        usd: Some(f64::INFINITY),
        canary: false,
        adr_paths: Vec::new(),
        ..cost
    };
    context.log("run.cost", LogKeys { run_id: Some("run-2"), cost: Some(unknown), ..LogKeys::default() });

    let lines: Vec<String> = logged.lock().unwrap().iter().map(OperationsLogEntry::line).collect();
    let bound = ('a'..='i').map(|name| format!(r#","docs/adr/bound/{name}.md""#)).collect::<String>();
    let trace = run_trace_id("run-1");
    let first = [
        r#"{"log":"milo_operations","event":"run.cost","at":7,"projectId":"project-1","runId":"run-1","#,
        &format!(r#""ticket":"ABC-1","kind":"change","model":"{profile}","inputTokens":10,"cachedInputTokens":0,"#),
        r#""outputTokens":3,"activeMs":0,"inputPricePerMillion":2.5,"cachedInputPricePerMillion":null,"#,
        r#""outputPricePerMillion":null,"runtimePricePerHour":null,"estimatedUsd":0.75,"canary":true,"#,
        &format!(r#""adrPaths":["docs/adr/a/0001-a.md"{bound}],"traceId":"{trace}"}}"#),
        "\n",
    ];
    assert_eq!(lines[0], first.concat());
    assert!(lines[1].contains(r#""model":null,"inputTokens":0,"#), "{}", lines[1]);
    assert!(lines[1].contains(r#""estimatedUsd":null,"canary":false,"adrPaths":[]"#), "{}", lines[1]);
}

/// The trace is the one the run's execution spans and agent traces carry, so its logs and traces find each other.
#[test]
fn a_runs_line_names_its_trace() {
    let entry = OperationsLogEntry {
        event: "run.started".to_owned(),
        at: 1,
        run_id: Some("run-1".to_owned()),
        ..OperationsLogEntry::default()
    };
    let trace = run_trace_id("run-1");
    let line =
        format!(r#"{{"log":"milo_operations","event":"run.started","at":1,"runId":"run-1","traceId":"{trace}"}}"#);
    assert_eq!(entry.line(), line + "\n");
    assert!(!entry.object().has("traceId"), "only the line carries it");
    let of_no_run = OperationsLogEntry { run_id: None, project_id: Some("project-1".to_owned()), ..entry };
    assert!(!of_no_run.line().contains("traceId"));
}

/// The entry carries the category of the failure, and never its text.
#[test]
fn an_unrecorded_failure_is_logged_by_its_category() {
    let (context, logged) = logging(0);
    let secret = "token=s3cr3t from provider";
    let panicked = Error::from(Panicked).context(secret);
    context.log_unrecorded("sweep", &panicked, LogKeys::default());
    let unavailable = Code::ProviderUnavailable.error().context(secret);
    context.log_unrecorded("canary", &unavailable, LogKeys { project_id: Some("project-1"), ..LogKeys::default() });
    context.log_unrecorded(
        "benchmarks",
        &err!("{secret}"),
        LogKeys { code: Some("ignored"), ..LogKeys::default() },
    );
    let entry = |event: &str, code: &str, project: Option<&str>| OperationsLogEntry {
        event: event.to_owned(),
        code: Some(code.to_owned()),
        project_id: project.map(str::to_owned),
        ..OperationsLogEntry::default()
    };
    let expected = [
        entry("control.sweep_failed", "control_panic", None),
        entry("control.canary_failed", "provider_unavailable", Some("project-1")),
        entry("control.benchmarks_failed", "internal_error", None),
    ];
    assert_eq!(*logged.lock().unwrap(), expected);
}

#[test]
fn logging_never_fails_the_work() {
    let quiet = context_of(&Arc::new(Memory::default()));
    assert!(!quiet.logging());
    quiet.log("run.ended", LogKeys { run_id: Some("run-1"), ..LogKeys::default() });
    let failing = context(Dependencies {
        operations_log: Some(Arc::new(|_| panic!("the log is down"))),
        ..Dependencies::new(Arc::new(Memory::default()))
    });
    failing.log("run.ended", LogKeys { run_id: Some("run-1"), ..LogKeys::default() });
}

/// An entry is an object in the member order of the recorded log.
#[test]
fn an_empty_entry_has_its_event_and_time_only() {
    let object: Object = OperationsLogEntry { event: "e".to_owned(), ..OperationsLogEntry::default() }.object();
    assert_eq!(object.to_json(), r#"{"event":"e","at":0}"#);
}
