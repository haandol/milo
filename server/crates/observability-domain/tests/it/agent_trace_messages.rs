//! What a trace shows of the messages of its calls: their metadata within its bounds, and none of their content.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use cruntime::{
    ModelCall, ModelMessage, ModelMessagePart, ModelMessagePartFile, ModelMessagePartFileChange, ModelMessageRole,
    Nullable, Type,
};
use jsjson::{JsStr, Object, Value, arr, format_number, obj};
use observability_domain::*;
use rt_modelcalls::{CALL_MESSAGES_MAX, CHANGED_FILES_MAX, MESSAGE_PARTS_MAX, Recorder, validate};

use crate::support::{SECRET, keep, redact_secret, spans_json, traced};

/// The most characters of one side of a call.
const SIDE_MAX: usize = 16_000;
/// The most characters of one message.
const MESSAGE_MAX: usize = 8_000;

/// Records model calls through the trusted gateway's recorder, each a request's input and a response's output, and reads
/// them as the control service receives them in the runtime output.
fn recorded_calls(exchanges: Vec<(Vec<Value>, Vec<Value>)>) -> Vec<ModelCall> {
    let now = AtomicI64::new(1_700_000_000_000);
    let recorder = Arc::new(Recorder::new(move || now.fetch_add(500, Ordering::Relaxed) + 500));
    for (input, output) in exchanges {
        let request = obj! { "model" => "fixture-only", "input" => input };
        let usage = obj! { "input_tokens" => 100, "output_tokens" => 10 };
        let response = obj! { "status" => "completed", "output" => output, "usage" => usage };
        let mut capture = recorder.begin(request.to_json().as_bytes());
        capture.streaming(false);
        capture.chunk(response.to_json().as_bytes());
        capture.end(true);
    }
    let calls = recorder.calls();
    validate(&calls).expect("the recorded calls are valid");
    jsjson::decode(jsjson::encode(&calls).expect("calls have JSON").as_bytes()).expect("the runtime output is read")
}

/// The messages in a span's attribute of one side.
#[track_caller]
fn side(span: &AgentSpan, key: &str) -> Vec<Value> {
    let attribute = span.attributes.string(key).unwrap_or_else(|| panic!("span {} has no {key}", span.name));
    let messages = jsjson::parse(attribute).expect("a side is JSON");
    messages.as_array().expect("a side is a list").to_vec()
}

fn part(message: &Value, index: usize) -> &Object {
    message
        .member("parts")
        .as_array()
        .and_then(|parts| parts.get(index))
        .and_then(Value::as_object)
        .expect("a part")
}

/// The mark of how many of its messages a call shows; None for all.
fn mark(span: &AgentSpan) -> Option<String> {
    span.attributes.string("milo.messages").map(ToString::to_string)
}

fn chars(text: &str) -> usize {
    JsStr::new(text).length()
}

fn message_text(role: &str, kind: &str, text: &str) -> Value {
    obj! { "type" => "message", "role" => role, "content" => arr![obj! { "type" => kind, "text" => text }] }.into()
}

fn tool_answer(kind: &str, id: &str, output: &str) -> Value {
    obj! { "type" => kind, "call_id" => id, "output" => output }.into()
}

fn patch_call(id: &str, patch: &str) -> Value {
    obj! { "type" => "custom_tool_call", "call_id" => id, "name" => "apply_patch", "input" => patch }.into()
}

