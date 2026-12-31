//! When a model request is tried again.
//!
//! The gateway is the only layer that repeats a model request: the coding CLI is configured with no request or stream
//! retries of its own, so retries never multiply. A request is tried again only while nothing of its answer has reached
//! the CLI, and only when the provider refused it transiently (throttling or a server error) or the network failed before
//! any answer. Forwarded requests set `store` to false, so a repeated one leaves no provider state behind.
//!
//! The budget is at most five attempts, and the waits between them end within one minute of the first attempt. Bedrock's
//! tokens-per-minute quota refills within a minute, so a minute of backoff spans the window a throttled run is waiting
//! for, while the CLI, which hears nothing during the waits, stays far below the five-minute stall judgement. Each wait
//! grows from one second (about 1, 2, 4 and 8 seconds), takes a random share of its upper half, so that concurrent runs
//! refused together do not return together, and follows a provider's `Retry-After` when that is longer, but never waits
//! more than twenty seconds at once.

use std::time::{Duration, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use ctx::Ctx;
use http::header::RETRY_AFTER;
use http::{Response, StatusCode};
use httpc::Body;

use crate::Backend;

pub(crate) const ATTEMPTS: u32 = 5;
pub(crate) const BUDGET: Duration = Duration::from_secs(60);
const BASE_WAIT: Duration = Duration::from_secs(1);
pub(crate) const MAX_WAIT: Duration = Duration::from_secs(20);
/// How much of a refusal is read, so that its connection can carry the next attempt. It is never kept or logged.
const REFUSAL_BYTES: usize = 64 * 1024;

/// The clock, the waits and the randomness of the retries; tests replace them.
#[async_trait]
pub(crate) trait Pace: Send + Sync {
    /// The time in milliseconds since the epoch.
    fn now(&self) -> i64;

    /// Waits for `duration`; fails when the context ends first.
    async fn wait(&self, ctx: &Ctx, duration: Duration) -> base::Result<()>;

    /// A random number from 0 to 1.
    fn jitter(&self) -> f64;
}

pub(crate) struct SystemPace;

#[async_trait]
impl Pace for SystemPace {
    fn now(&self) -> i64 {
        base::system_now()
    }

    async fn wait(&self, ctx: &Ctx, duration: Duration) -> base::Result<()> {
        ctx.sleep(duration).await
    }

    fn jitter(&self) -> f64 {
        fastrand::f64()
    }
}

/// Sends the request through the backend, and again within the budget while the provider refuses it transiently. Answers
/// the first answer that is no such refusal, or the last refusal once the budget is spent. Each attempt is a call of the
/// backend, so it is authenticated anew.
pub(crate) async fn respond(
    ctx: &Ctx,
    backend: &dyn Backend,
    pace: &dyn Pace,
    request: Bytes,
) -> base::Result<Response<Body>> {
    let deadline = pace.now().saturating_add(milliseconds(BUDGET));
    let mut attempt = 1;
    loop {
        let answer = backend.respond(ctx, request.clone()).await;
        let now = pace.now();
        let Some(asked) = refused_transiently(&answer, now) else { return answer };
        let delay = delay(attempt, asked, pace.jitter());
        if attempt == ATTEMPTS || ctx.is_ended() || now.saturating_add(milliseconds(delay)) > deadline {
            return answer;
        }
        if let Ok(refusal) = answer {
            // Whether the refusal could be read only decides whether its connection is used again.
            let _ = ctx.run(refusal.into_body().read_all(REFUSAL_BYTES)).await;
        }
        pace.wait(ctx, delay).await?;
        attempt += 1;
    }
}

fn milliseconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The wait after the refusal of this attempt, the first being 1: a backoff that doubles each time, its upper half
/// scaled by `jitter`, or the wait the provider asked for when that is longer, and at most [`MAX_WAIT`].
pub(crate) fn delay(attempt: u32, asked: Duration, jitter: f64) -> Duration {
    let doubled = 2_u32.saturating_pow(attempt.saturating_sub(1));
    let half = BASE_WAIT.saturating_mul(doubled).min(MAX_WAIT) / 2;
    (half + half.mul_f64(jitter)).max(asked).min(MAX_WAIT)
}

/// The wait the provider asked for when the attempt failed in a way worth trying again: it was throttled, met a server
/// error, or the network failed before any answer. None for every other answer, and for a failure from outside the
/// network, such as credentials that are not there or a request that was ended. A network that failed while the
/// credentials were asked for counts as any other: nothing was sent to the provider yet.
fn refused_transiently(answer: &base::Result<Response<Body>>, now: i64) -> Option<Duration> {
    let refusal = match answer {
        Ok(refusal) => refusal,
        Err(error) => return error.has::<httpc::Error>().then_some(Duration::ZERO),
    };
    let is_transient = matches!(
        refusal.status(),
        StatusCode::TOO_MANY_REQUESTS
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    );
    is_transient.then(|| {
        let asked = refusal.headers().get(RETRY_AFTER).and_then(|value| value.to_str().ok());
        asked.map_or(Duration::ZERO, |value| retry_after(value, now))
    })
}

/// The wait a `Retry-After` header asks for, in seconds or until an HTTP date; zero when it cannot be read or is over.
fn retry_after(value: &str, now: i64) -> Duration {
    /// Anything longer is far beyond any wait of the gateway.
    const DAY: i64 = 24 * 60 * 60;

    let value = value.trim();
    let milliseconds = match value.parse::<i64>() {
        Ok(seconds) => seconds.clamp(0, DAY) * 1000,
        Err(_) => {
            let date = httpdate::parse_http_date(value).ok().and_then(|date| date.duration_since(UNIX_EPOCH).ok());
            date.map_or(0, milliseconds).saturating_sub(now)
        }
    };
    Duration::from_millis(u64::try_from(milliseconds).unwrap_or(0))
}
