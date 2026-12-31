//! The metadata of the messages a model call added and answered, as its span keeps it: in the OpenTelemetry GenAI roles
//! and part types, without any text, tool argument or tool answer, only their lengths.

use cruntime::{ModelCall, ModelMessage, ModelMessagePart, ModelMessagePartFile, ModelMessageRole, Type};
use jsjson::{Object, Value, obj, stringify_string};

use super::chars;

// A model call's span carries each side's metadata in one attribute, so these bounds keep it far within the provider's
// size of a span. Characters are UTF-16 code units.

/// The most characters one message's metadata keeps as JSON; files a patch changes beyond it are only counted. A
/// message of the runtime's most parts fits it without files.
pub const AGENT_MESSAGE_MAX_CHARS: usize = 8_000;
/// The most characters of one side's attribute, the JSON of the messages it holds.
pub const AGENT_MESSAGES_MAX_CHARS: usize = 16_000;
/// The most characters of message attributes one round's agent trace sends, newest calls first; older calls' spans go
/// without messages and say so.
pub const AGENT_ROUND_MESSAGES_MAX_CHARS: usize = 8_000_000;
/// The most characters of JSON a tool call's id or name keeps once redacted.
const LABEL_MAX_CHARS: usize = 200;
/// The most characters of JSON a changed file's path keeps once redacted.
const PATH_MAX_CHARS: usize = 400;

