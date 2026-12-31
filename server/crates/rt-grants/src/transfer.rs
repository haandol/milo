//! One read of the input and one upload of the output.

use std::time::Duration;

use bytes::Bytes;
use cruntime::{ModelCall, RuntimeInput, RuntimeObservationUpload, RuntimeOutput, RuntimeStart};
use ctx::Ctx;
use domain::{Code, ensure, fail};
use http::header::{CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE};
use http::{Request, Response};
use httpc::{Body, Client, HttpClient, ReadError};
use sha2::{Digest, Sha256};

use crate::form::upload_form;
use crate::grants::{Options, grant_url, validate_grants};

/// The most time of one transfer; a grant that expires sooner bounds it to its expiry.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a transfer under a grant may take: until the grant expires, and at least a millisecond.
fn time_left(expires_at: i64, now: i64) -> Duration {
    let left = u64::try_from(expires_at.saturating_sub(now)).unwrap_or(0).max(1);
    Duration::from_millis(left).min(TRANSFER_TIMEOUT)
}

/// Sends one request of a transfer. The client follows no redirect, asks for no compressed body and goes through no
/// proxy.
async fn transfer(ctx: &Ctx, request: Request<Bytes>) -> base::Result<Response<Body>> {
    let client = HttpClient::new(httpc::Options::default());
    ctx.run(client.send(request)).await?.map_err(base::Error::new)
}

/// Checks the start's grants and reads the job's input object once. A store that cannot be reached, redirects, refuses or
/// sends an encoded body is `provider_unavailable`. A length other than the grant's, stated or actual, another SHA-256
/// digest, or a body that is no runtime input in UTF-8 is `invalid_input`; the body is parsed only after its length and
/// digest are verified.
pub async fn download_input(ctx: &Ctx, start: &RuntimeStart, options: &Options) -> base::Result<RuntimeInput> {
    validate_grants(start, options)?;
    let source = grant_url(&start.input.url, options)?;
    let length = usize::try_from(start.input.bytes).map_err(|_| Code::InvalidInput)?;
    let ctx = ctx.with_timeout(time_left(start.input.expires_at, (options.now)()));
    let target = httpc::target(&source).map_err(|_| Code::ProviderUnavailable)?;
    let request = Request::get(target).body(Bytes::new()).map_err(|_| Code::ProviderUnavailable)?;
    let answer = transfer(&ctx, request).await.map_err(|_| Code::ProviderUnavailable)?;
    let encoding = answer.headers().get(CONTENT_ENCODING);
    let is_plain = encoding.is_none_or(|encoding| encoding.is_empty());
    ensure(answer.status().is_success() && is_plain, Code::ProviderUnavailable)?;
    if let Some(stated) = answer.headers().get(CONTENT_LENGTH) {
        ensure(stated.to_str().is_ok_and(|stated| stated.parse() == Ok(length)), Code::InvalidInput)?;
    }
    let body = match ctx.run(answer.into_body().read_all(length)).await {
        Ok(Ok(body)) => body,
        Ok(Err(ReadError::TooLarge)) => return fail(Code::InvalidInput),
        Ok(Err(ReadError::Broken(_))) | Err(_) => return fail(Code::ProviderUnavailable),
    };
    let is_the_input = body.len() == length && hex::encode(Sha256::digest(&body)) == start.input.sha256;
    ensure(is_the_input && std::str::from_utf8(&body).is_ok(), Code::InvalidInput)?;
    // A reader of UTF-8 drops a leading byte order mark before the JSON is read.
    let text = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&body);
    Ok(cruntime::decode(text).map_err(|_| Code::InvalidInput)?)
}

/// Posts the job's output once under its output grant and answers the confirmed upload's digest and size. An output grant
/// that is not valid, and an output that is no valid runtime output or exceeds the grant's bytes, are `invalid_input`.
/// An expired grant and an upload that fails or whose result is ambiguous are `outcome_unknown`: it is never sent again,
/// and the caller reconciles the private object.
pub async fn upload_output(
    ctx: &Ctx,
    start: &RuntimeStart,
    output: &RuntimeOutput,
    options: &Options,
) -> base::Result<RuntimeObservationUpload> {
    // The input grant need not outlive the execution; only the output grant is needed now.
    let target = grant_url(&start.output.url, options)?;
    ensure(start.output.expires_at > (options.now)(), Code::OutcomeUnknown)?;
    let body = encode_output(output)?;
    let is_within = i64::try_from(body.len()).is_ok_and(|length| length <= start.output.max_bytes);
    ensure(is_within, Code::InvalidInput)?;
    let form = upload_form(&start.output.fields, body.as_bytes())?;
    let ctx = ctx.with_timeout(time_left(start.output.expires_at, (options.now)()));
    let target = httpc::target(&target).map_err(|_| Code::OutcomeUnknown)?;
    let request = Request::post(target).header(CONTENT_TYPE, form.content_type).body(form.body);
    let request = request.map_err(|_| Code::OutcomeUnknown)?;
    let answer = transfer(&ctx, request).await.map_err(|_| Code::OutcomeUnknown)?;
    ensure(answer.status().is_success(), Code::OutcomeUnknown)?;
    let sha256 = hex::encode(Sha256::digest(&body));
    Ok(RuntimeObservationUpload { bytes: body.len() as i64, confirmed: true, sha256 })
}

/// Writes the output as JSON after checking it against the runtime contract and the rules it states only in code: an
/// output carries a result or an error, and its model calls follow the recorder's rules. Another output is
/// `invalid_input`.
fn encode_output(output: &RuntimeOutput) -> base::Result<String> {
    let has_outcome = output.result.is_some() || output.error.is_some();
    ensure(has_outcome && are_recorded(output.model_calls.as_deref().unwrap_or_default()), Code::InvalidInput)?;
    let body = jsjson::encode(output).map_err(|_| Code::InvalidInput)?;
    cruntime::validate("runtimeOutput", body.as_bytes()).map_err(|_| Code::InvalidInput)?;
    Ok(body)
}

/// Whether a call marked without messages carries none, and a call's earlier messages are in a call before it.
fn are_recorded(calls: &[ModelCall]) -> bool {
    calls.iter().enumerate().all(|(index, call)| {
        let omits = call.messages_omitted == Some(true);
        let has_messages = !call.input.is_empty() || !call.output.is_empty();
        let refers_back = call.earlier.as_ref().is_none_or(|earlier| earlier.call < index as i64);
        !(omits && has_messages) && refers_back
    })
}
