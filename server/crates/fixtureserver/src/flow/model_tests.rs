use bytes::Bytes;
use ctx::Ctx;
use jsjson::{Object, Value, arr, obj};
use rt_gateway::Backend;

use super::{Job, SENTENCES, Script, Scripted};
use crate::tree::{items, text};

/// The output of the answer to a request with this input and these tools, checked against its events.
async fn answer(script: &Script, input: Value, tools: Value) -> base::Result<Object> {
    let request = obj! { "input" => input, "tools" => tools }.to_json();
    let answer = script.respond(&Ctx::background(), Bytes::from(request)).await?;
    assert_eq!(answer.headers()["content-type"], "text/event-stream");
    let events = answer.into_body().read_all(1 << 20).await.unwrap();
    let events = String::from_utf8(events.to_vec()).unwrap();
    let events: Vec<_> =
        events.split_terminator("\n\n").map(|event| event.split_once("\ndata: ").unwrap()).collect();
    let named: Vec<_> = events.iter().map(|(name, _)| name.strip_prefix("event: ").unwrap()).collect();
    assert_eq!(
        named,
        ["response.created", "response.output_item.added", "response.output_item.done", "response.completed"]
    );
    let completed = jsjson::parse(events[3].1).unwrap();
    let output = completed.member("response").member("output");
    Ok(items(output)[0].as_object().unwrap().clone())
}

fn said(output: &Object) -> String {
    text(items(output.member("content"))[0].member("text"))
}

fn scripted(command: Option<&str>, last: &str) -> Scripted {
    Scripted { command: command.map(str::to_owned), last: last.into() }
}

#[tokio::test]
async fn each_process_is_answered_by_its_job() {
    let script = Script::default();
    let jobs = SENTENCES.map(|(job, _)| job).into_iter().chain([Job::Work]);
    script.expect(jobs.map(|job| (job, scripted(None, job.name()))));
    for (job, sentence) in SENTENCES {
        let output = answer(&script, arr![format!("{sentence}.")], arr![]).await.unwrap();
        assert_eq!(said(&output), format!("{:?}", job.name()));
    }
    let output = answer(&script, arr!["Analyze the request."], arr![]).await.unwrap();
    assert_eq!(said(&output), "\"work\"");
    // What a job answers is what was expected last.
    script.expect([(Job::Work, scripted(None, "later"))]);
    assert_eq!(said(&answer(&script, arr![], arr![]).await.unwrap()), "\"later\"");
}

#[tokio::test]
async fn a_job_runs_its_command_once_with_the_shell_tool_there_is() {
    let script = Script::default();
    script.expect([(Job::Work, scripted(Some("make it"), "made"))]);
    let shell =
        obj! { "name" => "shell_command", "parameters" => obj! { "properties" => obj! { "command" => obj! {} } } };
    let exec =
        obj! { "name" => "exec_command", "parameters" => obj! { "properties" => obj! { "cmd" => obj! {} } } };
    for (tool, member) in [(shell, "command"), (exec, "cmd")] {
        let output = answer(&script, arr![], arr![obj! { "name" => "other" }, &tool]).await.unwrap();
        assert_eq!((output.text("type"), output.text("name")), ("function_call".to_owned(), tool.text("name")));
        let arguments = jsjson::parse(output.text("arguments")).unwrap();
        assert_eq!(
            (text(arguments.member(member)), text(arguments.member("workdir"))),
            ("make it".into(), "/workspace".into())
        );
        let done = arr![obj! { "type" => "function_call_output", "call_id" => output.member("call_id") }];
        assert_eq!(said(&answer(&script, done, arr![&tool]).await.unwrap()), "\"made\"");
    }
    assert_eq!(said(&answer(&script, arr![], arr![]).await.unwrap()), "\"made\"", "without a shell nothing runs");
}

#[tokio::test]
async fn a_job_that_was_not_expected_fails() {
    let script = Script::default();
    script.expect([(Job::Work, scripted(None, "work"))]);
    let refused = answer(&script, arr![SENTENCES[0].1], arr![]).await.unwrap_err();
    assert!(refused.to_string().ends_with("has no answer for: plan"), "{refused}");
}
