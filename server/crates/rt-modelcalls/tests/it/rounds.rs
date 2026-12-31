//! What the gateway records for long, wide and Codex-like rounds. How the control service turns these records into spans
//! is the trace's own concern.

use std::sync::Arc;

use cruntime::{
    ModelCall, ModelCallEarlier, ModelMessagePartFile, ModelMessagePartFileChange, ModelMessageRole, Type,
};
use jsjson::{Value, arr, obj};
use rt_modelcalls::{CALL_MESSAGES_MAX, Recorder};

use crate::{
    SECRET, answer, assert_absent, assert_valid, completed, ids, read_file, request, said, shell_arguments,
    ticking, tool_answer,
};

const START: i64 = 1_700_000_000_000;

#[test]
fn records_every_call_of_a_very_long_round_with_the_metadata_of_each_message() {
    // Each call adds a long message and a short answer: the round keeps every call's messages, as their lengths.
    let recorder = ticking(START, 50);
    let head = |index: usize| format!("turn {index} token={SECRET} ");
    for index in 0..400 {
        let said_back =
            said("assistant", arr![obj! { "type" => "output_text", "text" => format!("answer {index}") }]);
        let input = vec![said("user", head(index) + &"x".repeat(40_000))];
        answer(&recorder, request(input), completed(vec![said_back], 10, 1), true);
    }
    let calls = recorder.calls();
    assert_eq!(calls.len(), 400);
    for (index, call) in calls.iter().enumerate() {
        assert_eq!(call.model, "fixture-only");
        assert_eq!((call.input_tokens, call.output_tokens, call.duration_ms), (Some(10), Some(1), 50));
        assert_eq!(call.messages_omitted, None);
        assert_eq!(call.input[0].parts[0].length as usize, head(index).len() + 40_000);
        assert_eq!(call.output[0].parts[0].length as usize, format!("answer {index}").len());
    }
    assert_absent(&calls, &[SECRET, "xxx", "answer"]);
    assert_valid(&calls);
}

/// The first messages of a round of the coding CLI, which sends the conversation again with every request.
fn conversation() -> Vec<Value> {
    vec![
        said("developer", "You are Codex. Follow the repository instructions."),
        said("user", "Fix the spelling in the guide and keep the tests green."),
    ]
}

#[test]
fn records_each_calls_new_messages_and_every_tool_call_of_a_codex_like_round() {
    for (rounds, tool_chars) in [(30, 4_000), (60, 4_000), (60, 12_000)] {
        let recorder = ticking(START, 1_000);
        let mut conversation = conversation();
        let id = |index: usize| format!("call-{index}");
        let path = |index: usize| format!("src/module-{index}.ts");
        let head = |index: usize| format!("// module {index} token={SECRET}\n");
        for index in 0..rounds {
            let read = read_file(&id(index), &path(index));
            answer(&recorder, request(conversation.clone()), completed(vec![read.clone()], 100 + index, 10), true);
            conversation.push(read);
            conversation.push(tool_answer(&id(index), head(index) + &"x".repeat(tool_chars)));
        }
        let calls = recorder.calls();
        assert_eq!(calls.len(), rounds);
        for (index, call) in calls.iter().enumerate() {
            // Every call keeps its model, usage and duration, and all of its messages.
            assert_eq!(call.model, "fixture-only");
            assert_eq!((call.input_tokens, call.output_tokens), (Some(100 + index as i64), Some(10)));
            assert_eq!((call.duration_ms, call.messages_omitted, call.dropped), (1_000, None, None));
            let made = &call.output[0].parts[0];
            assert_eq!(made.name.as_deref(), Some("shell"));
            assert_eq!(made.length as usize, shell_arguments(&path(index)).len());
            assert_eq!(ids(&call.output), [id(index)]);
            let Some(before) = index.checked_sub(1) else {
                // The first call adds the instructions and the request; it repeats no earlier call.
                let roles: Vec<_> = call.input.iter().map(|message| message.role).collect();
                assert_eq!(roles, [ModelMessageRole::System, ModelMessageRole::User]);
                assert_eq!(call.earlier, None);
                continue;
            };
            // A later call adds only the tool answer; its earlier conversation is the previous call's.
            assert_eq!(call.input[0].role, ModelMessageRole::Tool);
            assert_eq!(ids(&call.input), [id(before)]);
            assert_eq!(call.input[0].parts[0].length as usize, head(before).len() + tool_chars);
            // Its request repeats the previous call's request and tool call: the instructions, the request and two
            // messages per earlier call, but the last answer.
            let earlier = ModelCallEarlier { call: before as i64, messages: 2 * index as i64 + 1 };
            assert_eq!(call.earlier, Some(earlier));
        }
        assert_absent(&calls, &[SECRET, "src/module", "xxx"]);
        assert_valid(&calls);
    }
}

