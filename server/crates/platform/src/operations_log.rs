//! The operational log: one line of JSON for each event an operator looks for.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::LazyLock;

use base::Error;
use cstore::RunKind;
use domain::code_of;
use jsjson::{Object, Value, obj};
use regex::Regex;
use rules::run_cost::{OWNER_PATHS_MAX, Prices, plain_path};
use rules::telemetry::run_trace_id;

use crate::Context;

/// One operational log entry: an event name and the identifiers that find it again. It never carries request text,
/// secrets, model output or provider errors; only closed-set codes and counts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OperationsLogEntry {
    pub event: String,
    pub at: i64,
    pub project_id: Option<String>,
    pub request_id: Option<String>,
    pub run_id: Option<String>,
    pub session_id: Option<String>,
    pub connection_id: Option<String>,
    pub code: Option<String>,
    /// The source ticket's human identifier, when it is a plain key such as `ABC-123` or `#7`.
    pub ticket: Option<String>,
    pub failures: Option<f64>,
    pub due_at: Option<f64>,
    /// What a `run.cost` entry adds.
    pub cost: Option<CostLog>,
}

/// What a `run.cost` entry adds to its keys: the run's kind, tokens and active time, and the estimate of its cost.
#[derive(Clone, Debug, PartialEq)]
pub struct CostLog {
    pub kind: RunKind,
    pub model: Option<String>,
    pub input_tokens: f64,
    pub cached_input_tokens: f64,
    pub output_tokens: f64,
    pub active_ms: f64,
    /// The prices it was estimated at.
    pub prices: Prices,
    /// The estimate in USD; None while a price is unset.
    pub usd: Option<f64>,
    /// Whether it is canary work.
    pub canary: bool,
    /// The plain owning ADR paths of its request's approved decisions.
    pub adr_paths: Vec<String>,
}

impl OperationsLogEntry {
    /// The entry's members: event, at, the identifiers, the ticket and the counts it has. A cost entry then has every
    /// cost member, null where a price or the estimate is missing.
    pub fn object(&self) -> Object {
        let mut object = obj! { "event" => &self.event, "at" => self.at };
        let texts = [
            ("projectId", &self.project_id),
            ("requestId", &self.request_id),
            ("runId", &self.run_id),
            ("sessionId", &self.session_id),
            ("connectionId", &self.connection_id),
            ("code", &self.code),
            ("ticket", &self.ticket),
        ];
        object.extend(texts.into_iter().filter_map(|(key, text)| Some((key, text.as_ref()?))));
        let numbers = [("failures", self.failures), ("dueAt", self.due_at)];
        object.extend(numbers.into_iter().filter_map(|(key, number)| Some((key, number?))));
        object.extend(self.cost.iter().flat_map(CostLog::object));
        object
    }

    /// The log line, with its line feed: the entry's members after `"log":"milo_operations"` and, for an entry of a run,
    /// the run's trace (`traceId`), which its execution spans and agent traces carry.
    pub fn line(&self) -> String {
        let mut line = obj! { "log" => "milo_operations" };
        line.extend(self.object());
        if let Some(run_id) = &self.run_id {
            line.set("traceId", run_trace_id(run_id));
        }
        line.to_json() + "\n"
    }
}

impl CostLog {
    fn object(&self) -> Object {
        obj! {
            "kind" => self.kind.as_str(),
            "model" => Value::or_null(self.model.as_ref()),
            "inputTokens" => self.input_tokens,
            "cachedInputTokens" => self.cached_input_tokens,
            "outputTokens" => self.output_tokens,
            "activeMs" => self.active_ms,
            "inputPricePerMillion" => Value::or_null(self.prices.input_per_million),
            "cachedInputPricePerMillion" => Value::or_null(self.prices.cached_input_per_million),
            "outputPricePerMillion" => Value::or_null(self.prices.output_per_million),
            "runtimePricePerHour" => Value::or_null(self.prices.runtime_per_hour),
            "estimatedUsd" => Value::or_null(self.usd),
            "canary" => self.canary,
            "adrPaths" => &*self.adr_paths,
        }
    }

