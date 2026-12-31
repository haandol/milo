use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use cruntime::{
    ModelCall, ModelCallEarlier, ModelMessage, ModelMessagePart, ModelMessagePartFile, ModelMessagePartFileChange,
    ModelMessageRole, OUTPUT_MAX_BYTES, Type,
};
use jsjson::{Value, arr, obj};
use rt_modelcalls::{
    CALL_MESSAGES_MAX, CALL_RECORD_MAX_BYTES, CALLS_MAX, CHANGED_FILES_MAX, PATH_MAX, Recorder, validate,
    without_messages,
};

use crate::{
    answer, answer_message, assert_absent, assert_valid, call_message, completed, part, said, text_message,
};

/// A Codex request: the conversation so far, with an earlier round's reasoning item sent back.
const REQUEST: &str = concat!(
    r#"{"model":"fixture-model","instructions":"You are Codex.","input":["#,
    r#"{"type":"message","role":"developer","content":[{"type":"input_text","text":"Follow AGENTS.md."}]},"#,
    r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the guide."}]},"#,
    r#"{"type":"reasoning","summary":[{"type":"summary_text","text":"hidden plan"}],"encrypted_content":"opaque-reasoning"},"#,
    r#"{"type":"function_call","call_id":"call-1","name":"shell","arguments":"{\"command\":[\"cat\",\"guide.md\"]}"},"#,
    r#"{"type":"function_call_output","call_id":"call-1","output":"Teh guide"}],"#,
    r#""tools":[{"type":"function","name":"shell"}],"stream":true}"#,
);

macro_rules! completed_response {
    () => {
        concat!(
            r#"{"id":"resp-1","model":"fixture-model","status":"completed","output":["#,
            r#"{"type":"reasoning","summary":[{"type":"summary_text","text":"hidden plan"}],"content":[]},"#,
            r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"<think>more hidden plan</think>I will fix the typo."}]},"#,
            r#"{"type":"function_call","call_id":"call-2","name":"apply_patch","arguments":"{\"patch\":\"...\"}"}],"#,
            r#""usage":{"input_tokens":120,"output_tokens":30,"total_tokens":150}}"#,
        )
    };
}

const EVENTS: &str = concat!(
    "event: response.created\r\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-1\"}}\r\n\r\n",
    "event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"I will\"}\r\n\r\n",
    "event: response.completed\r\ndata: {\"type\":\"response.completed\",\"response\":",
    completed_response!(),
    "}\r\n\r\n",
);

/// A recorder whose clock answers the given times in turn, then zero.
fn at(times: impl Into<VecDeque<i64>>) -> Arc<Recorder> {
    let times = Mutex::new(times.into());
    Arc::new(Recorder::new(move || times.lock().unwrap().pop_front().unwrap_or(0)))
}

