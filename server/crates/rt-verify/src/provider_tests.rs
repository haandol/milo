use bytes::Bytes;
use http::Request;
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use httpc::{Client, HttpClient};
use jsjson::{Object, Value, arr, obj};
use rt_prompts::{
    EvaluationDocument, UI_TEST_LIMITS, UiLane, UiViewport, WorkOptions, judge_prompt, plan_prompt,
    probe_writer_prompt, work_prompt,
};
use rt_sandbox::shell_word;

use crate::answer::final_answer;
use crate::fixture::ontology;
use crate::fixture_tests::Inputs;
use crate::provider::{Job, KEY, PROBE_WRITER, Provider, UI_LANE};
use crate::scripts::{PROBES_WRITTEN, UI_PASSWORD, UI_USERNAME, ui_probe_writer};

const BUN: &str = "/usr/local/bin/bun";

/// The events of the provider's answer; None when it closed the connection without one.
async fn ask(provider: &Provider, key: &str, body: &Object) -> Option<Vec<(String, Object)>> {
    let request = Request::post(format!("{}/v1/responses", provider.url()))
        .header(AUTHORIZATION, format!("Bearer {key}"))
        .body(Bytes::from(body.to_json()))
        .unwrap();
    let answer = HttpClient::new(httpc::Options::default()).send(request).await.ok()?;
    assert_eq!(answer.headers()[CONTENT_TYPE], "text/event-stream");
    let text = String::from_utf8(answer.into_body().read_all(1 << 20).await.unwrap().to_vec()).unwrap();
    let events = text.split_terminator("\n\n").map(|event| {
        let (name, data) = event.strip_prefix("event: ").unwrap().split_once("\ndata: ").unwrap();
        (name.to_owned(), jsjson::decode(data.as_bytes()).unwrap())
    });
    Some(events.collect())
}

/// The item the provider answers a request with. The events before it are numbered and name themselves.
async fn item(provider: &Provider, body: &Object) -> Object {
    let events = ask(provider, KEY, body).await.expect("an answer");
    for (number, (name, event)) in events.iter().enumerate() {
        assert_eq!((event.text("type"), event.number("sequence_number")), (name.clone(), Some(number as f64)));
    }
    let (name, completed) = events.last().unwrap();
    assert_eq!(name, "response.completed");
    completed.object("response").unwrap().array("output").unwrap()[0].as_object().unwrap().clone()
}

/// The text of a message, or the arguments of a call.
fn said(item: &Object) -> String {
    match item.array("content") {
        Some(content) => content[0].as_object().unwrap().text("text"),
        None => item.text("arguments"),
    }
}

fn exec_tool() -> Object {
    let parameters = obj! { "properties" => obj! { "cmd" => obj! {} } };
    obj! { "type" => "function", "name" => "exec_command", "parameters" => parameters }
}

/// A request of the job its input names, at that job's effort.
fn request(input: &str, tools: &[Object]) -> Object {
    at_effort(Job::of(input).effort(), input, tools)
}

fn at_effort(effort: impl Into<Value>, input: &str, tools: &[Object]) -> Object {
    obj! {
        "model" => "milo-native-fixture",
        "reasoning" => obj! { "effort" => effort },
        "input" => arr![obj! { "role" => "user", "content" => input }],
        "tools" => tools,
    }
}

#[tokio::test]
async fn a_command_job_is_answered_with_a_call_of_the_command_tool_first() {
    let provider = Provider::start(BUN).await;
    let request = request("native-complete", &[exec_tool()]);
    let call = item(&provider, &request).await;
    assert_eq!((call.text("type").as_str(), call.text("name").as_str()), ("function_call", "exec_command"));
    let arguments: Object = jsjson::decode(said(&call).as_bytes()).unwrap();
    assert_eq!(
        arguments,
        obj! {
            "cmd" => "'/usr/local/bin/bun' command.mjs", "workdir" => "/workspace", "yield_time_ms" => 30_000,
            "max_output_tokens" => 200,
        }
    );
    let message = item(&provider, &request).await;
    assert_eq!(message.text("type"), "message");
    assert_eq!(said(&message), final_answer(Job::Complete, false, BUN).to_json());
    assert_eq!((provider.tool_calls(), provider.authorized()), (1, 2));
}

#[tokio::test]
async fn a_namespaces_tool_is_called_by_its_full_name_and_with_the_parameter_it_takes() {
    let provider = Provider::start(BUN).await;
    let shell = obj! { "name" => "shell", "parameters" => obj! { "properties" => obj! { "command" => obj! {} } } };
    let namespace = obj! { "type" => "namespace", "name" => "functions", "tools" => arr![shell] };
    let call = item(&provider, &request("native-cancel", &[namespace])).await;
    assert_eq!(call.text("name"), "functions.shell");
    let arguments: Object = jsjson::decode(said(&call).as_bytes()).unwrap();
    assert_eq!(arguments, obj! { "command" => "'/usr/local/bin/bun' cancel.mjs", "workdir" => "/workspace" });
}