/// A 10-call round whose fourth call reads `width` files at once.
fn wide_round(width: usize, answer_chars: usize) -> Vec<ModelCall> {
    let recorder = ticking(START, 1_000);
    let mut conversation = conversation();
    for index in 0..10 {
        let count = if index == 3 { width } else { 1 };
        let ids: Vec<_> = (0..count).map(|item| format!("call-{index}-{item}")).collect();
        let reads: Vec<_> = ids
            .iter()
            .enumerate()
            .map(|(item, id)| read_file(id, &format!("src/module-{index}-{item}.ts")))
            .collect();
        answer(&recorder, request(conversation.clone()), completed(reads.clone(), 100, 10), true);
        conversation.extend(reads);
        conversation.extend(
            ids.iter()
                .map(|id| tool_answer(id, format!("// answer {id} token={SECRET}\n") + &"x".repeat(answer_chars))),
        );
    }
    recorder.calls()
}

#[test]
fn records_every_tool_call_and_answer_of_a_call_that_reads_many_files_at_once() {
    for (width, chars) in [(3, 6_000), (4, 6_000), (6, 6_000), (6, 1_000), (CALL_MESSAGES_MAX, 6_000)] {
        let calls = wide_round(width, chars);
        assert_eq!(calls.len(), 10);
        // An ordinary round loses no message, however many one call adds or answers at once.
        assert!(calls.iter().all(|call| call.messages_omitted.is_none() && call.dropped.is_none()));
        // The fourth call's response makes every read; the fifth call adds every answer, in order, whole.
        let expected: Vec<_> = (0..width).map(|item| format!("call-3-{item}")).collect();
        assert_eq!(ids(&calls[3].output), expected);
        assert_eq!(ids(&calls[4].input), expected);
        for (item, read) in calls[3].output.iter().enumerate() {
            let arguments = shell_arguments(&format!("src/module-3-{item}.ts"));
            assert_eq!(read.parts[0].length as usize, arguments.len());
        }
        for (answered, id) in calls[4].input.iter().zip(&expected) {
            let head = format!("// answer {id} token={SECRET}\n");
            assert_eq!(answered.parts[0].length as usize, head.len() + chars);
        }
        // Every other call still adds the one answer it was sent.
        for index in [1, 2, 3, 5, 6, 7, 8, 9] {
            assert_eq!(ids(&calls[index].input), [format!("call-{}-0", index - 1)]);
        }
        assert_absent(&calls, &[SECRET, "src/module", "xxx"]);
        assert_valid(&calls);
    }
}