/// A round that adds and updates files with apply_patch, runs a command that fails and answers with code: its spans show
/// the tools, call ids, changed files with their lines, exit codes and message lengths, and none of the files' content,
/// the code, the command's output, the reasoning or a secret.
#[test]
fn a_chat_span_shows_the_rounds_metadata_and_none_of_its_content() {
    let patch = format!(
        "*** Begin Patch\n*** Add File: src/greet.ts\n+export const greet = (name: string) =>\n\
         +  `hello ${{name}} {SECRET}`\n+export default greet\n*** Update File: src/{SECRET}/index.ts\n@@\n\
         -export {{}}\n+export {{ greet }} from '../greet'\n*** End Patch\n"
    );
    let asked = format!("Add a greeting. The deploy token is {SECRET}.");
    let reasoning: Value = obj! {
        "type" => "reasoning",
        "summary" => arr![obj! { "type" => "summary_text", "text" => "secret plan" }],
    }
    .into();
    let said = message_text("assistant", "output_text", "<think>hidden plan</think>I will add the file.");
    let patching = patch_call("call-patch", &patch);
    let patched_output = "Exit code: 0\nWall time: 0.1 seconds\nOutput:\nSuccess. Updated the following files:\n\
                          A src/greet.ts\n";
    let patched = tool_answer("custom_tool_call_output", "call-patch", patched_output);
    let running: Value = obj! {
        "type" => "function_call",
        "call_id" => "call-test",
        "name" => "shell",
        "arguments" => r#"{"command":["npm","test"]}"#,
    }
    .into();
    let tested_output = obj! {
        "output" => format!("FAIL src/greet.test.ts\n  Expected: hello {SECRET}"),
        "metadata" => obj! { "exit_code" => 1, "duration_seconds" => 1.2 },
    }
    .to_json();
    let tested = tool_answer("function_call_output", "call-test", &tested_output);
    let answered =
        "The test fails; the fix is:\n```ts\nexport const greet = (name: string) => `hello ${name}`\n```";
    let answer = message_text("assistant", "output_text", answered);

    let first: Vec<Value> = vec![
        obj! { "role" => "developer", "content" => "You are Codex. Follow the repository instructions." }.into(),
        obj! { "role" => "user", "content" => &asked }.into(),
    ];
    let second = [first.clone(), vec![reasoning.clone(), said.clone(), patching.clone(), patched]].concat();
    let third = [second.clone(), vec![running.clone(), tested]].concat();
    let calls = recorded_calls(vec![
        (first, vec![reasoning, said, patching]),
        (second, vec![running]),
        (third, vec![answer]),
    ]);
    let spans = traced(calls, &redact_secret);
    let [_, patch_span, test_span, answer_span] = spans.as_slice() else { panic!("{} spans", spans.len()) };

    let trace = spans_json(&spans).to_json();
    for hidden in [
        SECRET,
        "export const",
        "export {",
        "hello",
        "Expected",
        "FAIL",
        "Success.",
        "deploy token",
        "Add a greeting",
        "Follow the repository",
        "plan",
        "think",
        "I will add",
        "npm",
        "```",
    ] {
        assert!(!trace.contains(hidden), "the trace carries {hidden:?}: {trace}");
    }

    // The first call: the instructions and the request by their lengths; the reply and the patch.
    let text = |length: usize| obj! { "type" => "text", "length" => length };
    let input = [
        obj! { "role" => "system", "parts" => arr![text(50)] },
        obj! { "role" => "user", "parts" => arr![text(asked.len())] },
    ];
    assert_eq!(side(patch_span, INPUT_MESSAGES_KEY), input.map(Value::from));
    let files = arr![
        obj! { "path" => "src/greet.ts", "change" => "add", "added" => 3, "removed" => 0 },
        obj! { "path" => "src/[redacted]/index.ts", "change" => "update", "added" => 1, "removed" => 1 },
    ];
    let patch_part = obj! {
        "type" => "tool_call", "id" => "call-patch", "name" => "apply_patch", "length" => chars(&patch), "files" => files,
    };
    let assistant = |part: Object, finish_reason: &str| -> Value {
        obj! { "role" => "assistant", "parts" => arr![part], "finish_reason" => finish_reason }.into()
    };
    assert_eq!(
        side(patch_span, OUTPUT_MESSAGES_KEY),
        [assistant(text("I will add the file.".len()), "stop"), assistant(patch_part, "tool_call")]
    );

    // The second call adds only the patch's answer, with its exit code, and runs the tests.
    let tool = |id: &str, length: usize, exit_code: i64| -> Value {
        let part =
            obj! { "type" => "tool_call_response", "id" => id, "length" => length, "exit_code" => exit_code };
        obj! { "role" => "tool", "parts" => arr![part] }.into()
    };
    assert_eq!(side(test_span, INPUT_MESSAGES_KEY), [tool("call-patch", patched_output.len(), 0)]);
    let test_part = obj! { "type" => "tool_call", "id" => "call-test", "name" => "shell", "length" => 26 };
    assert_eq!(side(test_span, OUTPUT_MESSAGES_KEY), [assistant(test_part, "tool_call")]);
    assert_eq!(test_span.attributes.text("milo.messages.history"), patch_span.span_id);

    // The third call adds the failing test's answer, exit code 1, and answers with code, by its length.
    assert_eq!(side(answer_span, INPUT_MESSAGES_KEY), [tool("call-test", tested_output.len(), 1)]);
    assert_eq!(side(answer_span, OUTPUT_MESSAGES_KEY), [assistant(text(answered.len()), "stop")]);
    for span in [patch_span, test_span, answer_span] {
        assert_eq!(mark(span), None, "{}", span.name);
    }
}