#[tokio::test]
async fn the_planner_and_the_judge_are_answered_without_a_tool() {
    let provider = Provider::start(BUN).await;
    for (input, job) in
        [("Plan phase of a change run", Job::Plan), ("Choose what follows this evaluation", Job::Judge)]
    {
        assert_eq!(item(&provider, &request(input, &[])).await.text("type"), "message");
        assert_eq!(provider.asked(job), 1);
    }
    assert_eq!(provider.tool_calls(), 0);
}

#[tokio::test]
async fn a_request_that_breaks_an_expectation_gets_no_answer() {
    let provider = Provider::start(BUN).await;
    let tools = [exec_tool()];
    let catalogued = |tools: &[Object]| request("native-complete", tools).with("model", "native.openai.model");
    let offering = |name: &str| request("native-complete", &[exec_tool(), obj! { "name" => name }]);
    for (case, body) in [
        ("no command tool", request("native-review", &[])),
        ("repository input for the evaluator", request(&format!("{PROBE_WRITER} check.mjs"), &tools)),
        ("a build at medium", at_effort("medium", "native-complete", &tools)),
        ("a plan at medium", at_effort("medium", "Plan phase of a change run", &tools)),
        ("a judge at medium", at_effort("medium", "Choose what follows this evaluation", &tools)),
        ("a review at high", at_effort("high", "native-review", &tools)),
        ("probes at high", at_effort("high", PROBE_WRITER, &tools)),
        ("no effort", at_effort(Value::Null, "native-complete", &tools)),
        ("no input", obj! { "tools" => arr![] }),
        ("a known model without its patch tool", catalogued(&tools)),
        ("another agent", offering("collaboration")),
        ("a tool search", offering("tool_search")),
    ] {
        assert!(ask(&provider, KEY, &body).await.is_none(), "{case}");
    }
    assert!(ask(&provider, "other", &request("native-complete", &tools)).await.is_none(), "another key");
    assert_eq!(provider.tool_calls(), 0);
}

#[tokio::test]
async fn a_probe_writers_later_request_has_its_commands_output() {
    let provider = Provider::start(BUN).await;
    let writer = request(PROBE_WRITER, &[exec_tool()]);
    assert!(ask(&provider, KEY, &writer).await.is_some());
    assert!(ask(&provider, KEY, &writer).await.is_none());
}

#[test]
fn the_checking_step_of_a_workflow_delivers_no_candidate() {
    assert!(final_answer(Job::Workflow, true, BUN).member("candidate").is_null());
    assert!(final_answer(Job::Workflow, false, BUN).object("candidate").is_some());
}

#[test]
fn the_runtimes_own_prompts_name_their_jobs() {
    let inputs = Inputs::new();
    let planning = cruntime::decode_as("runtimeWorkInput", inputs.planning.to_json().as_bytes()).unwrap();
    let plan = EvaluationDocument::default();
    let lane = UiLane {
        routes: vec!["/login".to_owned()],
        accounts: Vec::new(),
        login: true,
        viewport: UiViewport { width: 1, height: 1 },
        limits: UI_TEST_LIMITS,
    };
    for (prompt, job) in [
        (plan_prompt(&planning), Job::Plan),
        (probe_writer_prompt(&plan, None, None), Job::Probes),
        (probe_writer_prompt(&plan, None, Some(&lane)), Job::UiProbes),
        (judge_prompt(&plan, &[]), Job::Judge),
    ] {
        assert_eq!(Job::of(&prompt.unwrap()), job);
    }
    for (title, job) in [("native-ontology", Job::Ontology), ("native-unsound-ontology", Job::UnsoundOntology)] {
        let input = ontology(&inputs.change, title).to_json();
        let work = cruntime::decode_as("runtimeWorkInput", input.as_bytes()).unwrap();
        assert_eq!(Job::of(&work_prompt(&work, &WorkOptions::default()).unwrap()), job);
    }
}

#[tokio::test]
async fn a_probe_writer_with_the_ui_test_lane_is_a_job_of_its_own() {
    let lane = format!("{PROBE_WRITER} {UI_LANE}");
    assert_eq!(Job::of(PROBE_WRITER), Job::Probes);
    assert_eq!(Job::of(&format!("{lane} against the app")), Job::UiProbes);

    let provider = Provider::start(BUN).await;
    let tools = [exec_tool()];
    let call = item(&provider, &request(&lane, &tools)).await;
    let arguments: Object = jsjson::decode(said(&call).as_bytes()).unwrap();
    assert_eq!(arguments.text("cmd"), format!("{} -e {}", shell_word(BUN), shell_word(&ui_probe_writer())));
    assert_eq!((provider.asked(Job::UiProbes), provider.asked(Job::Probes)), (1, 0));
    // As the other writer, it never sees an account value, and its answer needs its command's output.
    for input in [format!("{lane} {UI_PASSWORD}"), format!("{PROBE_WRITER} {UI_USERNAME}")] {
        assert!(ask(&provider, KEY, &request(&input, &tools)).await.is_none(), "{input}");
    }
    assert!(ask(&provider, KEY, &request(&lane, &[])).await.is_none());
    let message = item(&provider, &request(&format!("{lane} {PROBES_WRITTEN}"), &[])).await;
    assert_eq!(said(&message), final_answer(Job::UiProbes, false, BUN).to_json());
}