#[test]
fn records_every_tool_call_of_a_response_that_writes_many_patches_at_once() {
    for count in [4, CALL_MESSAGES_MAX] {
        let recorder = ticking(START, 1_000);
        let ids_made: Vec<_> = (0..count).map(|item| format!("patch-{item}")).collect();
        let patch = |(item, id): (usize, &String)| -> Value {
            let lines = "+const p = 1\n".repeat(300);
            let patch = format!("*** Begin Patch\n*** Add File: src/fix-{item}.ts\n{lines}*** End Patch\n");
            let arguments = obj! { "input" => patch }.to_json();
            obj! { "type" => "function_call", "call_id" => id, "name" => "apply_patch", "arguments" => arguments }
                .into()
        };
        let patches = ids_made.iter().enumerate().map(patch).collect();
        answer(&recorder, request(vec![said("user", "Apply the fixes.")]), completed(patches, 10, 10), true);
        let calls = recorder.calls();
        assert_eq!((calls[0].dropped, calls[0].messages_omitted), (None, None));
        assert_eq!(ids(&calls[0].output), ids_made);
        for (item, message) in calls[0].output.iter().enumerate() {
            let part = &message.parts[0];
            assert_eq!((part.r#type, part.name.as_deref()), (Type::ToolCall, Some("apply_patch")));
            let file = ModelMessagePartFile {
                path: format!("src/fix-{item}.ts"),
                added: 300,
                ..ModelMessagePartFile::new(ModelMessagePartFileChange::Add)
            };
            assert_eq!(part.files, Some(vec![file]));
        }
        assert_absent(&calls, &["const p"]);
    }
}

#[test]
fn keeps_the_latest_messages_of_a_side_that_has_more_of_a_response_as_of_a_request() {
    let recorded = |input: Vec<Value>, output: Vec<Value>| {
        let recorder = Arc::new(Recorder::default());
        answer(&recorder, request(input), completed(output, 1, 1), true);
        recorder.calls().remove(0)
    };
    let all: Vec<_> = (0..CALL_MESSAGES_MAX + 4).map(|item| format!("call-{item}")).collect();
    let latest = &all[4..];
    let user = said("user", "Read the files.");
    // A response making more tool calls than one side keeps keeps its latest ones, its last tool call included.
    let reads = all.iter().map(|id| read_file(id, &format!("src/{id}.ts"))).collect();
    let response = recorded(vec![user.clone()], reads);
    assert_eq!(response.dropped, Some(4));
    assert_eq!(ids(&response.output), latest);
    // A request adding more tool answers than one side keeps keeps its latest ones in the same way.
    let answers = all.iter().map(|id| tool_answer(id, format!("answer {id}")));
    let request = recorded(std::iter::once(user).chain(answers).collect(), vec![]);
    assert_eq!(request.dropped, Some(5));
    assert_eq!(ids(&request.input), latest);
}

#[test]
fn records_structured_tool_arguments_as_javascript_serializes_them() {
    let recorder = Arc::new(Recorder::default());
    let body = concat!(
        r#"{"model":"fixture-model","input":["#,
        r#"{"type":"local_shell_call","id":"shell-1","action":{"b":1.0,"2":true,"a":[1e21,0.000001,1e-7,"<é>\u0001"],"1":null}},"#,
        r#"{"role":"assistant","content":"<THINK>plan</think>kept<reasoning>unclosed"}]}"#,
    );
    recorder.begin(body.as_bytes()).end(true);
    let call = recorder.calls().remove(0);
    let part = &call.input[0].parts[0];
    assert_eq!(part.name.as_deref(), Some("local_shell"));
    assert_eq!(ids(&call.input[..1]), ["shell-1"]);
    let serialized = r#"{"1":null,"2":true,"b":1,"a":[1e+21,0.000001,1e-7,"<é>\u0001"]}"#;
    assert_eq!(part.length as usize, serialized.chars().count());
    // Reasoning written into the text does not count.
    assert_eq!(call.input[1].parts[0].length as usize, "kept".len());
}

#[test]
fn cuts_a_label_at_whole_characters() {
    let recorder = Arc::new(Recorder::default());
    let long = "a".repeat(199) + "😀";
    let named = obj! { "type" => "function_call", "call_id" => &long, "name" => &long, "arguments" => "" };
    let body = obj! { "model" => &long, "input" => arr![named] };
    recorder.begin(body.to_json().as_bytes()).end(true);
    let call = recorder.calls().remove(0);
    let kept = "a".repeat(199);
    assert_eq!(call.model, kept);
    assert_eq!(call.input[0].parts[0].name, Some(kept.clone()));
    assert_eq!(ids(&call.input), [kept]);
}
