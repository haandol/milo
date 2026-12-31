use cruntime::{ModelCall, RuntimeError, RuntimeOutput};
use rt_modelcalls::without_messages;
use serde_json::json;

use crate::model_calls::with_model_calls;

const NO_LIMIT: i64 = 1_000_000;

fn call(started_at: i64) -> ModelCall {
    let call = json!({
        "model": "fixture-model", "startedAt": started_at, "durationMs": 2, "inputTokens": 3, "outputTokens": null,
        "failed": false,
        "input": [
            { "role": "user", "parts": [{ "type": "text", "length": 5 }] },
            {
                "role": "tool",
                "parts": [{ "type": "tool_call_response", "id": "call-1", "length": 40, "exitCode": 1 }],
            },
        ],
        "output": [{
            "role": "assistant",
            "parts": [{
                "type": "tool_call", "id": "call-1", "name": "apply_patch", "length": 120, "omittedFiles": 2,
                "files": [
                    { "path": "src/a.ts", "change": "update", "movedTo": "src/b.ts", "added": 3, "removed": 1 },
                ],
            }],
        }],
    });
    serde_json::from_value(call).unwrap()
}

fn output() -> RuntimeOutput {
    RuntimeOutput {
        version: 1,
        work_id: "work-001".to_owned(),
        input_digest: "a".repeat(64),
        revision: "b".repeat(40),
        active_ms: 10,
        terminated: true,
        error: Some(RuntimeError::Cancelled),
        ..RuntimeOutput::default()
    }
}

fn with(calls: &[ModelCall]) -> RuntimeOutput {
    RuntimeOutput { model_calls: Some(calls.to_vec()), ..output() }
}

fn size(output: &RuntimeOutput) -> i64 {
    jsjson::encode(output).unwrap().len() as i64
}

#[test]
fn an_output_takes_its_valid_calls_with_what_they_did() {
    let extended = with_model_calls(output(), vec![call(1)], NO_LIMIT);
    assert_eq!(extended, with(&[call(1)]));
    let written = jsjson::encode(&extended).unwrap();
    cruntime::validate("runtimeOutput", written.as_bytes()).unwrap();
    let written: serde_json::Value = serde_json::from_str(&written).unwrap();
    let file = json!({ "added": 3, "change": "update", "movedTo": "src/b.ts", "path": "src/a.ts", "removed": 1 });
    let part = json!({
        "length": 120, "type": "tool_call", "files": [file], "id": "call-1", "name": "apply_patch", "omittedFiles": 2,
    });
    assert_eq!(written["modelCalls"][0]["output"], json!([{ "parts": [part], "role": "assistant" }]));
}

#[test]
fn an_output_stays_as_it_is_without_a_valid_call() {
    assert_eq!(with_model_calls(output(), Vec::new(), NO_LIMIT), output());
    let unnamed = ModelCall { model: String::new(), ..call(1) };
    assert_eq!(with_model_calls(output(), vec![unnamed], NO_LIMIT), output());
    let mut negative = call(1);
    negative.output[0].parts[0].length = -1;
    assert_eq!(with_model_calls(output(), vec![call(1), negative], NO_LIMIT), output());
}

/// Messages give way first, those of the oldest calls before others, so that every call stays.
#[test]
fn the_messages_of_the_oldest_calls_give_way_first() {
    let calls: Vec<_> = (1..=5).map(call).collect();
    let bare: Vec<_> = calls.iter().map(without_messages).collect();
    for left_out in 0..=calls.len() {
        let expected = with(&[&bare[..left_out], &calls[left_out..]].concat());
        assert_eq!(with_model_calls(output(), calls.clone(), size(&expected)), expected, "{left_out}");
    }
    assert_eq!(with_model_calls(output(), calls, size(&with(&bare)) - 1), output());
    assert_eq!(with_model_calls(output(), vec![call(1)], size(&output()) + 10), output());
}
