//! The recorder of one round and the capture of one call.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cruntime::{ModelCall, ModelCallEarlier, ModelMessage};
use jsjson::{JsStr, Syntax, Value};

use crate::messages::{Fingerprint, Item, label_text, messages};
use crate::record::{CALL_MESSAGES_MAX, CALLS_MAX};
use crate::stream::{Decoder, Events};

/// The runtime's service capacity for one round's active time, in milliseconds.
const MAX_ACTIVE_MS: i64 = domain::FACTORY_MAX_ACTIVE_MINUTES * 60 * 1000;

const COMPLETED: &str = "response.completed";

/// The events that end a streamed response, each of which carries it.
const TERMINAL: [&str; 3] = [COMPLETED, "response.incomplete", "response.failed"];

/// Records the model calls of one round as the trusted gateway forwards them, as metadata only.
///
/// A request that begins with the conversation of the latest recorded call (its request, then its response) records only
/// the messages after it, and `earlier` names that call; the conversation is known by its messages' fingerprints, never
/// by their content. Each side of a call, the messages it added and its response, keeps at most [`CALL_MESSAGES_MAX`]
/// messages, the latest, and counts the others as `dropped`. A round of more than [`CALLS_MAX`] calls, more than an
/// output holds, reports none.
pub struct Recorder {
    now: Box<dyn Fn() -> i64 + Send + Sync>,
    round: Mutex<Round>,
}

#[derive(Default)]
struct Round {
    calls: Vec<ModelCall>,
    overflowed: bool,
    /// The fingerprints of the latest recorded call's request messages and then its response.
    conversation: Vec<Fingerprint>,
    /// What every call reported, kept even once the calls overflow.
    input_tokens: i64,
    output_tokens: i64,
}

impl Default for Recorder {
    fn default() -> Recorder {
        Recorder::new(base::system_now)
    }
}

impl Recorder {
    /// A recorder whose calls are timed by `now`, in milliseconds since the Unix epoch.
    pub fn new(now: impl Fn() -> i64 + Send + Sync + 'static) -> Recorder {
        Recorder { now: Box::new(now), round: Mutex::default() }
    }

    fn round(&self) -> MutexGuard<'_, Round> {
        self.round.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts recording the call whose request body, the JSON the gateway forwards, is `body`. A request that cannot be
    /// read is recorded without its messages.
    pub fn begin(self: &Arc<Recorder>, body: &[u8]) -> Capture {
        let started_at = (self.now)();
        let request = jsjson::parse_bytes(body).unwrap_or_default();
        let mut added = messages(request.member("input"));
        let conversation: Vec<Fingerprint> = added.iter().map(|item| item.fingerprint).collect();
        let earlier = self.round().repeated(&conversation);
        // The messages the request repeats from the latest call's conversation are that call's, not this one's.
        added.drain(..earlier.as_ref().map_or(0, |earlier| earlier.messages as usize));
        let (input, dropped) = latest(added);
        Capture {
            recorder: self.clone(),
            model: label_text(&js::string(request.member("model")).well_formed()).to_owned(),
            started_at,
            conversation,
            input,
            earlier,
            dropped,
            reading: Reading::Whole(String::new()),
            decoder: Decoder::default(),
            answer: Answer::default(),
        }
    }

    /// The input and output tokens every ended call reported, however many calls there were.
    pub fn tokens(&self) -> (i64, i64) {
        let round = self.round();
        (round.input_tokens, round.output_tokens)
    }

    /// Every recorded call, oldest first.
    pub fn calls(&self) -> Vec<ModelCall> {
        self.round().calls.clone()
    }
}

impl Round {
    /// The latest call when `request` begins with messages of its conversation, and how many those are.
    fn repeated(&self, request: &[Fingerprint]) -> Option<ModelCallEarlier> {
        let shared =
            request.iter().zip(&self.conversation).take_while(|(message, earlier)| message == earlier).count();
        let call = self.calls.len().checked_sub(1)?;
        (shared > 0).then_some(ModelCallEarlier { call: call as i64, messages: shared as i64 })
    }

    fn add(&mut self, call: ModelCall, conversation: Vec<Fingerprint>) {
        self.input_tokens = self.input_tokens.saturating_add(call.input_tokens.unwrap_or(0));
        self.output_tokens = self.output_tokens.saturating_add(call.output_tokens.unwrap_or(0));
        if self.overflowed || self.calls.len() >= CALLS_MAX {
            self.overflowed = true;
            self.calls = Vec::new();
            self.conversation = Vec::new();
            return;
        }
        self.calls.push(call);
        // The next request that continues this conversation repeats these messages first.
        self.conversation = conversation;
    }
}

/// One call's response as it streams through the gateway; it never changes what the caller receives.
pub struct Capture {
    recorder: Arc<Recorder>,
    model: String,
    started_at: i64,
    /// The fingerprints of all of the request's messages.
    conversation: Vec<Fingerprint>,
    input: Vec<ModelMessage>,
    earlier: Option<ModelCallEarlier>,
    dropped: usize,
    decoder: Decoder,
    reading: Reading,
    answer: Answer,
}

