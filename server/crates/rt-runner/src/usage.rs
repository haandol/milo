//! The tokens the model invocations of a round used.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cruntime::RuntimeWorkResultUsage as Usage;

/// A count above JavaScript's `Number.MAX_SAFE_INTEGER` is not known.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// The usage known so far. A session's output updates it as it arrives, so a round that ends early still reports what it
/// is known to have used.
#[derive(Clone, Default)]
pub(crate) struct KnownUsage(Arc<Mutex<Option<Usage>>>);

impl KnownUsage {
    fn state(&self) -> MutexGuard<'_, Option<Usage>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn get(&self) -> Option<Usage> {
        self.state().clone()
    }

    pub fn set(&self, usage: Option<Usage>) {
        *self.state() = usage;
    }
}

/// Adds a later invocation's usage. An app-server session reports totals and turns; a one-shot invocation reports
/// neither, and its total is its input plus output. Cached input is a part of the input: an invocation that reported
/// none adds none of it.
pub(crate) fn add(a: &Usage, b: &Usage) -> Usage {
    let total =
        |usage: &Usage| usage.total_tokens.unwrap_or(usage.input_tokens.saturating_add(usage.output_tokens));
    let either = |field: fn(&Usage) -> Option<i64>, value: &dyn Fn(&Usage) -> i64| {
        field(a).or(field(b)).map(|_| value(a).saturating_add(value(b)))
    };
    Usage {
        input_tokens: a.input_tokens.saturating_add(b.input_tokens),
        output_tokens: a.output_tokens.saturating_add(b.output_tokens),
        total_tokens: either(|usage| usage.total_tokens, &total),
        turns: either(|usage| usage.turns, &|usage| usage.turns.unwrap_or(0)),
        cached_input_tokens: either(|usage| usage.cached_input_tokens, &|usage| {
            usage.cached_input_tokens.unwrap_or(0)
        }),
    }
}

/// Whether every count is still a safe integer.
pub(crate) fn is_known(usage: &Usage) -> bool {
    let optional = [usage.total_tokens, usage.turns, usage.cached_input_tokens];
    let counts = [usage.input_tokens, usage.output_tokens].into_iter().chain(optional.into_iter().flatten());
    counts.into_iter().all(|count| count.unsigned_abs() <= MAX_SAFE_INTEGER)
}