/// What a tool call's file list adds to its message besides the files and the commas between them, with the count of the
/// files it leaves out at its longest, 16 digits. A count the call already had is measured twice, so a list always leaves
/// more room than the finish reason an answer gets later takes.
const FILES_ALLOWANCE: i64 = (r#","files":[]"#.len() + r#","omitted_files":"#.len() + 16) as i64;

/// The messages of one model call, each side as the JSON its attribute holds.
pub struct Exchange {
    pub input: String,
    pub output: String,
    /// Whether every message the call added and answered is shown.
    pub whole: bool,
}

/// What each call's span shows of its messages, None for one without: recorded so, or older than the calls that fill
/// [`AGENT_ROUND_MESSAGES_MAX_CHARS`].
pub fn exchanges(calls: &[ModelCall], redact: &dyn Fn(&str) -> String) -> Vec<Option<Exchange>> {
    let mut room = AGENT_ROUND_MESSAGES_MAX_CHARS;
    let newest_first = calls.iter().rev().map(|call| {
        if room == 0 || call.messages_omitted == Some(true) {
            return None;
        }
        let exchange = exchange(call, redact);
        let left = room.checked_sub(chars(&exchange.input) + chars(&exchange.output));
        room = left.unwrap_or(0);
        left.map(|_| exchange)
    });
    let mut exchanges: Vec<_> = newest_first.collect();
    exchanges.reverse();
    exchanges
}

fn exchange(call: &ModelCall, redact: &dyn Fn(&str) -> String) -> Exchange {
    let input = call.input.iter().map(|message| trace_message(message, redact)).collect();
    let answer = |message| {
        let traced = trace_message(message, redact);
        let finish_reason = if call.failed {
            "error"
        } else if traced.parts.iter().any(|part| matches!(part, TracedPart::ToolCall(_))) {
            "tool_call"
        } else {
            "stop"
        };
        TracedMessage { finish_reason: Some(finish_reason), ..traced }
    };
    let output = call.output.iter().map(answer).collect();
    let ((input, whole_input), (output, whole_output)) = (side(input), side(output));
    let whole = whole_input && whole_output && call.dropped.unwrap_or(0) == 0;
    Exchange { input, output, whole }
}

/// The JSON of one side's messages in conversation order, within [`AGENT_MESSAGES_MAX_CHARS`], and whether it holds all
/// of them. Only the oldest messages that do not fit are left out, so a side keeps its latest ones. A message without
/// parts shows nothing and is not listed.
fn side(messages: Vec<TracedMessage>) -> (String, bool) {
    let mut held = Vec::new();
    let mut length = "[]".len();
    let mut whole = true;
    for message in messages.iter().rev().filter(|message| !message.parts.is_empty()) {
        let text = message.json().to_json();
        length += chars(&text) + usize::from(!held.is_empty());
        if length > AGENT_MESSAGES_MAX_CHARS {
            whole = false;
            break;
        }
        held.push(text);
    }
    held.reverse();
    (format!("[{}]", held.join(",")), whole)
}

/// A message's metadata as the trace keeps it.
struct TracedMessage {
    role: ModelMessageRole,
    parts: Vec<TracedPart>,
    /// The response message's finish reason; a request message has none.
    finish_reason: Option<&'static str>,
}

/// The metadata of one part of a message: its length, and what identifies a tool call and its answer.
enum TracedPart {
    Text { length: i64 },
    ToolCall(ToolCall),
    ToolAnswer { id: Option<String>, length: i64, exit_code: Option<i64> },
}

struct ToolCall {
    id: Option<String>,
    name: String,
    length: i64,
    /// The files a patch changes, of which the first `listed` are shown and the others counted.
    files: Vec<ModelMessagePartFile>,
    listed: usize,
    /// How many more files the runtime left out of its record.
    omitted: i64,
}

impl TracedMessage {
    /// The message as its side's attribute holds it.
    fn json(&self) -> Object {
        let parts: Value = self.parts.iter().map(TracedPart::json).collect();
        obj! {
            "role" => self.role.as_str(),
            "parts" => parts,
            "finish_reason" => Value::or_undefined(self.finish_reason),
        }
    }
}

impl TracedPart {
    fn json(&self) -> Object {
        match self {
            TracedPart::Text { length } => obj! { "type" => "text", "length" => *length },
            TracedPart::ToolCall(call) => call.json(),
            TracedPart::ToolAnswer { id, length, exit_code } => obj! {
                "type" => "tool_call_response",
                "id" => Value::or_null(id.as_ref()),
                "length" => *length,
                "exit_code" => Value::or_undefined(*exit_code),
            },
        }
    }
}

impl ToolCall {
    fn json(&self) -> Object {
        let (listed, unlisted) = self.files.split_at(self.listed);
        let omitted = self.omitted.saturating_add(unlisted.len() as i64);
        let files = (!listed.is_empty()).then(|| listed.iter().map(file_json).collect::<Value>());
        obj! {
            "type" => "tool_call",
            "id" => Value::or_null(self.id.as_ref()),
            "name" => &self.name,
            "length" => self.length,
            "files" => Value::or_undefined(files),
            "omitted_files" => Value::or_undefined(Some(omitted).filter(|omitted| *omitted > 0)),
        }
    }
}

fn file_json(file: &ModelMessagePartFile) -> Object {
    obj! {
        "path" => &file.path,
        "change" => file.change.as_str(),
        "moved_to" => Value::or_undefined(file.moved_to.as_ref()),
        "added" => file.added,
        "removed" => file.removed,
    }
}

/// A message's metadata as the trace keeps it. Every tool call id, tool name and changed file path is redacted with the
/// project's secrets first and only then cut to its bound, so a cut never leaves part of a secret behind. A patch keeps
/// its files, in order, while the message stays within [`AGENT_MESSAGE_MAX_CHARS`]; the files past it are counted with
/// those the runtime left out.
fn trace_message(message: &ModelMessage, redact: &dyn Fn(&str) -> String) -> TracedMessage {
    let parts = message.parts.iter().map(|part| trace_part(part, redact)).collect();
    let mut traced = TracedMessage { role: message.role, parts, finish_reason: None };
    // Without room for its other parts a message lists no file.
    let mut room = AGENT_MESSAGE_MAX_CHARS as i64 - size(&traced.json());
    for part in &mut traced.parts {
        let TracedPart::ToolCall(call) = part else { continue };
        if !call.files.is_empty() {
            room -= FILES_ALLOWANCE;
        }
        while let Some(file) = call.files.get(call.listed) {
            room -= size(&file_json(file)) + 1;
            if room < 0 {
                return traced;
            }
            call.listed += 1;
        }
    }
    traced
}

fn trace_part(part: &ModelMessagePart, redact: &dyn Fn(&str) -> String) -> TracedPart {
    let label = |text: &String| cut(&redact(text), LABEL_MAX_CHARS);
    let path = |text: &String| cut(&redact(text), PATH_MAX_CHARS);
    let (length, id) = (part.length, part.id.get().map(label));
    match part.r#type {
        Type::Text => TracedPart::Text { length },
        Type::ToolCallResponse => TracedPart::ToolAnswer { id, length, exit_code: part.exit_code },
        Type::ToolCall => TracedPart::ToolCall(ToolCall {
            id,
            name: part.name.as_ref().map(label).unwrap_or_default(),
            length,
            files: part
                .files
                .iter()
                .flatten()
                .map(|file| ModelMessagePartFile {
                    path: path(&file.path),
                    moved_to: file.moved_to.as_ref().map(path),
                    ..*file
                })
                .collect(),
            listed: 0,
            omitted: part.omitted_files.unwrap_or(0),
        }),
    }
}

/// The characters of an object's JSON.
fn size(object: &Object) -> i64 {
    chars(&object.to_json()) as i64
}

/// The longest beginning of the text whose JSON form fits the bound.
fn cut(text: &str, bound: usize) -> String {
    let mut room = bound;
    let fits = |character: &char| {
        let left = room.checked_sub(quoted_chars(*character));
        room = left.unwrap_or(0);
        left.is_some()
    };
    text.chars().take_while(fits).collect()
}

/// The characters a character takes inside a JSON attribute.
fn quoted_chars(character: char) -> usize {
    chars(&stringify_string(character.encode_utf8(&mut [0; 4]))) - 2
}