    /// The cost without what a log line must not carry: other counts than finite, non-negative ones (0 instead), prices
    /// and estimates that are not finite, a model name that is no plain one, and paths that are not plain.
    fn logged(self) -> CostLog {
        let count = |number: f64| if number.is_finite() && number >= 0.0 { number } else { 0.0 };
        CostLog {
            kind: self.kind,
            model: plain(&MODEL, self.model.as_deref()),
            input_tokens: count(self.input_tokens),
            cached_input_tokens: count(self.cached_input_tokens),
            output_tokens: count(self.output_tokens),
            active_ms: count(self.active_ms),
            prices: Prices {
                input_per_million: finite(self.prices.input_per_million),
                cached_input_per_million: finite(self.prices.cached_input_per_million),
                output_per_million: finite(self.prices.output_per_million),
                runtime_per_hour: finite(self.prices.runtime_per_hour),
            },
            usd: finite(self.usd),
            canary: self.canary,
            adr_paths: self.adr_paths.into_iter().filter(|path| plain_path(path)).take(OWNER_PATHS_MAX).collect(),
        }
    }
}

/// What an operational log entry is keyed by; values that are not plain keys are left out.
#[derive(Clone, Debug, Default)]
pub struct LogKeys<'a> {
    pub project_id: Option<&'a str>,
    pub request_id: Option<&'a str>,
    pub ticket: Option<&'a str>,
    pub run_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub connection_id: Option<&'a str>,
    pub code: Option<&'a str>,
    pub failures: Option<f64>,
    pub due_at: Option<f64>,
    /// Makes the entry a cost entry.
    pub cost: Option<CostLog>,
}

static IDENTIFIER: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$"));
static TICKET: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^#?[A-Za-z0-9][A-Za-z0-9._-]{0,63}$"));
/// A model name or inference profile, an ARN included.
static MODEL: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^[A-Za-z0-9][A-Za-z0-9._:/-]{0,255}$"));

fn plain(form: &Regex, text: Option<&str>) -> Option<String> {
    text.filter(|text| form.is_match(text)).map(str::to_owned)
}

fn finite(number: Option<f64>) -> Option<f64> {
    number.filter(|number| number.is_finite())
}

/// A failure that was a recovered panic; [`Context::log_unrecorded`] logs it as `control_panic`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panicked;

impl fmt::Display for Panicked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("control work panicked")
    }
}

impl std::error::Error for Panicked {}

impl Context {
    /// Whether operational log entries are kept anywhere.
    pub fn logging(&self) -> bool {
        self.operations_log.is_some()
    }

    /// Writes one operational log entry keyed by request, ticket, run and session. Identifiers that are not plain keys
    /// and numbers that are not finite are left out, and logging never fails the work it describes.
    pub fn log(&self, event: &str, keys: LogKeys<'_>) {
        let Some(log) = &self.operations_log else { return };
        let write = || {
            log(OperationsLogEntry {
                event: event.to_owned(),
                at: self.now(),
                project_id: plain(&IDENTIFIER, keys.project_id),
                request_id: plain(&IDENTIFIER, keys.request_id),
                run_id: plain(&IDENTIFIER, keys.run_id),
                session_id: plain(&IDENTIFIER, keys.session_id),
                connection_id: plain(&IDENTIFIER, keys.connection_id),
                code: plain(&IDENTIFIER, keys.code),
                ticket: plain(&TICKET, keys.ticket),
                failures: finite(keys.failures),
                due_at: finite(keys.due_at),
                cost: keys.cost.map(CostLog::logged),
            });
        };
        let _ = catch_unwind(AssertUnwindSafe(write));
    }

    /// Writes, as the operational log entry `control.<part>_failed`, the failure of a part of the control work whose
    /// failure no record keeps and the next pass tries again, so the failure is seen while it repeats.
    ///
    /// The entry's code is the failure's public category: `control_panic` for a recovered panic (see [`Panicked`]), the
    /// code of a public failure, `internal_error` for any other. The failure itself, which may hold provider or
    /// repository text, is never logged.
    pub fn log_unrecorded(&self, part: &str, error: &Error, keys: LogKeys<'_>) {
        let code = if error.has::<Panicked>() { "control_panic" } else { code_of(error).as_str() };
        self.log(&format!("control.{part}_failed"), LogKeys { code: Some(code), ..keys });
    }
}
