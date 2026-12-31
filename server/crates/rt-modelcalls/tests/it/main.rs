testmods::dir!("tests/it");

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use cruntime::{ModelCall, ModelMessage, ModelMessagePart, ModelMessageRole, Nullable, Type};
use jsjson::{Value, obj};
use rt_modelcalls::{Recorder, validate};

/// A secret of the fixtures' texts, which no record may hold.
const SECRET: &str = "fixture-source-secret";

/// A recorder whose clock advances by `step` each time it is read.
fn ticking(start: i64, step: i64) -> Arc<Recorder> {
    let now = AtomicI64::new(start);
    Arc::new(Recorder::new(move || now.fetch_add(step, Ordering::Relaxed) + step))
}

/// Records one call whose provider answered with a JSON response.
fn answer(recorder: &Arc<Recorder>, request: impl Into<Value>, response: impl Into<Value>, ok: bool) {
    let mut capture = recorder.begin(request.into().to_json().as_bytes());
    capture.streaming(false);
    capture.chunk(response.into().to_json().as_bytes());
    capture.end(ok);
}

fn request(input: Vec<Value>) -> Value {
    obj! { "model" => "fixture-only", "input" => input }.into()
}

fn completed(output: Vec<Value>, input_tokens: usize, output_tokens: usize) -> Value {
    let usage = obj! { "input_tokens" => input_tokens, "output_tokens" => output_tokens };
    obj! { "status" => "completed", "output" => output, "usage" => usage }.into()
}

fn said(role: &str, content: impl Into<Value>) -> Value {
    obj! { "role" => role, "content" => content.into() }.into()
}

/// A call of the shell tool that prints a file.
fn read_file(id: &str, path: &str) -> Value {
    let arguments = shell_arguments(path);
    obj! { "type" => "function_call", "call_id" => id, "name" => "shell", "arguments" => arguments }.into()
}

fn shell_arguments(path: &str) -> String {
    obj! { "command" => ["cat", path] }.to_json()
}

fn tool_answer(id: &str, output: impl Into<Value>) -> Value {
    obj! { "type" => "function_call_output", "call_id" => id, "output" => output.into() }.into()
}

fn part(kind: Type, length: usize) -> ModelMessagePart {
    ModelMessagePart { length: length as i64, ..ModelMessagePart::new(kind) }
}

fn text_message(role: ModelMessageRole, content: &str) -> ModelMessage {
    ModelMessage { role, parts: vec![part(Type::Text, content.len())] }
}

fn call_message(id: Option<&str>, name: &str, length: usize) -> ModelMessage {
    let call = ModelMessagePart {
        id: Nullable::or_null(id.map(str::to_owned)),
        name: Some(name.to_owned()),
        ..part(Type::ToolCall, length)
    };
    ModelMessage { role: ModelMessageRole::Assistant, parts: vec![call] }
}

fn answer_message(id: &str, length: usize) -> ModelMessage {
    let answer = ModelMessagePart { id: Nullable::Value(id.to_owned()), ..part(Type::ToolCallResponse, length) };
    ModelMessage { role: ModelMessageRole::Tool, parts: vec![answer] }
}

/// The call id of each message's first part.
fn ids(side: &[ModelMessage]) -> Vec<&str> {
    side.iter().map(|message| message.parts[0].id.get().expect("a call id").as_str()).collect()
}

fn assert_absent(calls: &[ModelCall], texts: &[&str]) {
    let records = jsjson::encode(calls).unwrap();
    for text in texts {
        assert!(!records.contains(text), "the records hold {text:?}: {records}");
    }
}

#[track_caller]
fn assert_valid(calls: &[ModelCall]) {
    if let Err(error) = validate(calls) {
        panic!("the recorded calls are not valid: {error}");
    }
}