#[test]
fn keeps_the_metadata_of_messages_tool_calls_and_usage_but_no_content_or_reasoning() {
    let expected = ModelCall {
        duration_ms: 750,
        failed: false,
        input: vec![
            text_message(ModelMessageRole::System, "Follow AGENTS.md."),
            text_message(ModelMessageRole::User, "Fix the guide."),
            call_message(Some("call-1"), "shell", r#"{"command":["cat","guide.md"]}"#.len()),
            answer_message("call-1", "Teh guide".len()),
        ],
        input_tokens: Some(120),
        model: "fixture-model".into(),
        output: vec![
            // The length is the text's without the reasoning written inline into it.
            text_message(ModelMessageRole::Assistant, "I will fix the typo."),
            call_message(Some("call-2"), "apply_patch", r#"{"patch":"..."}"#.len()),
        ],
        output_tokens: Some(30),
        started_at: 1_000,
        ..ModelCall::default()
    };
    // Piece edges fall inside events, line ends and characters alike.
    for size in 1..=9 {
        let recorder = at([1_000, 1_750]);
        let mut capture = recorder.begin(REQUEST.as_bytes());
        capture.streaming(true);
        EVENTS.as_bytes().chunks(size).for_each(|piece| capture.chunk(piece));
        capture.end(true);
        let calls = recorder.calls();
        assert_eq!(calls, std::slice::from_ref(&expected), "in pieces of {size} bytes");
        assert_absent(
            &calls,
            &[
                "hidden plan",
                "opaque-reasoning",
                "AGENTS.md",
                "Fix the guide",
                "guide.md",
                "Teh guide",
                "fix the typo",
                "...",
            ],
        );
        assert_valid(&calls);
    }
}

#[test]
fn a_character_split_between_pieces_counts_once_and_every_line_end_ends_a_line() {
    let event = |text: &str| {
        let output = arr![said("assistant", text)];
        let response = obj! { "output" => output, "usage" => obj! {} };
        obj! { "type" => "response.completed", "response" => response }.to_json()
    };
    for end in ["\n", "\r", "\r\n"] {
        for size in 1..=4 {
            let recorder = Arc::new(Recorder::default());
            let mut capture = recorder.begin(b"{}");
            capture.streaming(true);
            let stream = format!("event: response.completed{end}data: {}{end}{end}", event("é😀한"));
            stream.as_bytes().chunks(size).for_each(|piece| capture.chunk(piece));
            // A line feed after a carriage return belongs to it, so the last event ends once a byte follows.
            capture.chunk(b":");
            capture.end(true);
            let call = recorder.calls().remove(0);
            assert_eq!(
                call.output,
                [ModelMessage { role: ModelMessageRole::Assistant, parts: vec![part(Type::Text, 4)] }]
            );
            assert!(!call.failed);
        }
    }
}

#[test]
fn reads_a_json_response_and_records_a_refused_or_broken_call_as_failed_without_its_output() {
    let recorder = at([0, 10, 20, 25, 30, 40]);
    let mut whole = recorder.begin(REQUEST.replace(r#""stream":true"#, r#""stream":false"#).as_bytes());
    whole.streaming(false);
    completed_response!().as_bytes().chunks(5).for_each(|piece| whole.chunk(piece));
    whole.end(true);
    recorder.begin(REQUEST.as_bytes()).end(false);
    let mut broken = recorder.begin(REQUEST.as_bytes());
    broken.streaming(true);
    broken.chunk(&EVENTS.as_bytes()[..120]);
    broken.end(true);

    let calls = recorder.calls();
    let [answered, rejected, cut] = &calls[..] else { panic!("recorded {} calls", calls.len()) };
    assert!(!answered.failed);
    assert_eq!((answered.input_tokens, answered.output_tokens, answered.duration_ms), (Some(120), Some(30), 10));
    assert_eq!(answered.output.len(), 2);
    assert!(rejected.failed && rejected.output.is_empty());
    assert_eq!((rejected.input_tokens, rejected.output_tokens), (None, None));
    // The retried request repeats the answered call's request messages: it adds none and points to them.
    assert!(rejected.input.is_empty());
    assert_eq!(rejected.earlier, Some(ModelCallEarlier { call: 0, messages: 4 }));
    assert!(cut.failed && cut.output.is_empty() && cut.input.is_empty());
    assert_eq!(cut.earlier, Some(ModelCallEarlier { call: 1, messages: 4 }));
}

#[test]
fn the_tokens_of_a_json_response_count_though_its_end_was_not_read() {
    let recorder = Arc::new(Recorder::default());
    let mut cut = recorder.begin(REQUEST.as_bytes());
    cut.streaming(false);
    cut.chunk(completed_response!().as_bytes());
    cut.end(false);
    assert!(recorder.calls()[0].failed);
    assert_eq!(recorder.tokens(), (120, 30));
}

#[test]
fn an_event_that_cannot_be_read_ends_the_reading_of_its_stream() {
    let recorder = Arc::new(Recorder::default());
    let mut capture = recorder.begin(REQUEST.as_bytes());
    capture.streaming(true);
    capture.chunk(b"event: response.completed\ndata: {\"type\":\n\n");
    capture.chunk(EVENTS.as_bytes());
    capture.end(true);
    let call = &recorder.calls()[0];
    assert!(call.failed && call.output.is_empty() && call.input_tokens.is_none());
}

#[test]
fn a_request_that_cannot_be_read_is_recorded_without_its_messages() {
    let recorder = Arc::new(Recorder::default());
    for body in ["not json", "[]", "null", "{}"] {
        recorder.begin(body.as_bytes()).end(true);
    }
    for call in recorder.calls() {
        assert_eq!((call.model.as_str(), call.input.len(), call.earlier), ("undefined", 0, None));
    }
}

#[test]
fn is_bounded_in_messages_and_records_the_length_of_any_text() {
    let recorder = Arc::new(Recorder::default());
    let long = "s".repeat(100_000) + "é😀";
    for index in 0..3 {
        let notes = (0..CALL_MESSAGES_MAX + 3)
            .map(|item| said("user", format!("call {index} message {item}") + &"m".repeat(item)));
        let input: Value = notes.chain([crate::tool_answer("c", &long)]).collect();
        recorder.begin(obj! { "model" => "fixture-model", "input" => input }.to_json().as_bytes()).end(false);
    }
    let calls = recorder.calls();
    assert_eq!(calls.len(), 3);
    // Of each call, the latest request messages are kept: its first kept message is its fifth.
    assert_eq!(calls[0].input[0].parts[0].length as usize, "call 0 message 4".len() + 4);
    for call in &calls {
        assert_eq!(call.input.len(), CALL_MESSAGES_MAX);
        // A call that added more messages than one record keeps says how many of its oldest it left out.
        assert_eq!(call.dropped, Some(4));
    }
    // A text of any length is recorded by its length in UTF-16 code units, and never itself.
    assert_eq!(calls[0].input[CALL_MESSAGES_MAX - 1].parts[0].length, 100_000 + 3);
    assert_absent(&calls, &["sss", "call 0 message"]);
    assert_valid(&calls);
}

#[test]
fn records_only_the_messages_each_call_added_and_the_earlier_call_that_holds_the_rest() {
    let recorder = at([0, 10, 20, 30, 40, 50, 60, 70]);
    let call = |input: Vec<Value>, output: Vec<Value>, ok: bool| {
        answer(&recorder, obj! { "model" => "fixture-model", "input" => input }, completed(output, 1, 1), ok);
    };
    let developer = said("developer", "Follow AGENTS.md.");
    let user = said("user", "Fix the guide.");
    let read = crate::read_file("call-1", "guide.md");
    let done = said("assistant", arr![obj! { "type" => "output_text", "text" => "Fixed." }]);
    let reasoning: Value =
        obj! { "type" => "reasoning", "summary" => Vec::<Value>::new(), "encrypted_content" => "opaque" }.into();
    call(vec![developer.clone(), user.clone()], vec![reasoning.clone(), read.clone()], true);
    // Codex sends the conversation again with the tool's answer, and the reasoning item it was given back.
    let tool_answer = crate::tool_answer("call-1", "Teh guide");
    call(vec![developer.clone(), user, reasoning, read, tool_answer], vec![done], true);
    // A request that rewrote its history, as a compaction does, shares only its beginning with the last call.
    let summary = said("user", "Summary: the guide is fixed.");
    call(vec![developer.clone(), summary.clone()], vec![], false);
    // The last call adds and answers more messages than one record keeps. Each note has its own length, which tells
    // the recorded messages apart.
    let notes = 1..=CALL_MESSAGES_MAX + 2;
    let side = |role: &str| notes.clone().map(|length| said(role, "n".repeat(length))).collect::<Vec<_>>();
    call([vec![developer, summary], side("user")].concat(), side("assistant"), true);

    let calls = recorder.calls();
    let [first, second, rewritten, many] = &calls[..] else { panic!("recorded {} calls", calls.len()) };
    let roles: Vec<_> = first.input.iter().map(|message| message.role).collect();
    assert_eq!(roles, [ModelMessageRole::System, ModelMessageRole::User]);
    assert_eq!(first.earlier, None);
    assert_eq!(second.input, [answer_message("call-1", 9)]);
    // The first call's request and its tool call: three messages.
    assert_eq!(second.earlier, Some(ModelCallEarlier { call: 0, messages: 3 }));
    assert_eq!(second.output, [text_message(ModelMessageRole::Assistant, "Fixed.")]);
    assert_eq!(second.dropped, None);
    assert_eq!(rewritten.input, [text_message(ModelMessageRole::User, "Summary: the guide is fixed.")]);
    assert_eq!(rewritten.earlier, Some(ModelCallEarlier { call: 1, messages: 1 }));
    assert!(rewritten.failed);
    assert_eq!(many.earlier, Some(ModelCallEarlier { call: 2, messages: 2 }));
    assert_eq!(many.dropped, Some(4));
    for side in [&many.input, &many.output] {
        let lengths: Vec<_> = side.iter().map(|message| message.parts[0].length as usize).collect();
        assert_eq!(lengths, notes.clone().skip(2).collect::<Vec<_>>());
    }
    assert_absent(&calls, &["opaque", "nnn", "Summary"]);
    assert_valid(&calls);
}

#[test]
fn reports_no_call_of_a_round_that_made_more_calls_than_any_output_could_hold() {
    // A record without messages, at its longest, fits its bound, so that many fill half an output at most.
    const MAX_SAFE: i64 = (1 << 53) - 1;
    let longest = ModelCall {
        dropped: Some(MAX_SAFE),
        duration_ms: 480 * 60 * 1000,
        earlier: Some(ModelCallEarlier { call: CALLS_MAX as i64 - 1, messages: MAX_SAFE }),
        failed: false,
        input_tokens: Some(MAX_SAFE),
        messages_omitted: Some(true),
        model: "\u{1}".repeat(200),
        output_tokens: Some(MAX_SAFE),
        started_at: MAX_SAFE,
        ..ModelCall::default()
    };
    assert!(jsjson::encode(&longest).unwrap().len() <= CALL_RECORD_MAX_BYTES);
    const { assert!(CALLS_MAX * CALL_RECORD_MAX_BYTES <= OUTPUT_MAX_BYTES / 2) };
    let recorder = Arc::new(Recorder::default());
    let call = || {
        let mut capture = recorder.begin(br#"{"model":"fixture-model","input":[]}"#);
        capture.chunk(br#"{"usage":{"input_tokens":2,"output_tokens":1}}"#);
        capture.end(true);
    };
    (0..CALLS_MAX).for_each(|_| call());
    assert_eq!(recorder.calls().len(), CALLS_MAX);
    call();
    assert_eq!(recorder.calls(), []);
    call();
    assert_eq!(recorder.calls(), []);
    // Their tokens still count.
    assert_eq!(recorder.tokens(), (2 * (CALLS_MAX as i64 + 2), CALLS_MAX as i64 + 2));
}

fn contract_call() -> ModelCall {
    ModelCall {
        duration_ms: 2,
        failed: false,
        input: vec![text_message(ModelMessageRole::User, "hello")],
        input_tokens: Some(3),
        model: "fixture-model".into(),
        output: vec![call_message(None, "shell", 2)],
        started_at: 1,
        ..ModelCall::default()
    }
}

#[test]
fn accepts_bounded_model_call_records() {
    let call = contract_call();
    let bare = without_messages(&call);
    assert_eq!((bare.input.len(), bare.output.len(), bare.messages_omitted), (0, 0, Some(true)));
    let silent = ModelCall { input: vec![], output: vec![], ..call.clone() };
    assert_eq!(without_messages(&silent), silent);
    let continued =
        ModelCall { earlier: Some(ModelCallEarlier { call: 0, messages: 3 }), dropped: Some(2), ..call.clone() };
    for calls in [vec![], vec![call.clone()], vec![bare.clone(), call], vec![bare, continued]] {
        assert_valid(&calls);
    }
}

#[test]
fn rejects_reasoning_parts_and_records_past_their_bounds() {
    let call = contract_call();
    let answering = |part: ModelMessagePart| {
        vec![ModelCall {
            output: vec![ModelMessage { role: ModelMessageRole::Assistant, parts: vec![part] }],
            ..call.clone()
        }]
    };
    let patch = |count: usize, path: &str| {
        let file = ModelMessagePartFile {
            path: path.to_owned(),
            added: 1,
            ..ModelMessagePartFile::new(ModelMessagePartFileChange::Update)
        };
        let part = ModelMessagePart {
            files: Some(vec![file; count]),
            ..call_message(None, "apply_patch", 0).parts.remove(0)
        };
        answering(part)
    };
    let earlier = |call: i64, messages: i64| ModelCall {
        earlier: Some(ModelCallEarlier { call, messages }),
        ..contract_call()
    };
    let cases = [
        ("too many calls", vec![call.clone(); CALLS_MAX + 1]),
        ("negative length", answering(ModelMessagePart { length: -1, ..ModelMessagePart::new(Type::Text) })),
        ("too many files", patch(CHANGED_FILES_MAX + 1, "a.txt")),
        ("path too long", patch(1, &"p".repeat(PATH_MAX + 1))),
        ("empty path", patch(1, "")),
        ("exit code range", {
            let answer = answer_message("c", 0).parts.remove(0);
            answering(ModelMessagePart { exit_code: Some(1 << 33), ..answer })
        }),
        (
            "too many messages",
            vec![ModelCall { input: vec![call.input[0].clone(); CALL_MESSAGES_MAX + 1], ..call.clone() }],
        ),
        // A call marked as without messages carries none.
        ("omitted with messages", vec![ModelCall { messages_omitted: Some(true), ..call.clone() }]),
        // A call's earlier messages are in an earlier call of the round.
        ("earlier is itself", vec![earlier(0, 1)]),
        ("earlier is later", vec![call.clone(), earlier(1, 1)]),
        ("earlier with nothing", vec![call.clone(), earlier(0, 0)]),
    ];
    for (name, calls) in cases {
        assert!(validate(&calls).is_err(), "{name} is accepted");
    }
    // The records cannot state a reasoning part, and the contract refuses one.
    let calls = jsjson::encode(&[call]).unwrap();
    assert!(cruntime::validate("modelCalls", calls.as_bytes()).is_ok());
    assert!(
        cruntime::validate("modelCalls", calls.replace(r#""type":"text""#, r#""type":"reasoning""#).as_bytes())
            .is_err()
    );
}
