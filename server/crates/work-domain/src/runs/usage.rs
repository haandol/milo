use cstore::{RateLimitSnapshot, Run, Usage};
use jsjson::JsStr;
use rules::budget::total_tokens;

/// The largest whole number a JSON number states exactly.
const COUNT_MAX: f64 = 9_007_199_254_740_991.0;

/// Whether a reported value is a plain count: a non-negative whole number a JSON number states exactly.
fn is_count(value: &f64) -> bool {
    (0.0..=COUNT_MAX).contains(value) && value.fract() == 0.0
}

/// The runner's reported use when it is a plain count; anything else is not recorded as usage.
fn counted(usage: &Usage) -> Option<Usage> {
    if !is_count(&usage.input_tokens) || !is_count(&usage.output_tokens) {
        return None;
    }
    Some(Usage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        total_tokens: usage.total_tokens.filter(is_count),
        turns: usage.turns.filter(is_count),
        // Cached input is a part of the input; a report of more cached input than input is not counted as cached.
        cached_input_tokens: usage
            .cached_input_tokens
            .filter(|cached| is_count(cached) && *cached <= usage.input_tokens),
    })
}

/// The run's usage after one more round that reported `usage`, None when the round reported none.
///
/// The first model result starts it: a run that names neither a model nor a tool version yet takes the round's usage
/// when it is a plain count. Later rounds add to it, and a run that lost its earlier usage, or a round whose usage is
/// not a plain count, leaves the run without one rather than looking cheaper than it was. Totals, turns and cached input
/// are kept once any round reported them; a round that reported no cached input adds none, so the cached input never
/// exceeds the input.
pub fn added_usage(run: &Run, usage: Option<&Usage>) -> Option<Usage> {
    let next = usage.and_then(counted);
    if run.model.is_none() && run.tool_version.is_none() {
        return next;
    }
    let (previous, next) = (run.usage.as_ref()?, next?);
    let input_tokens = previous.input_tokens + next.input_tokens;
    let totals_reported = previous.total_tokens.is_some() || next.total_tokens.is_some();
    Some(Usage {
        input_tokens,
        output_tokens: previous.output_tokens + next.output_tokens,
        total_tokens: totals_reported.then(|| total_tokens(previous) + total_tokens(&next)),
        turns: sum(previous.turns, next.turns),
        cached_input_tokens: sum(previous.cached_input_tokens, next.cached_input_tokens)
            .map(|cached| js::min(cached, input_tokens)),
    })
}

/// The sum of two counts, one that was not reported as 0; None when neither was.
fn sum(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    (a.is_some() || b.is_some()).then(|| a.unwrap_or_default() + b.unwrap_or_default())
}

const RATE_WINDOWS_MAX: usize = 10;
const RATE_WINDOW_NAME_MAX: usize = 100;

/// Whether the rate-limit windows a round reported replace the run's own: they are readable, and the run's were not
/// observed later. Windows are readable when their observation time is finite and there are at most 10, each named in
/// at most 100 UTF-16 code units, with numbers that are finite where they are stated. Observability only, never a
/// scheduling input.
pub fn replaces_rate_limits(run: &Run, reported: &RateLimitSnapshot) -> bool {
    let is_older = |current: &RateLimitSnapshot| current.observed_at <= reported.observed_at;
    is_readable(reported) && run.rate_limits.get().is_none_or(is_older)
}

fn is_readable(limits: &RateLimitSnapshot) -> bool {
    limits.observed_at.is_finite()
        && limits.windows.len() <= RATE_WINDOWS_MAX
        && limits.windows.iter().all(|window| {
            JsStr::new(&window.name).length() <= RATE_WINDOW_NAME_MAX
                && [window.used_percent, window.window_minutes, window.resets_at]
                    .iter()
                    .flatten()
                    .all(|n| n.is_finite())
        })
}