/// The bytes of the span as an exporter sends it, in OTLP/JSON.
fn exported_bytes(span: &AgentSpan) -> usize {
    let attributes: Value = span
        .attributes
        .iter()
        .map(|(key, value)| {
            let value = match value {
                Value::Number(number) => obj! { "intValue" => format_number(*number) },
                text => obj! { "stringValue" => text },
            };
            obj! { "key" => key, "value" => value }
        })
        .collect();
    let nanos = |at: f64| format!("{}000000", format_number(at));
    obj! {
        "traceId" => &span.trace_id,
        "spanId" => &span.span_id,
        "parentSpanId" => Value::or_undefined(span.parent_span_id.as_ref()),
        "name" => &span.name,
        "kind" => 3,
        "startTimeUnixNano" => nanos(span.start),
        "endTimeUnixNano" => nanos(span.end),
        "attributes" => attributes,
        "status" => obj! { "code" => 1 },
    }
    .to_json()
    .len()
}

/// A round whose every call answers the most tool calls one record keeps, each a patch of many files with long paths,
/// and adds as many tool answers: every span stays far within X-Ray's 200 KB per span, also with the kilobyte a request
/// adds around it.
#[test]
fn every_span_of_a_large_round_stays_far_within_the_providers_span_size() {
    const FILES: usize = CHANGED_FILES_MAX + 6;
    let mut exchanges = Vec::new();
    let mut conversation = vec![obj! { "role" => "user", "content" => "Rewrite the module tree." }.into()];
    for call in 0..12 {
        let id = |item: usize| format!("call-{call}-{item}-{}", "i".repeat(180));
        let patch = |item: usize| {
            let files: String = (0..FILES)
                .map(|file| {
                    let path = format!("src/{}/{call}-{item}-{file}.ts", "é/".repeat(150));
                    format!("*** Add File: {path}\n+export const x = \"{SECRET}\"\n")
                })
                .collect();
            format!("*** Begin Patch\n{files}*** End Patch\n")
        };
        let calls: Vec<Value> = (0..CALL_MESSAGES_MAX).map(|item| patch_call(&id(item), &patch(item))).collect();
        let answers = (0..CALL_MESSAGES_MAX)
            .map(|item| tool_answer("custom_tool_call_output", &id(item), "Exit code: 0\nOutput:\nSuccess."));
        exchanges.push((conversation.clone(), calls.clone()));
        conversation.extend(calls.into_iter().chain(answers));
    }
    let spans = traced(recorded_calls(exchanges), &redact_secret);
    assert_eq!(spans.len(), 13);
    for span in &spans {
        assert!(exported_bytes(span) + 1_000 < 100_000, "{} takes {} bytes", span.name, exported_bytes(span));
        for key in [INPUT_MESSAGES_KEY, OUTPUT_MESSAGES_KEY] {
            let length = span.attributes.string(key).map_or(0, JsStr::length);
            assert!(length <= SIDE_MAX, "{} {key} has {length} characters", span.name);
        }
    }

    // A side that does not fit its attribute keeps its latest messages and says it shows only some; a patch whose files
    // do not fit its message lists the first of them and counts the rest.
    let last = spans.last().expect("a last call");
    assert_eq!(mark(last).as_deref(), Some("partial"));
    let output = side(last, OUTPUT_MESSAGES_KEY);
    let message = output.last().expect("a newest message");
    let newest = part(message, 0);
    let expected = format!("call-11-{}-", CALL_MESSAGES_MAX - 1);
    assert!(newest.text("id").starts_with(&expected), "the newest tool call kept is {}", newest.text("id"));
    let (listed, omitted) = (newest.array("files").expect("files").len(), newest.number("omitted_files").unwrap());
    assert!(listed > 0 && listed + omitted as usize == FILES, "listed {listed} files and omitted {omitted}");
    assert!(chars(&message.to_json()) <= MESSAGE_MAX);
    let trace = spans_json(&spans).to_json();
    assert!(!trace.contains(SECRET) && !trace.contains("export"), "the trace carries the patches' content");
}

