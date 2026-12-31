//! Estimates what a run cost from the installation's prices: the amount the write that ends a run freezes on its
//! record, and the owning ADR paths a run's cost log line may name. An estimate is never a bill, and nothing here is a
//! condition of any work.

use std::fmt;
use std::sync::LazyLock;

use cstore::{CostPrices, Decision, DecisionStatus, Run, RunCostEstimate};
use regex::Regex;

use crate::budget;

/// The installation's four prices, each None while unset: input, cached input and output tokens in USD per million
/// tokens, and Code Runtime active time in USD per hour. Milo has no default price.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Prices {
    pub input_per_million: Option<f64>,
    pub cached_input_per_million: Option<f64>,
    pub output_per_million: Option<f64>,
    pub runtime_per_hour: Option<f64>,
}

impl Prices {
    /// The prices once all four are set; only then is an amount estimated.
    pub fn complete(self) -> Option<CostPrices> {
        Some(CostPrices {
            input_per_million: self.input_per_million?,
            cached_input_per_million: self.cached_input_per_million?,
            output_per_million: self.output_per_million?,
            runtime_per_hour: self.runtime_per_hour?,
        })
    }
}

/// A price setting that is neither empty nor a non-negative decimal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidPrice;

impl fmt::Display for InvalidPrice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a price must be empty or a non-negative decimal")
    }
}

impl std::error::Error for InvalidPrice {}

/// A non-negative decimal: up to nine digits, and up to nine after a point. The installation's template constrains its
/// price parameters to the same form, empty allowed.
static PRICE: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^[0-9]{1,9}(?:\.[0-9]{1,9})?$"));

/// Reads one price setting: None when empty (unset).
pub fn parse_price(text: &str) -> Result<Option<f64>, InvalidPrice> {
    if text.is_empty() {
        return Ok(None);
    }
    if !PRICE.is_match(text) {
        return Err(InvalidPrice);
    }
    text.parse().map(Some).map_err(|_| InvalidPrice)
}

/// A run's tokens as its usage records them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tokens {
    pub input: f64,
    /// The part of the input that was cached, never more than the input.
    pub cached: f64,
    pub output: f64,
}

/// The run's tokens; none without usage.
pub fn tokens(run: &Run) -> Tokens {
    run.usage.as_ref().map_or_else(Tokens::default, |usage| Tokens {
        input: usage.input_tokens,
        cached: usage.cached_input_tokens.map_or(0.0, |cached| js::min(cached, usage.input_tokens)),
        output: usage.output_tokens,
    })
}

/// The cost of a run as it ends at `at`, in USD: (input − cached input) × input price + cached input × cached price +
/// output × output price, each per million tokens, plus the run's active time in hours × the hour price. None while any
/// price is unset.
pub fn estimate(run: &Run, prices: Prices, at: f64) -> Option<RunCostEstimate> {
    let prices = prices.complete()?;
    let Tokens { input, cached, output } = tokens(run);
    let of_tokens = (input - cached) * prices.input_per_million
        + cached * prices.cached_input_per_million
        + output * prices.output_per_million;
    let hours = budget::ended_active_ms(run, at) / 3_600_000.0;
    let usd = of_tokens / 1_000_000.0 + hours * prices.runtime_per_hour;
    Some(RunCostEstimate { at, prices, usd })
}

/// The most owning ADR paths one cost log line names.
pub const OWNER_PATHS_MAX: usize = 10;

/// Whether the path is a plain repository path: at most 256 characters, in segments of ASCII letters, digits, dots,
/// underscores and hyphens separated by single slashes, none of them `.` or `..`.
pub fn plain_path(path: &str) -> bool {
    let plain = |segment: &str| {
        !matches!(segment, "" | "." | "..")
            && segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    };
    path.len() <= 256 && path.split('/').all(plain)
}

/// The owning ADR paths the approved ones of these decisions point to (their scope's owner path): plain repository
/// paths only, each once, sorted, at most [`OWNER_PATHS_MAX`].
pub fn owner_paths<'a>(decisions: impl IntoIterator<Item = &'a Decision>) -> Vec<String> {
    let mut paths: Vec<String> = decisions
        .into_iter()
        .filter(|decision| decision.status == DecisionStatus::Approved)
        .filter_map(|decision| decision.scope.as_ref())
        .map(|scope| &scope.owner.path)
        .filter(|path| plain_path(path))
        .cloned()
        .collect();
    paths.sort_unstable();
    paths.dedup();
    paths.truncate(OWNER_PATHS_MAX);
    paths
}
