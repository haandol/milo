//! A local stand-in for CloudWatch's PromQL query endpoint in tests. It keeps the live service's limit on range
//! selectors, so a query the live service rejects fails here too; passing it is no evidence that the live service accepts
//! or answers a query.

use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::{Request, Response};
use httpc::Body;
use regex::Regex;

/// The longest range selector live CloudWatch accepts; a longer one is rejected with 400 (`Range selector 604800000ms
/// exceeds 86400000ms limit`).
pub const MAX_RANGE: Duration = Duration::from_secs(24 * 60 * 60);

/// A range selector or a subquery's range: `[1d]`, `[1h30m]`, `[7d:1h]`.
static RANGE_SELECTOR: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"\[([0-9a-z]+)(?::[0-9a-z]*)?\]"));

static DURATION: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^(?:[0-9]+(?:ms|s|m|h|d|w|y))+$"));

static DURATION_PART: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"([0-9]+)(ms|s|m|h|d|w|y)"));

/// Reads a PromQL duration such as `1d` or `1h30m`; None when it is not one.
fn duration(text: &str) -> Option<Duration> {
    if !DURATION.is_match(text) {
        return None;
    }
    let parts = DURATION_PART.captures_iter(text).map(|part| {
        let unit = match &part[2] {
            "ms" => Duration::from_millis(1),
            "s" => Duration::from_secs(1),
            "m" => Duration::from_secs(60),
            "h" => Duration::from_secs(3_600),
            "d" => Duration::from_secs(86_400),
            "w" => Duration::from_secs(7 * 86_400),
            _ => Duration::from_secs(365 * 86_400),
        };
        unit.checked_mul(part[1].parse().ok()?)
    });
    parts.sum()
}

/// The query's range selectors, in order.
pub fn ranges(promql: &str) -> Vec<Duration> {
    RANGE_SELECTOR.captures_iter(promql).filter_map(|selector| duration(&selector[1])).collect()
}

/// The first range selector of the query that is longer than [`MAX_RANGE`].
pub fn long_range(promql: &str) -> Option<Duration> {
    ranges(promql).into_iter().find(|range| *range > MAX_RANGE)
}

/// Answers instant queries (`/api/v1/query`) as an HTTP client: a query with a range selector longer than [`MAX_RANGE`]
/// with 400, any other with the scalar `value`. It records every query it was asked.
#[derive(Default)]
pub struct PromQl {
    pub value: String,
    queries: Mutex<Vec<String>>,
}

impl PromQl {
    pub fn answering(value: &str) -> PromQl {
        PromQl { value: value.to_owned(), queries: Mutex::default() }
    }

    /// The queries asked so far.
    pub fn queries(&self) -> Vec<String> {
        self.queries.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[async_trait]
impl httpc::Client for PromQl {
    async fn send(&self, request: Request<Bytes>) -> Result<Response<Body>, httpc::Error> {
        let query = uri::parse_query(request.uri().query().unwrap_or_default()).map_err(httpc::Error::unsent)?;
        let query = query.get("query").unwrap_or_default().to_owned();
        let (status, body) = if request.uri().path() != "/api/v1/query" {
            (404, r#"{"status":"error","errorType":"not_found"}"#.to_owned())
        } else if let Some(range) = long_range(&query) {
            let error = format!("Range selector {}ms exceeds {}ms limit", range.as_millis(), MAX_RANGE.as_millis());
            (400, format!(r#"{{"status":"error","errorType":"bad_data","error":"{error}"}}"#))
        } else {
            let result = format!(r#"[1700000000,"{}"]"#, self.value);
            (200, format!(r#"{{"status":"success","data":{{"resultType":"scalar","result":{result}}}}}"#))
        };
        self.queries.lock().unwrap_or_else(PoisonError::into_inner).push(query);
        Response::builder().status(status).body(Body::from(body)).map_err(httpc::Error::unsent)
    }
}