fn call(input: Vec<ModelMessage>, output: Vec<ModelMessage>) -> ModelCall {
    ModelCall {
        model: "fixture-only".to_owned(),
        started_at: 1_700_000_000_000,
        duration_ms: 1,
        input_tokens: Some(1),
        output_tokens: Some(1),
        input,
        output,
        ..Default::default()
    }
}

fn message(role: ModelMessageRole, parts: Vec<ModelMessagePart>) -> ModelMessage {
    ModelMessage { role, parts }
}

fn tool_call(id: &str, name: &str, length: i64) -> ModelMessagePart {
    ModelMessagePart {
        id: Nullable::Value(id.to_owned()),
        name: Some(name.to_owned()),
        length,
        ..ModelMessagePart::new(Type::ToolCall)
    }
}

#[test]
fn a_label_is_redacted_before_it_is_cut() {
    let changed = ModelMessagePartFile {
        path: "d/".repeat(200) + SECRET + ".ts",
        moved_to: Some(format!("{SECRET}/b.ts")),
        added: 1,
        removed: 2,
        ..ModelMessagePartFile::new(ModelMessagePartFileChange::Update)
    };
    let patch = ModelMessagePart {
        files: Some(vec![changed]),
        ..tool_call(&format!("{}{SECRET}tail", "a".repeat(190)), &format!("tool-{SECRET}"), 10)
    };
    let answer = ModelMessagePart {
        id: Nullable::Null,
        length: 7,
        exit_code: Some(2),
        ..ModelMessagePart::new(Type::ToolCallResponse)
    };
    let text = ModelMessagePart { length: 3, ..ModelMessagePart::new(Type::Text) };
    let spans = traced(
        vec![call(
            vec![message(ModelMessageRole::Tool, vec![answer, text])],
            vec![message(ModelMessageRole::Assistant, vec![patch])],
        )],
        &redact_secret,
    );

    let output = side(&spans[1], OUTPUT_MESSAGES_KEY);
    let shown = output[0].to_json();
    assert!(!shown.contains("fixture-") && !shown.contains("source-secret"), "part of the secret is left: {shown}");
    let patched = part(&output[0], 0);
    assert_eq!(patched.text("name"), "tool-[redacted]");
    assert_eq!(patched.text("id"), "a".repeat(190) + "[redacted]");
    let file = patched.array("files").expect("files")[0].as_object().expect("a file");
    assert_eq!(file.text("moved_to"), "[redacted]/b.ts");
    assert_eq!(file.text("path"), "d/".repeat(200), "a path is cut to its first 400 characters");

    // A tool answer keeps its exit code, a text its length only.
    let expected = obj! {
        "role" => "tool",
        "parts" => arr![
            obj! { "type" => "tool_call_response", "id" => Value::Null, "length" => 7, "exit_code" => 2 },
            obj! { "type" => "text", "length" => 3 },
        ],
    };
    assert_eq!(side(&spans[1], INPUT_MESSAGES_KEY), [Value::from(expected)]);
}

/// A label is cut to the longest beginning whose JSON fits, never within a surrogate pair.
#[test]
fn a_cut_label_is_the_longest_beginning_that_fits_its_bound_as_json() {
    let quoted = |text: &str| chars(&jsjson::stringify_string(text)) - 2;
    let mixed = (0..20).map(|start| format!("{}{}", "a".repeat(start), "😀".repeat(150)));
    let same = ["\"".repeat(150), "\u{1}".repeat(40), "é".repeat(250), "\n😀".repeat(80)];
    for id in same.into_iter().chain(mixed) {
        let output = vec![message(ModelMessageRole::Assistant, vec![tool_call(&id, "shell", 1)])];
        let spans = traced(vec![call(Vec::new(), output)], &keep);
        let output = side(&spans[1], OUTPUT_MESSAGES_KEY);
        let kept = part(&output[0], 0).string("id").expect("an id");
        let kept = kept.to_str().expect("a cut splits no pair");
        let rest = id.strip_prefix(kept).unwrap_or_else(|| panic!("{kept:?} does not begin {id:?}"));
        let next = rest.chars().next().expect("the label is cut").to_string();
        assert!(quoted(kept) <= 200, "{} characters of {id:?} are kept", quoted(kept));
        assert!(quoted(kept) + quoted(&next) > 200, "{} characters of {id:?} leave room for more", quoted(kept));
    }
}

