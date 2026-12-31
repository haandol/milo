use std::sync::LazyLock;

use cruntime::{EEncoding, FactoryDefinition, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use cstore::{DevelopmentCheck, FactoryGoal, FileChange};
use jsjson::{JsStr, JsString, Object, Value};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// What the definition, change and request rules answered for fixed inputs, and how every definition text of these tests
/// was read.
pub static LOOP: LazyLock<Value> = LazyLock::new(|| recorded("typescript-loop.json"));

/// What the batch, point and bundle rules answered for fixed inputs.
pub static FACTORY_LOOP: LazyLock<Value> = LazyLock::new(|| recorded("typescript-factory-loop.json"));

fn recorded(name: &str) -> Value {
    let path = format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"));
    #[expect(clippy::disallowed_methods, reason = "a test reads its recording")]
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    jsjson::parse_bytes(&bytes).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// The recorded cases under a name.
pub fn cases<'a>(recording: &'a Value, name: &str) -> &'a [Value] {
    let cases = recording.member(name).as_array().unwrap_or_else(|| panic!("no recorded {name}"));
    assert!(!cases.is_empty(), "no recorded {name}");
    cases
}

pub fn decode<T: DeserializeOwned>(value: &Value) -> T {
    jsjson::from_value(value.clone()).unwrap_or_else(|error| panic!("{}: {error}", value.to_json()))
}

/// A recorded record that states only what its rule reads, with the members of `others` it leaves out.
pub fn completed<T: DeserializeOwned>(value: &Value, others: Object) -> T {
    decode(&over(value, others))
}

/// `value` with the members of `others` it leaves out.
pub fn over(value: &Value, mut others: Object) -> Value {
    let stated = value.as_object().unwrap_or_else(|| panic!("no record: {}", value.to_json()));
    others.extend(stated.clone());
    others.into()
}

/// A recorded text as a contract holds it.
pub fn text(value: &Value) -> String {
    value.as_js().unwrap_or_else(|| panic!("no text: {}", value.to_json())).well_formed().into_owned()
}

/// The JSON of a value with every object's members sorted: a record's key order is not part of its meaning.
pub fn content(value: &impl Serialize) -> String {
    content_of(&jsjson::to_value(value).expect("a contract value is JSON"))
}

pub fn content_of(value: &Value) -> String {
    sorted(value).to_json()
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(members) => {
            let mut keys: Vec<&JsStr> = members.keys().collect();
            keys.sort();
            keys.into_iter().map(|key| (key, sorted(members.member(key)))).collect::<Object>().into()
        }
        _ => value.clone(),
    }
}

/// How a definition text was recorded to be read, with its body.
pub fn recorded_definition(text: &str, goal: FactoryGoal) -> (FactoryDefinition, JsString) {
    let parse = cases(&LOOP, "parses")
        .iter()
        .find(|parse| is(parse.member("text"), text) && is(parse.member("goal"), goal.as_str()))
        .unwrap_or_else(|| panic!("no recorded reading of {text}"));
    (
        decode(parse.member("definition")),
        parse.member("body").as_js().expect("a valid definition has a body").to_owned(),
    )
}

fn is(value: &Value, text: &str) -> bool {
    value.as_js().is_some_and(|value| value == text)
}

/// A factory definition file of front matter and a body.
pub fn definition(front: &str, body: &str) -> String {
    format!("---\n{front}\n---\n{body}\n")
}

/// The recorded base files of a repository.
pub fn base_file(path: &str) -> String {
    text(LOOP.member("baseFiles").member(path))
}

/// A complete snapshot of the recorded base files with `files` over them.
pub fn repository(files: &[(&str, &str)]) -> RuntimeSnapshot {
    let recorded = LOOP.member("baseFiles").as_object().expect("the base files");
    let kept = recorded.keys().map(JsStr::lossy).filter(|path| files.iter().all(|(other, _)| other != path));
    let kept: Vec<(String, String)> = kept.map(|path| (path.to_string(), base_file(&path))).collect();
    let mut snapshot = snapshot(files);
    snapshot.files.extend(kept.iter().map(|(path, content)| text_file(path, content)));
    snapshot
}

pub fn snapshot(files: &[(&str, &str)]) -> RuntimeSnapshot {
    RuntimeSnapshot {
        sha: "b".repeat(40),
        complete: true,
        files: files.iter().map(|(path, content)| text_file(path, content)).collect(),
    }
}

fn text_file(path: &str, content: &str) -> RuntimeSnapshotFile {
    RuntimeSnapshotFile {
        path: path.to_owned(),
        content: Some(content.to_owned()),
        ..RuntimeSnapshotFile::new(EEncoding::Utf8, RuntimeSnapshotFileKind::Text)
    }
}

/// A change that writes a file.
pub fn write(path: &str, content: &str) -> FileChange {
    FileChange { content: Some(content.to_owned()), ..remove(path) }
}

/// A change that removes a file.
pub fn remove(path: &str) -> FileChange {
    FileChange { content: None, encoding: cstore::EChangeEncoding::Utf8, executable: None, path: path.to_owned() }
}

/// A registered check that runs a command.
pub fn check(name: &str, command: &[&str]) -> DevelopmentCheck {
    DevelopmentCheck {
        name: name.to_owned(),
        command: command.iter().map(|part| (*part).to_owned()).collect(),
        ..DevelopmentCheck::default()
    }
}

pub fn strings(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}
