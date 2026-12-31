//! What Codex reports: the final answer and usage of a one-shot invocation's JSON event stream, a thread's absolute
//! token totals, and its account rate limits.
//!
//! The output is untrusted: a count is read only from a non-negative safe integer, and streamed reasoning and what a
//! tool says of itself are ignored.

use cruntime::{RuntimeWorkResultRateLimits, RuntimeWorkResultRateLimitsWindow, RuntimeWorkResultUsage};
use jsjson::Value;

/// What a one-shot invocation returned.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Output {
    /// The text of its last agent message; empty when there was none.
    pub text: String,
    /// The usage of its last turn that reported a valid one.
    pub usage: Option<RuntimeWorkResultUsage>,
}

/// Reads a one-shot invocation's JSON event lines and keeps only the final answer and usage. A blank or malformed line,
/// and any event other than a completed agent message with text or a completed turn whose usage holds two counts, is
/// ignored.
pub fn parse(output: &str) -> Output {
    let mut found = Output::default();
    for event in output.split('\n').filter_map(|line| jsjson::parse(line).ok()) {
        if is(event.member("type"), "item.completed") {
            let item = event.member("item");
            if is(item.member("type"), "agent_message")
                && let Some(text) = text(item.member("text"))
            {
                found.text = text;
            }
        } else if is(event.member("type"), "turn.completed")
            && let Some(usage) = turn_usage(event.member("usage"))
        {
            found.usage = Some(usage);
        }
    }
    found
}

fn turn_usage(usage: &Value) -> Option<RuntimeWorkResultUsage> {
    let input_tokens = count(usage.member("input_tokens"))?;
    Some(RuntimeWorkResultUsage {
        input_tokens,
        output_tokens: count(usage.member("output_tokens"))?,
        cached_input_tokens: cached_part(usage.member("cached_input_tokens"), input_tokens),
        ..RuntimeWorkResultUsage::default()
    })
}

/// Whether the value is this text.
pub(crate) fn is(value: &Value, text: &str) -> bool {
    value.as_js().is_some_and(|value| value == text)
}

/// The value when it is a text.
pub(crate) fn text(value: &Value) -> Option<String> {
    value.as_js().map(|text| text.well_formed().into_owned())
}

/// The largest integer a double represents exactly, and so every smaller one.
const MAX_SAFE_INTEGER: f64 = ((1_i64 << 53) - 1) as f64;

/// The value as a count: a non-negative safe integer.
fn count(value: &Value) -> Option<i64> {
    let number = value.as_number()?;
    (number.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&number)).then_some(number as i64)
}

/// The cached part of an input, which counts only as a part of it.
fn cached_part(value: &Value, input: i64) -> Option<i64> {
    count(value).filter(|cached| *cached <= input)
}

/// The absolute token totals of one Codex thread, as `thread/tokenUsage/updated` reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThreadTokenTotals {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub total_tokens: i64,
    /// The part of the input the thread reported as cached; None when it reported none, or one that is no count or
    /// exceeds the input.
    pub cached_input_tokens: Option<i64>,
}

impl ThreadTokenTotals {
    /// Reads the totals from the `total` of a notification's `tokenUsage`; None when the report is malformed. What it
    /// says of the last response is ignored: only the thread's totals are counted.
    pub fn read(token_usage: &Value) -> Option<ThreadTokenTotals> {
        let total = token_usage.member("total");
        let input_tokens = count(total.member("inputTokens"))?;
        Some(ThreadTokenTotals {
            input_tokens,
            output_tokens: count(total.member("outputTokens"))?,
            total_tokens: count(total.member("totalTokens"))?,
            cached_input_tokens: cached_part(total.member("cachedInputTokens"), input_tokens),
        })
    }

    /// What is counted once a later report arrived. Totals only grow, so it is the largest report seen: a repeated or
    /// older one adds nothing, and the sum of the increments equals the last report.
    pub fn fold(self, report: ThreadTokenTotals) -> ThreadTokenTotals {
        let input_tokens = self.input_tokens.max(report.input_tokens);
        ThreadTokenTotals {
            input_tokens,
            output_tokens: self.output_tokens.max(report.output_tokens),
            total_tokens: self.total_tokens.max(report.total_tokens),
            // The cached input grows with the input and stays a part of it.
            cached_input_tokens: self
                .cached_input_tokens
                .max(report.cached_input_tokens)
                .map(|cached| cached.min(input_tokens)),
        }
    }
}

/// The most UTF-16 units of a limit's name that a window's name begins with.
const LIMIT_NAME_UNITS: usize = 90;

/// The windows a snapshot keeps.
const WINDOWS: usize = 16;

/// Merges a sparse `account/rateLimits/updated` snapshot into the latest one. An update that is no object changes
/// nothing. Each window is named after the update's limit name, else its limit id, else `codex`, and the window's key;
/// the windows the update carries replace those of the same name in their place, and new ones follow. A used share is
/// clamped to 0-100 and a window without a finite one is skipped; reset times arrive in seconds and are kept in
/// milliseconds. The latest 16 windows are kept, and a snapshot without any window is not recorded.
pub fn merge_rate_limits(
    previous: Option<RuntimeWorkResultRateLimits>,
    update: &Value,
    observed_at: i64,
) -> Option<RuntimeWorkResultRateLimits> {
    // An array is an object without any of these members.
    if !matches!(update, Value::Object(_) | Value::Array(_)) {
        return previous;
    }
    let limit = ["limitName", "limitId"]
        .into_iter()
        .find_map(|key| text(update.member(key)).filter(|name| !name.is_empty()))
        .unwrap_or_else(|| "codex".to_owned());
    let mut windows = previous.map(|snapshot| snapshot.windows).unwrap_or_default();
    for key in ["primary", "secondary"] {
        let window = update.member(key);
        let Some(used) = window.member("usedPercent").as_number().filter(|used| used.is_finite()) else { continue };
        let window = RuntimeWorkResultRateLimitsWindow {
            name: format!("{}.{key}", prefix(&limit, LIMIT_NAME_UNITS)),
            used_percent: Some(used.clamp(0.0, 100.0)),
            window_minutes: count(window.member("windowDurationMins")),
            resets_at: count(window.member("resetsAt"))
                .and_then(|seconds| seconds.checked_mul(1000))
                .filter(|milliseconds| *milliseconds <= MAX_SAFE_INTEGER as i64),
        };
        match windows.iter_mut().find(|recorded| recorded.name == window.name) {
            Some(recorded) => *recorded = window,
            None => windows.push(window),
        }
    }
    windows.drain(..windows.len().saturating_sub(WINDOWS));
    (!windows.is_empty()).then_some(RuntimeWorkResultRateLimits { observed_at, windows })
}

/// The first UTF-16 units of a text; a character the limit would split is left out whole.
fn prefix(text: &str, units: usize) -> &str {
    let mut counted = 0;
    let end = text.char_indices().find(|(_, character)| {
        counted += character.len_utf16();
        counted > units
    });
    end.map_or(text, |(end, _)| &text[..end])
}