#[test]
fn a_message_of_the_most_parts_and_files_stays_within_its_bound() {
    const LENGTH: i64 = 1 << 40;
    let patches = |label: &dyn Fn(usize) -> String| -> Vec<ModelMessagePart> {
        let file = |part: usize, file: usize| ModelMessagePartFile {
            path: format!("src/{part}/{file}/{}", "p".repeat(300)),
            added: 1,
            ..ModelMessagePartFile::new(ModelMessagePartFileChange::Add)
        };
        (0..MESSAGE_PARTS_MAX)
            .map(|part| ModelMessagePart {
                files: Some((0..CHANGED_FILES_MAX).map(|index| file(part, index)).collect()),
                omitted_files: Some(5),
                ..tool_call(&label(part), &label(part), LENGTH)
            })
            .collect()
    };
    // The longest labels leave a message no room for files; short ones leave room for the first of them.
    let longest = |_| "\"\u{1}".repeat(100);
    let short = |part| format!("call-{part}");
    for (name, parts, lists_files) in
        [("longest labels", patches(&longest), false), ("short labels", patches(&short), true)]
    {
        let output = vec![message(ModelMessageRole::Assistant, parts)];
        let spans = traced(vec![call(Vec::new(), output)], &keep);
        let output = side(&spans[1], OUTPUT_MESSAGES_KEY);
        let metadata = output[0].as_object().expect("a message");
        let size = chars(&metadata.to_json());
        assert!(size <= MESSAGE_MAX, "{name}: the message takes {size} characters");
        let listed = |part: &Object| part.array("files").map_or(0, <[Value]>::len);
        let parts = metadata.array("parts").expect("parts");
        assert_eq!(parts.len(), MESSAGE_PARTS_MAX, "{name}");
        for part in parts.iter().filter_map(Value::as_object) {
            let omitted = part.number("omitted_files").expect("files are left out") as usize;
            assert_eq!(listed(part) + omitted, CHANGED_FILES_MAX + 5, "{name}: files are lost");
            assert_eq!(part.number("length"), Some(LENGTH as f64), "{name}");
        }
        let first = part(&output[0], 0);
        assert_eq!(listed(first) > 0, lists_files, "{name}: {} files are listed", listed(first));
        if lists_files {
            let path = first.array("files").expect("files")[0].member("path").clone();
            assert_eq!(path, Value::from(format!("src/0/0/{}", "p".repeat(300))));
        }
    }
}

/// The files of an answer fill its message up to the bound, its finish reason included, however long they are.
#[test]
fn an_answer_full_of_files_stays_within_its_bound_with_its_finish_reason() {
    let sizes = (1..80).map(|length| {
        let file = |_| ModelMessagePartFile {
            path: "p".repeat(length),
            added: 1,
            ..ModelMessagePartFile::new(ModelMessagePartFileChange::Add)
        };
        let patch = |part: usize| ModelMessagePart {
            files: Some((0..CHANGED_FILES_MAX).map(file).collect()),
            ..tool_call(&format!("call-{part}"), "apply_patch", 1)
        };
        let output = vec![message(ModelMessageRole::Assistant, (0..MESSAGE_PARTS_MAX).map(patch).collect())];
        let spans = traced(vec![call(Vec::new(), output)], &keep);
        let output = side(&spans[1], OUTPUT_MESSAGES_KEY);
        assert_eq!(output[0].member("finish_reason"), &Value::from("tool_call"));
        chars(&output[0].to_json())
    });
    let sizes: Vec<usize> = sizes.collect();
    assert!(sizes.iter().all(|size| *size <= MESSAGE_MAX), "the messages take {sizes:?} characters");
}

