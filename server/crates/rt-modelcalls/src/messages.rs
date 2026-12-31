//! The messages of a request or a response as metadata.

use std::borrow::Cow;
use std::sync::LazyLock;

use cruntime::{ModelMessage, ModelMessagePart, ModelMessageRole, Nullable, Type};
use jsjson::{JsStr, Object, Value};
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::record::MESSAGE_PARTS_MAX;
use crate::tools::{changed_files, exit_code};

/// Reasoning a model writes inline into its text, with its tags, up to its closing tag or the end of the text. Tag
/// names match in either ASCII case.
static INLINE_REASONING: LazyLock<Regex> = LazyLock::new(|| {
    let tag = |name: &str| format!("(?i-u:<{name}>)(?s:.*?)(?:(?i-u:</{name}>)|$)");
    Regex::new(&["think", "thinking", "reasoning"].map(tag).join("|")).expect("a valid pattern")
});

/// The most code units of a model's name, a tool's name or a call's identifier.
const LABEL_MAX: usize = 200;

/// Identifies a message by the content it was read from, so a later request that repeats it is known without keeping
/// its content.
pub(crate) type Fingerprint = [u8; 32];

/// One recorded message.
pub(crate) struct Item {
    pub message: ModelMessage,
    pub fingerprint: Fingerprint,
}

/// The recorded messages of a list of Responses API items; anything but a list has none.
pub(crate) fn messages(items: &Value) -> Vec<Item> {
    items.as_array().unwrap_or_default().iter().filter_map(item).collect()
}

/// One Responses API item as a message with the OpenTelemetry GenAI roles and parts. Reasoning items, hosted tool items
/// and anything else are not recorded.
fn item(value: &Value) -> Option<Item> {
    let item = value.as_object()?;
    let kind = match item.member("type") {
        kind if kind.is_nullish() && item.truthy("role") => "message",
        kind => kind.as_js()?.to_str()?,
    };
    match kind {
        "message" => said(item),
        "function_call" => Some(tool_call(item, "arguments", "tool")),
        "custom_tool_call" => Some(tool_call(item, "input", "tool")),
        "local_shell_call" => Some(tool_call(item, "action", "local_shell")),
        "function_call_output" | "custom_tool_call_output" | "local_shell_call_output" => Some(tool_answer(item)),
        _ => None,
    }
}

/// What a person, the instructions or the model said, by its texts; None when it said nothing.
fn said(item: &Object) -> Option<Item> {
    let role = match item.string("role")?.to_str()? {
        "assistant" => ModelMessageRole::Assistant,
        "user" => ModelMessageRole::User,
        "system" | "developer" => ModelMessageRole::System,
        _ => return None,
    };
    let texts = content_texts(item.member("content"));
    if texts.is_empty() {
        return None;
    }
    let part = |text: &String| ModelMessagePart { length: length(text), ..ModelMessagePart::new(Type::Text) };
    let parts = texts.iter().take(MESSAGE_PARTS_MAX).map(part).collect();
    let content = std::iter::once(role.as_str()).chain(texts.iter().map(String::as_str));
    Some(Item { message: ModelMessage { role, parts }, fingerprint: fingerprint(content) })
}

/// A call of a tool. `field` holds its arguments, and `unnamed` is the name of a tool the item does not name.
fn tool_call(item: &Object, field: &str, unnamed: &str) -> Item {
    let raw = item.member(field);
    let arguments = serialized(raw);
    let id = call_id(item);
    let name = label(item.member("name")).unwrap_or_else(|| unnamed.to_owned());
    let fingerprint = fingerprint(["assistant", "call", id.as_deref().unwrap_or_default(), &name, &arguments]);
    let changed = changed_files(raw, &arguments);
    let part = ModelMessagePart {
        length: length(&arguments),
        files: (!changed.listed.is_empty()).then_some(changed.listed),
        id: Nullable::or_null(id),
        name: Some(name),
        omitted_files: (changed.omitted > 0).then_some(changed.omitted),
        ..ModelMessagePart::new(Type::ToolCall)
    };
    Item { message: ModelMessage { role: ModelMessageRole::Assistant, parts: vec![part] }, fingerprint }
}

/// What a tool answered.
fn tool_answer(item: &Object) -> Item {
    let raw = item.member("output");
    let output = tool_output(raw);
    let id = call_id(item);
    let fingerprint = fingerprint(["tool", "answer", id.as_deref().unwrap_or_default(), &output]);
    let part = ModelMessagePart {
        length: length(&output),
        id: Nullable::or_null(id),
        exit_code: exit_code(raw, &output),
        ..ModelMessagePart::new(Type::ToolCallResponse)
    };
    Item { message: ModelMessage { role: ModelMessageRole::Tool, parts: vec![part] }, fingerprint }
}

/// The texts of a message's content; images, files and reasoning text are not read.
fn content_texts(content: &Value) -> Vec<String> {
    let part_text = |part: &Value| match part.member("type").as_js()?.to_str()? {
        "input_text" | "output_text" | "text" => spoken(part.member("text")),
        "refusal" => spoken(part.member("refusal")),
        _ => None,
    };
    match content {
        Value::Array(parts) => parts.iter().filter_map(part_text).collect(),
        content => spoken(content).into_iter().collect(),
    }
}

/// A text without the reasoning written inline into it; None when nothing is left or it is no text.
fn spoken(value: &Value) -> Option<String> {
    let text = value.as_js()?.well_formed();
    let text = INLINE_REASONING.replace_all(&text, "");
    (!text.is_empty()).then(|| text.into_owned())
}

/// What a tool answered as text: the texts of a list of parts, or its structured output as JSON.
fn tool_output(value: &Value) -> Cow<'_, str> {
    let Some(parts) = value.as_array() else {
        return serialized(value);
    };
    let texts = parts.iter().filter_map(|part| part.member("text").as_js()).filter(|text| !text.is_empty());
    texts.map(JsStr::well_formed).collect::<Vec<_>>().join("\n").into()
}

/// A value as text: a string as it is, nothing as empty, anything else as JSON.
fn serialized(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(text) => text.well_formed(),
        value if value.is_nullish() => Cow::Borrowed(""),
        value => value.to_json().into(),
    }
}

/// The identifier that joins a tool's call and its answer.
fn call_id(item: &Object) -> Option<String> {
    let id = item.member("call_id");
    label(if id.is_nullish() { item.member("id") } else { id })
}

/// A name or an identifier, cut to [`LABEL_MAX`]; None when it is empty or no string.
fn label(value: &Value) -> Option<String> {
    let text = value.as_js()?.well_formed();
    (!text.is_empty()).then(|| label_text(&text).to_owned())
}

/// The first characters of a text that fill at most [`LABEL_MAX`] code units. A character that would be cut in half is
/// left out, because half a surrogate pair is no text.
pub(crate) fn label_text(text: &str) -> &str {
    let mut units = 0;
    let cut = text.char_indices().find(|(_, character)| {
        units += character.len_utf16();
        units > LABEL_MAX
    });
    &text[..cut.map_or(text.len(), |(at, _)| at)]
}

pub(crate) fn length(text: &str) -> i64 {
    JsStr::new(text).length() as i64
}

fn fingerprint<'a>(content: impl IntoIterator<Item = &'a str>) -> Fingerprint {
    let mut hash = Sha256::new();
    for text in content {
        // The length in front keeps two contents apart whose texts only join to the same bytes.
        hash.update(text.len().to_le_bytes());
        hash.update(text);
    }
    hash.finalize().into()
}
