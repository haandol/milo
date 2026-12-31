//! What a run's record keeps of the use each of its rounds reported: tokens, the provider's rate-limit windows, and the
//! part of its execution allowance.

use base::Result;
use cstore::{RateLimitSnapshot, RateLimitSnapshotWindow, Run, Usage};
use ctx::Ctx;
use jsjson::{Object, Value, obj};
use platform::Context;
use records::{Entry, listed};
use rules::budget::{Used, used};
use work_domain::runs::{added_usage, replaces_rate_limits};

use crate::values::{or_null, text};

/// What the runs sharing the run's allowance used of it by now, live time included.
pub async fn used_allowance(ctx: &Ctx, context: &Context, run: &Run) -> Result<Used> {
    let runs = listed::<Run>(ctx, &*context.store, Some(&run.project_id)).await?;
    used(runs.iter().map(|other| &other.value), run, context.now() as f64)
}

/// The run's usage as its record keeps it after a round that reported `reported` (see [`added_usage`]); null when it
/// has none.
pub fn usage_after(run: &Run, reported: &Value) -> Value {
    Value::or_null(added_usage(run, reported_usage(reported).as_ref()).as_ref().map(usage_record))
}

/// The run's usage as its record keeps it after a round with the result.
///
/// A round that stalled or was interrupted before it reported any usage ended without a model result, which no token limit
/// can count: the run keeps the usage it recorded, rather than losing every earlier round's tokens and leaving the request's
/// usage unknown, which would let it start no more model work. Every other round adds what it reported (see
/// [`usage_after`]).
pub fn round_usage(run: &Entry<Run>, result: &Object) -> Value {
    let reported = result.member("usage");
    let ended_early = result.truthy("stalled") || result.truthy("interrupted");
    if ended_early && reported_usage(reported).is_none() {
        return or_null(run.object().member("usage"));
    }
    usage_after(&run.value, reported)
}

/// The newer of the run's rate-limit windows and the ones a round reported, as the run's record keeps them: its own as
/// they are, or the round's when they are of the types the runner reports and readable (see
/// [`replaces_rate_limits`]); null for none.
pub fn rate_limits_after(run: &Entry<Run>, reported: &Value) -> Value {
    match rate_limits(reported).filter(|reported| replaces_rate_limits(&run.value, reported)) {
        Some(reported) => rate_limits_record(&reported).into(),
        None => or_null(run.object().member("rateLimits")),
    }
}

/// A reported usage; None without the numbers of input and output tokens. Any other member that is no number is unknown.
fn reported_usage(value: &Value) -> Option<Usage> {
    let number = |key: &str| value.member(key).as_number();
    Some(Usage {
        input_tokens: number("inputTokens")?,
        output_tokens: number("outputTokens")?,
        total_tokens: number("totalTokens"),
        turns: number("turns"),
        cached_input_tokens: number("cachedInputTokens"),
    })
}

fn usage_record(usage: &Usage) -> Object {
    obj! {
        "inputTokens" => usage.input_tokens,
        "outputTokens" => usage.output_tokens,
        "totalTokens" => Value::or_undefined(usage.total_tokens),
        "turns" => Value::or_undefined(usage.turns),
        "cachedInputTokens" => Value::or_undefined(usage.cached_input_tokens),
    }
}

/// Reported rate-limit windows; None unless the observation time is a number and each window has a name and says of its
/// percentage, length and reset a number or null.
fn rate_limits(value: &Value) -> Option<RateLimitSnapshot> {
    let observed_at = value.member("observedAt").as_number()?;
    let windows = value.member("windows").as_array()?.iter().map(rate_window).collect::<Option<_>>()?;
    Some(RateLimitSnapshot { observed_at, windows })
}

fn rate_window(window: &Value) -> Option<RateLimitSnapshotWindow> {
    let number = |key: &str| match window.member(key) {
        Value::Null => Some(None),
        member => member.as_number().map(Some),
    };
    window.member("name").as_js()?;
    Some(RateLimitSnapshotWindow {
        name: text(window.member("name")),
        used_percent: number("usedPercent")?,
        window_minutes: number("windowMinutes")?,
        resets_at: number("resetsAt")?,
    })
}

fn rate_limits_record(limits: &RateLimitSnapshot) -> Object {
    let window = |window: &RateLimitSnapshotWindow| {
        obj! {
            "name" => &window.name,
            "usedPercent" => Value::or_null(window.used_percent),
            "windowMinutes" => Value::or_null(window.window_minutes),
            "resetsAt" => Value::or_null(window.resets_at),
        }
    };
    obj! { "observedAt" => limits.observed_at, "windows" => limits.windows.iter().map(window).collect::<Value>() }
}