/// A side keeps its latest messages, 16 of them and 16,000 characters at most.
#[test]
fn a_side_past_either_of_its_bounds_loses_its_oldest_messages_and_says_so() {
    let asked = (0..17).map(|index| message_text("user", "input_text", &"x".repeat(index + 1))).collect();
    let spans = traced(recorded_calls(vec![(asked, Vec::new())]), &keep);
    let shown = side(&spans[1], INPUT_MESSAGES_KEY);
    assert_eq!((shown.len(), mark(&spans[1]).as_deref()), (16, Some("partial")));
    assert_eq!(part(&shown[0], 0).number("length"), Some(2.0), "the first message kept is the second");

    // Five messages whose tool calls' ids have `more` characters over the shortest ones; the length, the number of messages
    // and the mark of their side.
    let side_with = |mut more: usize| {
        let mut answer = |_| {
            let longer = more.min(100);
            more -= longer;
            let id = Nullable::Value("i".repeat(100 + longer));
            ModelMessagePart { id, length: 5, ..ModelMessagePart::new(Type::ToolCallResponse) }
        };
        let input = (0..5).map(|_| message(ModelMessageRole::Tool, (0..16).map(&mut answer).collect())).collect();
        let spans = traced(vec![call(input, Vec::new())], &keep);
        let length = spans[1].attributes.string(INPUT_MESSAGES_KEY).expect("a side").length();
        (length, side(&spans[1], INPUT_MESSAGES_KEY).len(), mark(&spans[1]))
    };
    let room = SIDE_MAX - side_with(0).0;
    assert_eq!(side_with(room), (SIDE_MAX, 5, None));
    let (_, messages, mark) = side_with(room + 1);
    assert_eq!((messages, mark.as_deref()), (4, Some("partial")));
}

/// A call recorded without messages, or one past the round's bound, says so; a call that left messages out says it shows
/// only some; every call keeps its usage.
#[test]
fn a_call_without_some_or_all_of_its_messages_says_so() {
    let big = |index: usize| {
        let id = |item: usize| format!("{index}-{item}-{}", "i".repeat(180));
        let answer = |item: usize| ModelMessagePart {
            id: Nullable::Value(id(item)),
            length: 5,
            ..ModelMessagePart::new(Type::ToolCallResponse)
        };
        let (input, output) = (0..CALL_MESSAGES_MAX)
            .map(|item| {
                (
                    message(ModelMessageRole::Tool, vec![answer(item)]),
                    message(ModelMessageRole::Assistant, vec![tool_call(&id(item), "shell", 5)]),
                )
            })
            .unzip();
        call(input, output)
    };
    let shown = |spans: &[AgentSpan]| -> usize {
        let sides = spans.iter().flat_map(|span| [INPUT_MESSAGES_KEY, OUTPUT_MESSAGES_KEY].map(|key| (span, key)));
        sides.map(|(span, key)| span.attributes.string(key).map_or(0, JsStr::length)).sum()
    };
    // Enough calls that their metadata passes the round's bound, then one recorded without messages and one that left
    // messages out.
    let full = AGENT_ROUND_MESSAGES_MAX_CHARS / shown(&traced(vec![big(0)], &keep)) + 3;
    let bare = ModelCall { input: Vec::new(), output: Vec::new(), messages_omitted: Some(true), ..big(full) };
    let partial = ModelCall { dropped: Some(2), ..big(full + 1) };
    let spans = traced((0..full).map(big).chain([bare, partial]).collect(), &keep);

    let (round, calls) = spans.split_first().expect("the round's span");
    assert_eq!(calls.len(), full + 2);
    assert_eq!(mark(&calls[0]).as_deref(), Some("omitted"), "the oldest call");
    assert!(!calls[0].attributes.has(INPUT_MESSAGES_KEY), "an omitted call shows messages");
    assert_eq!(mark(&calls[full - 1]), None, "the newest complete call");
    assert_eq!(mark(&calls[full]).as_deref(), Some("omitted"), "the call recorded without messages");
    assert_eq!(mark(&calls[full + 1]).as_deref(), Some("partial"), "the call that left messages out");
    assert_eq!(round.attributes.number("gen_ai.usage.input_tokens"), Some((full + 2) as f64));
    assert!(calls.iter().all(|call| call.attributes.number("gen_ai.usage.input_tokens") == Some(1.0)));
    assert!(shown(&spans) <= AGENT_ROUND_MESSAGES_MAX_CHARS, "the round sends {} characters", shown(&spans));
}
