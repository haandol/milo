//! Requests to the identity provider.

use std::sync::LazyLock;
use std::time::Duration;

use bytes::Bytes;
use ctx::Ctx;
use domain::Code;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, LOCATION};
use http::{HeaderMap, Request, Response, StatusCode};
use httpc::{Body, Client};
use jsjson::Value;
use regex::Regex;

use super::encoding;

/// How long one request may take, the body of its answer included.
pub const TIME_LIMIT: Duration = Duration::from_secs(15);
/// The largest answer that is read, in bytes.
const MAX_ANSWER: usize = 64 * 1024;

static JSON: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"(?i)^application/json(?:\s*;|$)"));

/// Sends the request. None when it got no answer, or a redirect: the provider's addresses are configured, so a request
/// with a credential goes nowhere else.
pub async fn send(ctx: &Ctx, client: &dyn Client, request: Request<Bytes>) -> Option<Response<Body>> {
    let answer = ctx.run(client.send(request)).await.ok()?.ok()?;
    (!redirects(&answer)).then_some(answer)
}

fn redirects(answer: &Response<Body>) -> bool {
    matches!(answer.status().as_u16(), 301 | 302 | 303 | 307 | 308)
        && answer.headers().get(LOCATION).is_some_and(|location| !location.is_empty())
}

/// Reads an answer of 200 as JSON. Whatever else it is, is the provider's failure, whose text goes nowhere.
pub async fn json(ctx: &Ctx, answer: Response<Body>) -> Result<Value, Code> {
    let unavailable = Code::ProviderUnavailable;
    if answer.status() != StatusCode::OK || !is_json(answer.headers()) || !states_short(answer.headers()) {
        return Err(unavailable);
    }
    let body = ctx.run(answer.into_body().read_all(MAX_ANSWER)).await.map_err(|_| unavailable)?;
    encoding::json(&body.map_err(|_| unavailable)?).ok_or(unavailable)
}

fn is_json(headers: &HeaderMap) -> bool {
    let stated = headers.get(CONTENT_TYPE).and_then(|value| value.to_str().ok());
    stated.is_some_and(|stated| JSON.is_match(stated))
}

/// Whether the length the answer states, when it states one, is a length that is read.
fn states_short(headers: &HeaderMap) -> bool {
    let mut stated = headers.get_all(CONTENT_LENGTH).iter();
    match (stated.next(), stated.next()) {
        (None, _) => true,
        (Some(length), None) => {
            let digits = length.to_str().ok().filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()));
            digits.and_then(|digits| digits.parse().ok()).is_some_and(|length: usize| length <= MAX_ANSWER)
        }
        (Some(_), Some(_)) => false,
    }
}