/// How the response is read.
enum Reading {
    /// As one JSON text, once all of it is there.
    Whole(String),
    /// As server-sent events, each when it is complete.
    Events(Events),
    /// Not any more: an event could not be read.
    Broken,
}

/// What the provider's response said; nothing while there is none.
#[derive(Default)]
struct Answer {
    items: Vec<Item>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    completed: bool,
}

impl Capture {
    /// Sets whether the response is an event stream; it is known once the provider answered, before its first bytes.
    pub fn streaming(&mut self, stream: bool) {
        self.reading = if stream { Reading::Events(Events::default()) } else { Reading::Whole(String::new()) };
    }

    /// Reads the next bytes of the response.
    pub fn chunk(&mut self, bytes: &[u8]) {
        match &mut self.reading {
            Reading::Whole(body) => body.push_str(&self.decoder.read(bytes)),
            Reading::Events(events) => {
                for event in events.read(&self.decoder.read(bytes)) {
                    match read_event(&event) {
                        Ok(Some(answer)) => self.answer = answer,
                        Ok(None) => {}
                        Err(Syntax) => {
                            self.reading = Reading::Broken;
                            return;
                        }
                    }
                }
            }
            Reading::Broken => {}
        }
    }

    /// Records the call; `ok` is false when the provider refused the call or its answer was not read to its end. A stream
    /// whose last event said that the response is complete is complete all the same: a client that has that event may go
    /// away at once. What a failed call says of its tokens counts too.
    pub fn end(mut self, ok: bool) {
        if let Reading::Whole(body) = &mut self.reading {
            body.push_str(&self.decoder.end());
            self.answer = read_body(body).unwrap_or_default();
            self.answer.completed &= ok;
        }
        let answer = self.answer;
        let mut conversation = self.conversation;
        conversation.extend(answer.items.iter().map(|item| item.fingerprint));
        // Like the messages a request added, a response keeps its latest ones: its last tool calls and answer.
        let (output, dropped) = latest(answer.items);
        let dropped = self.dropped + dropped;
        let call = ModelCall {
            dropped: (dropped > 0).then_some(dropped as i64),
            duration_ms: (self.recorder.now)().saturating_sub(self.started_at).clamp(0, MAX_ACTIVE_MS),
            earlier: self.earlier,
            failed: !answer.completed,
            input: self.input,
            input_tokens: answer.input_tokens,
            messages_omitted: None,
            model: self.model,
            output,
            output_tokens: answer.output_tokens,
            started_at: self.started_at,
        };
        self.recorder.round().add(call, conversation);
    }
}

impl Answer {
    fn read(response: &Value, completed: bool) -> Answer {
        let usage = response.member("usage");
        Answer {
            items: messages(response.member("output")),
            input_tokens: count(usage.member("input_tokens")),
            output_tokens: count(usage.member("output_tokens")),
            completed,
        }
    }
}

/// The response of a call that was not streamed; one that states no status is complete.
fn read_body(body: &str) -> Option<Answer> {
    let response = jsjson::parse(body).ok().filter(|response| !response.is_null())?;
    let completed = match response.member("status") {
        Value::Undefined => true,
        status => status.as_js().is_some_and(|status| status == "completed"),
    };
    Some(Answer::read(&response, completed))
}

/// Reads one server-sent event: a terminal one carries the response, and any other says nothing that is recorded.
fn read_event(event: &str) -> Result<Option<Answer>, Syntax> {
    let mut name = "";
    let mut data = Vec::new();
    for line in event.split('\n') {
        if let Some(value) = line.strip_prefix("event:") {
            name = JsStr::new(value).trim().to_str().unwrap_or_default();
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push(value.strip_prefix(' ').unwrap_or(value));
        }
    }
    let data = data.join("\n");
    let may_end = if name.is_empty() { data.contains("\"response.") } else { TERMINAL.contains(&name) };
    if !may_end || data.is_empty() || data == "[DONE]" {
        return Ok(None);
    }
    let event = jsjson::parse(&data)?;
    if event.is_null() {
        return Err(Syntax);
    }
    let kind = event.member("type").as_js().and_then(JsStr::to_str).filter(|kind| TERMINAL.contains(kind));
    let response = event.member("response");
    Ok(kind.filter(|_| response.truthy()).map(|kind| Answer::read(response, kind == COMPLETED)))
}

/// The last [`CALL_MESSAGES_MAX`] messages of a side, and how many came before them.
fn latest(mut side: Vec<Item>) -> (Vec<ModelMessage>, usize) {
    let dropped = side.len().saturating_sub(CALL_MESSAGES_MAX);
    (side.drain(dropped..).map(|item| item.message).collect(), dropped)
}

/// A token count the provider reported: a non-negative safe integer.
fn count(value: &Value) -> Option<i64> {
    const MAX_SAFE_INTEGER: f64 = ((1_i64 << 53) - 1) as f64;
    let number = value.as_number()?;
    (number.trunc() == number && (0.0..=MAX_SAFE_INTEGER).contains(&number)).then_some(number as i64)
}
